use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use open_colloquium::{
    adapters::{
        cli::{diagnose, private_home, Diagnosis, SPECS},
        process::install_interrupt_handler,
        sandbox, FakeBehavior, FakeProvider, Provider,
    },
    artifacts::MAX_ARTIFACT_BYTES,
    coordinator::{sanitize, Coordinator},
    protocol::AGENTS,
};
use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

const JOB_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long, default_value = ".council/state.sqlite")]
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
    /// Advance a fake project with fake providers. No model is called.
    Run {
        project: String,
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

fn fake_providers() -> BTreeMap<String, Box<dyn Provider>> {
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

fn doctor() -> Result<()> {
    match sandbox::supported() {
        Ok(()) => println!("Sandbox: available"),
        Err(error) => println!("Sandbox: unavailable: {error:#}"),
    }
    let path = env::var_os("PATH").unwrap_or_default();
    for spec in &SPECS {
        let home = private_home(spec.agent).context("HOME is not an absolute path")?;
        print_diagnosis(&diagnose(spec, &path, &home));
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
        Command::Run { project } => {
            install_interrupt_handler();
            let report = c.run(&project, &fake_providers(), JOB_TIMEOUT)?;
            println!(
                "Jobs: {} succeeded, {} failed",
                report.succeeded, report.failed
            );
            ensure!(
                report.complete,
                "Run did not complete: the project was cancelled or a job used all its attempts; \
                 submit the missing work by hand"
            );
        }
        Command::Doctor => doctor()?,
        Command::Cancel { project } => c.cancel(&project)?,
        Command::Verify { project } => {
            c.verify(&project)?;
            println!("OK");
        }
    }
    Ok(())
}
