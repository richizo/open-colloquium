use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand};
use open_colloquium::{
    adapters::{
        cli::{diagnose, private_home, provider, shell_quote, CliSpec, Diagnosis, SPECS},
        process::{install_interrupt_handler, interrupted},
        sandbox, CancelToken, FakeBehavior, FakeProvider, Provider,
    },
    artifacts::MAX_ARTIFACT_BYTES,
    coordinator::{
        check_location, phase_name, sanitize, Coordinator, RunEvent, RunOptions, RunReport,
    },
    protocol::{AGENTS, MAX_ATTEMPTS},
};
use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const DEFAULT_DB: &str = ".council/state.sqlite";
const FAKE_TIMEOUT: u64 = 30;
const REAL_TIMEOUT: u64 = 600;

/// Prints a line. Unlike `println!`, it does not panic if nobody reads the output any more: that
/// would stop a run whose calls are already paid for.
macro_rules! say {
    ($($text:tt)*) => {{
        let _ = writeln!(io::stdout(), $($text)*);
    }};
}

type Providers = BTreeMap<String, Box<dyn Provider>>;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long, default_value = DEFAULT_DB)]
    db: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Init {
        question: String,
        /// Mark the project as fake so that `run` may fill it with generated text.
        #[arg(long)]
        fake: bool,
    },
    Prompt {
        project: String,
    },
    Submit {
        project: String,
        agent: String,
        file: PathBuf,
    },
    ReviewPacket {
        project: String,
        reviewer: String,
    },
    Review {
        project: String,
        reviewer: String,
        alias: String,
        file: PathBuf,
    },
    SynthesisPacket {
        project: String,
    },
    Status {
        project: String,
    },
    /// Fill in the open drafts and reviews with the agent CLIs, or generated text if the project
    /// is fake.
    Run {
        project: String,
        #[command(flatten)]
        flags: RunFlags,
    },
    /// Report which agent CLIs can be used. No model is called.
    Doctor,
    /// Stop a project for good.
    Cancel {
        project: String,
    },
    /// Check the event hash chain and the artifact hashes.
    Verify {
        project: String,
    },
}

#[derive(Args)]
struct RunFlags {
    /// Allow this run to call models. Real projects need it.
    #[arg(long)]
    confirm_model_calls: bool,
    /// Limit for each job in seconds [default: 600, or 30 in a fake project]
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..))]
    timeout: Option<u64>,
    /// Use CLI versions that this program was not verified with.
    #[arg(long)]
    allow_unverified_version: bool,
}

fn read_input(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?
        .take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_ARTIFACT_BYTES,
        "{} is larger than {MAX_ARTIFACT_BYTES} bytes",
        path.display()
    );
    String::from_utf8(bytes).with_context(|| format!("{} is not UTF-8", path.display()))
}

fn fake_providers() -> Providers {
    AGENTS
        .iter()
        .zip(1..)
        .map(|(agent, variant)| {
            let provider: Box<dyn Provider> =
                Box::new(FakeProvider::new(variant, FakeBehavior::Succeed));
            (agent.to_string(), provider)
        })
        .collect()
}

fn diagnose_all() -> Result<Vec<Diagnosis>> {
    let path = env::var_os("PATH").unwrap_or_default();
    let diagnose = |spec: &CliSpec| {
        let home = private_home(spec.agent).context("HOME is not an absolute path")?;
        Ok(diagnose(spec, &path, &home))
    };
    SPECS.iter().map(diagnose).collect()
}

/// The CLIs that are usable right now. Says why the others are not.
fn real_providers(allow_unverified: bool) -> Result<Providers> {
    let mut providers = Providers::new();
    for (spec, diagnosis) in SPECS.iter().zip(diagnose_all()?) {
        match provider(spec, &diagnosis, allow_unverified) {
            Ok(provider) => {
                providers.insert(spec.agent.to_owned(), provider);
            }
            Err(problem) => say!("Not used: {}", one_line(&problem)),
        }
    }
    Ok(providers)
}

fn run(c: &Coordinator, db: &Path, project: &str, flags: &RunFlags) -> Result<()> {
    install_interrupt_handler();
    // Refuses an unknown, cancelled or busy project before any CLI is started.
    let lock = c.lock_run(project)?;
    let fake = c.is_fake(project)?;
    let providers = match fake {
        true => fake_providers(),
        false => real_providers(flags.allow_unverified_version)?,
    };
    ensure!(!interrupted(), "Stopped before any model call");
    let mut confirmed = true;
    let mut max_calls = None;
    if !fake {
        let calls = c.planned_calls(project, &providers)?;
        let open = c.pending_calls(project)?;
        let calls_text = match calls {
            0 => "no".into(),
            _ => format!("up to {calls}"),
        };
        say!("This run makes {calls_text} model calls. Open drafts and reviews: {open}");
        if !flags.confirm_model_calls && calls > 0 {
            print_exhausted(&c.exhausted(project)?);
        }
        confirmed = flags.confirm_model_calls;
        max_calls = Some(calls);
        ensure!(
            confirmed || calls == 0,
            "This run would make up to {calls} model calls; add --confirm-model-calls to allow them"
        );
    }
    let report = if confirmed {
        let (timeout, attempts_per_run) = match fake {
            true => (FAKE_TIMEOUT, MAX_ATTEMPTS),
            false => (REAL_TIMEOUT, 1),
        };
        let options = RunOptions {
            timeout: Duration::from_secs(flags.timeout.unwrap_or(timeout)),
            attempts_per_run,
            max_calls,
            on_event: &|event| {
                if let RunEvent::Started { agent, phase } = event {
                    say!("Started: {agent} {}", phase_name(phase));
                }
            },
            cancel: CancelToken::default(),
        };
        c.run(&lock, &providers, options)?
    } else {
        RunReport {
            complete: c.pending_calls(project)? == 0,
            missing: c.missing(project)?,
            exhausted: c.exhausted(project)?,
            ..RunReport::default()
        }
    };
    say!(
        "Jobs: {} succeeded, {} failed",
        report.succeeded,
        report.failed
    );
    for failure in &report.failures {
        say!("Failed: {failure}");
    }
    for refused in &report.refused {
        say!("Refused: {refused}");
    }
    if report.complete {
        return Ok(());
    }
    ensure!(
        !report.missing.is_empty(),
        "Run did not complete: the project was cancelled"
    );
    if interrupted() {
        say!("Stopped by a signal.");
    }
    print_exhausted(&report.exhausted);
    print_missing(db, project, flags, &report.missing);
    bail!("Run did not complete: some work is missing")
}

fn print_exhausted(jobs: &[String]) {
    for job in jobs {
        say!(
            "No attempts left: {job}. `run` does not try it again; add the work with `submit` or \
             `review`."
        );
    }
}

fn print_missing(db: &Path, project: &str, flags: &RunFlags, missing: &[String]) {
    let program = env::args_os().next().unwrap_or("open-colloquium".into());
    let mut prefix = argument(&program.to_string_lossy());
    if db != Path::new(DEFAULT_DB) {
        prefix += &format!(" --db {}", argument(&db.display().to_string()));
    }
    say!(
        "\nMissing work. `prompt` and `review-packet` print what to give to the agent. Save its \
         answer in a file and add it with `submit` or `review`:"
    );
    for command in missing {
        say!("  {prefix} {command}");
    }
    let mut again = format!("run {project}");
    if flags.allow_unverified_version {
        again += " --allow-unverified-version";
    }
    if let Some(timeout) = flags.timeout {
        again += &format!(" --timeout {timeout}");
    }
    say!(
        "\nThen continue with the command below. In a real project it shows the number of model \
         calls and asks for confirmation. A failed job is tried again until it has had \
         {MAX_ATTEMPTS} attempts over all runs:\n  {prefix} {again}"
    );
}

/// One shell word, quoted only if needed.
fn argument(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
    match !text.is_empty() && text.chars().all(plain) {
        true => text.to_owned(),
        false => shell_quote(&one_line(text)),
    }
}

fn doctor() -> Result<()> {
    match sandbox::supported() {
        Ok(()) => println!("Sandbox: available"),
        Err(error) => println!("Sandbox: unavailable: {error:#}"),
    }
    for diagnosis in diagnose_all()? {
        print_diagnosis(&diagnosis);
    }
    Ok(())
}

/// Paths come from the environment and could rewrite what the terminal shows.
fn one_line(text: &str) -> String {
    sanitize(text).replace(['\n', '\t'], " ")
}

fn print_diagnosis(diagnosis: &Diagnosis) {
    let verified = diagnosis.verified_version;
    let binary = diagnosis.binary.as_ref();
    let binary = binary.map_or("not found".into(), |path| {
        one_line(&path.display().to_string())
    });
    let version = match &diagnosis.version {
        Some(version) if diagnosis.is_verified_version() => format!("{version} (verified)"),
        Some(version) => format!("{version} (not verified; the verified version is {verified})"),
        None => format!("unknown (the verified version is {verified})"),
    };
    let login = match diagnosis.subscription_login {
        true => "subscription",
        false => "not confirmed",
    };
    let status = match &diagnosis.problem {
        Some(problem) => &one_line(problem),
        None if diagnosis.is_verified_version() => "ready",
        None => "not usable by default: the version is not verified",
    };
    println!(
        "\n{}\n  binary: {binary}\n  version: {version}\n  private home: {}\n  login: {login}\n  status: {status}",
        diagnosis.agent,
        one_line(&diagnosis.home.display().to_string())
    );
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // Checked before the database is opened, which would create it.
    if matches!(cli.command, Command::Doctor) {
        // The checks empty the private homes, which would delete a database there.
        if cli.db.exists() {
            check_location(&cli.db)?;
        }
        return doctor();
    }
    let c = Coordinator::open(&cli.db)?;
    match cli.command {
        Command::Init { question, fake } => println!("{}", c.init(&question, fake)?),
        Command::Prompt { project } => println!(
            "{}\n\nQuestion: {}",
            include_str!("../prompts/research.md"),
            c.question(&project)?
        ),
        Command::Submit {
            project,
            agent,
            file,
        } => c.submit(&project, &agent, &read_input(&file)?)?,
        Command::ReviewPacket { project, reviewer } => {
            print!("{}", c.review_packet(&project, &reviewer)?)
        }
        Command::Review {
            project,
            reviewer,
            alias,
            file,
        } => c.review(&project, &reviewer, &alias, &read_input(&file)?)?,
        Command::SynthesisPacket { project } => print!("{}", c.synthesis_packet(&project)?),
        Command::Status { project } => {
            let (drafts, reviews) = c.counts(&project)?;
            println!("Drafts: {drafts}/3 | Reviews: {reviews}/6");
        }
        Command::Run { project, flags } => run(&c, &cli.db, &project, &flags)?,
        Command::Doctor => doctor()?,
        Command::Cancel { project } => c.cancel(&project)?,
        Command::Verify { project } => {
            c.verify(&project)?;
            println!("OK");
        }
    }
    Ok(())
}
