use anyhow::Result;
use clap::{Parser, Subcommand};
use open_colloquium::Council;
use std::{fs, path::PathBuf};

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
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(parent) = cli.db.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let c = Council::open(&cli.db)?;
    match cli.command {
        Command::Init { question } => println!("{}", c.init(&question)?),
        Command::Prompt { project } => println!(
            "{}\n\nQuestion: {}",
            include_str!("../prompts/research.md"),
            c.question(&project)?
        ),
        Command::Submit {
            project,
            agent,
            file,
        } => c.submit(&project, &agent, &fs::read_to_string(file)?)?,
        Command::ReviewPacket { project, reviewer } => {
            print!("{}", c.review_packet(&project, &reviewer)?)
        }
        Command::Review {
            project,
            reviewer,
            alias,
            file,
        } => c.review(&project, &reviewer, &alias, &fs::read_to_string(file)?)?,
        Command::SynthesisPacket { project } => print!("{}", c.synthesis_packet(&project)?),
        Command::Status { project } => {
            let (drafts, reviews) = c.counts(&project)?;
            println!("Drafts: {drafts}/3 | Reviews: {reviews}/6");
        }
    }
    Ok(())
}
