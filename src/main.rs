use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use open_colloquium::{
    adapters::{process::install_interrupt_handler, FakeBehavior, FakeProvider, Provider},
    artifacts::MAX_ARTIFACT_BYTES,
    coordinator::Coordinator,
    protocol::AGENTS,
};
use std::{
    collections::BTreeMap,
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

fn main() -> Result<()> {
    let cli = Cli::parse();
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
        Command::Cancel { project } => c.cancel(&project)?,
        Command::Verify { project } => {
            c.verify(&project)?;
            println!("OK");
        }
    }
    Ok(())
}
