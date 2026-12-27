//! Protocol rules. Pure: no I/O, randomness or clock.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const AGENTS: [&str; 3] = ["claude", "codex", "antigravity"];
pub const MAX_ATTEMPTS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Phase {
    Draft,
    Review,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JobKey {
    pub phase: Phase,
    pub agent: String,
    pub target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub hash: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailureReason {
    Error(String),
    Timeout,
    Oversized,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Event {
    ProjectCreated {
        question: String,
        fake: bool,
    },
    DraftSubmitted {
        agent: String,
        artifact: ArtifactRef,
    },
    AliasAssigned {
        agent: String,
        alias: String,
    },
    ReviewSubmitted {
        reviewer: String,
        target: String,
        artifact: ArtifactRef,
    },
    JobStarted {
        job: JobKey,
    },
    JobSucceeded {
        job: JobKey,
    },
    JobFailed {
        job: JobKey,
        reason: FailureReason,
    },
    JobCancelled {
        job: JobKey,
    },
    ProjectCancelled,
}

pub enum Command {
    Create {
        question: String,
        fake: bool,
    },
    SubmitDraft {
        agent: String,
        alias: String,
        artifact: ArtifactRef,
    },
    SubmitReview {
        reviewer: String,
        target: String,
        artifact: ArtifactRef,
    },
    StartJob(JobKey),
    SucceedJob(JobKey),
    FailJob(JobKey, FailureReason),
    CancelJob(JobKey),
    Cancel,
}

#[derive(Debug)]
pub struct Draft {
    /// Empty only between `DraftSubmitted` and `AliasAssigned`, which are appended together.
    pub alias: String,
    pub artifact: ArtifactRef,
}

#[derive(Debug, Default)]
pub struct JobState {
    pub attempts: u32,
    pub running: bool,
    pub succeeded: bool,
}

#[derive(Debug, Default)]
pub struct State {
    pub question: String,
    pub fake: bool,
    pub cancelled: bool,
    pub drafts: BTreeMap<String, Draft>,
    pub reviews: BTreeMap<(String, String), ArtifactRef>,
    pub jobs: BTreeMap<JobKey, JobState>,
}

impl State {
    pub fn drafts_complete(&self) -> bool {
        self.drafts.len() == AGENTS.len()
    }

    pub fn reviews_complete(&self) -> bool {
        self.reviews.len() == AGENTS.len() * (AGENTS.len() - 1)
    }

    fn apply(&mut self, event: &Event) -> Result<()> {
        match event {
            Event::ProjectCreated { .. } => bail!("Project created twice"),
            Event::DraftSubmitted { agent, artifact } => {
                let draft = Draft {
                    alias: String::new(),
                    artifact: artifact.clone(),
                };
                self.drafts.insert(agent.clone(), draft);
            }
            Event::AliasAssigned { agent, alias } => {
                self.drafts
                    .get_mut(agent)
                    .context("Alias without a draft")?
                    .alias = alias.clone();
            }
            Event::ReviewSubmitted {
                reviewer,
                target,
                artifact,
            } => {
                self.reviews
                    .insert((reviewer.clone(), target.clone()), artifact.clone());
            }
            Event::JobStarted { job } => {
                let state = self.jobs.entry(job.clone()).or_default();
                state.attempts += 1;
                state.running = true;
            }
            Event::JobSucceeded { job } => {
                let state = self.jobs.entry(job.clone()).or_default();
                state.running = false;
                state.succeeded = true;
            }
            Event::JobFailed { job, .. } | Event::JobCancelled { job } => {
                self.jobs.entry(job.clone()).or_default().running = false;
            }
            Event::ProjectCancelled => self.cancelled = true,
        }
        Ok(())
    }

    fn running(&self, job: &JobKey) -> bool {
        self.jobs.get(job).is_some_and(|state| state.running)
    }
}

pub fn replay(events: &[Event]) -> Result<Option<State>> {
    let Some((first, rest)) = events.split_first() else {
        return Ok(None);
    };
    let Event::ProjectCreated { question, fake } = first else {
        bail!("Event log does not start with project creation");
    };
    let mut state = State {
        question: question.clone(),
        fake: *fake,
        ..State::default()
    };
    for event in rest {
        state.apply(event)?;
    }
    Ok(Some(state))
}

fn check_agent(agent: &str) -> Result<()> {
    ensure!(AGENTS.contains(&agent), "Unknown agent: {agent}");
    Ok(())
}

pub fn decide(state: Option<&State>, command: Command) -> Result<Vec<Event>> {
    if let Command::Create { question, fake } = command {
        ensure!(state.is_none(), "Project already exists");
        ensure!(!question.trim().is_empty(), "Question cannot be empty");
        return Ok(vec![Event::ProjectCreated { question, fake }]);
    }
    let state = state.context("Unknown project")?;
    // Cancelling a running job is the only thing a cancelled project still accepts.
    if state.cancelled && !matches!(command, Command::CancelJob(_)) {
        bail!("Project is cancelled");
    }
    let events = match command {
        Command::Create { .. } => unreachable!("handled above"),
        Command::SubmitDraft {
            agent,
            alias,
            artifact,
        } => {
            check_agent(&agent)?;
            ensure!(
                !state.drafts.contains_key(&agent),
                "Draft already submitted"
            );
            vec![
                Event::DraftSubmitted {
                    agent: agent.clone(),
                    artifact,
                },
                Event::AliasAssigned { agent, alias },
            ]
        }
        Command::SubmitReview {
            reviewer,
            target,
            artifact,
        } => {
            check_agent(&reviewer)?;
            ensure!(
                state.drafts_complete(),
                "Independent draft barrier is not complete"
            );
            let (author, _) = state
                .drafts
                .iter()
                .find(|(_, draft)| draft.alias == target)
                .context("Unknown draft in this project")?;
            ensure!(*author != reviewer, "Self-review is forbidden");
            for ((other_reviewer, other_target), other) in &state.reviews {
                if *other_reviewer == reviewer {
                    ensure!(*other_target != target, "Review already submitted");
                    ensure!(
                        other.hash != artifact.hash,
                        "Review repeats this reviewer's other review"
                    );
                }
            }
            vec![Event::ReviewSubmitted {
                reviewer,
                target,
                artifact,
            }]
        }
        Command::StartJob(job) => {
            check_agent(&job.agent)?;
            if let Some(known) = state.jobs.get(&job) {
                ensure!(!known.succeeded, "Job already succeeded");
                ensure!(!known.running, "Job is already running");
                ensure!(known.attempts < MAX_ATTEMPTS, "Job has no attempts left");
            }
            vec![Event::JobStarted { job }]
        }
        Command::SucceedJob(job) => {
            ensure!(state.running(&job), "Job is not running");
            vec![Event::JobSucceeded { job }]
        }
        Command::FailJob(job, reason) => {
            ensure!(state.running(&job), "Job is not running");
            vec![Event::JobFailed { job, reason }]
        }
        Command::CancelJob(job) => {
            ensure!(state.running(&job), "Job is not running");
            vec![Event::JobCancelled { job }]
        }
        Command::Cancel => vec![Event::ProjectCancelled],
    };
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn apply(log: &mut Vec<Event>, command: Command) -> Result<Vec<Event>> {
        let state = replay(log)?;
        let events = decide(state.as_ref(), command)?;
        log.extend(events.clone());
        Ok(events)
    }

    fn artifact(hash: &str) -> ArtifactRef {
        ArtifactRef {
            hash: hash.into(),
            size: 1,
        }
    }

    fn draft(agent: &str) -> Command {
        Command::SubmitDraft {
            agent: agent.into(),
            alias: format!("alias-{agent}"),
            artifact: artifact(agent),
        }
    }

    fn review(reviewer: &str, author: &str, hash: &str) -> Command {
        Command::SubmitReview {
            reviewer: reviewer.into(),
            target: format!("alias-{author}"),
            artifact: artifact(hash),
        }
    }

    fn project() -> Vec<Event> {
        let mut log = Vec::new();
        apply(
            &mut log,
            Command::Create {
                question: "Q".into(),
                fake: false,
            },
        )
        .unwrap();
        log
    }

    fn drafted() -> Vec<Event> {
        let mut log = project();
        for agent in AGENTS {
            apply(&mut log, draft(agent)).unwrap();
        }
        log
    }

    fn job(agent: &str) -> JobKey {
        JobKey {
            phase: Phase::Draft,
            agent: agent.into(),
            target: None,
        }
    }

    fn error(log: &mut Vec<Event>, command: Command) -> String {
        apply(log, command).unwrap_err().to_string()
    }

    #[test]
    fn draft_emits_submission_and_alias() {
        let mut log = project();
        let events = apply(&mut log, draft("claude")).unwrap();
        assert!(matches!(
            events.as_slice(),
            [Event::DraftSubmitted { .. }, Event::AliasAssigned { .. }]
        ));
    }

    #[test]
    fn duplicate_and_unknown_agent_rejected() {
        let mut log = project();
        apply(&mut log, draft("claude")).unwrap();
        assert!(error(&mut log, draft("claude")).contains("already submitted"));
        assert!(error(&mut log, draft("gpt")).contains("Unknown agent"));
    }

    #[test]
    fn review_needs_all_drafts() {
        let mut log = project();
        apply(&mut log, draft("claude")).unwrap();
        apply(&mut log, draft("codex")).unwrap();
        assert_eq!(
            error(&mut log, review("codex", "claude", "r")),
            "Independent draft barrier is not complete"
        );
    }

    #[test]
    fn self_review_rejected() {
        let mut log = drafted();
        assert_eq!(
            error(&mut log, review("claude", "claude", "r")),
            "Self-review is forbidden"
        );
    }

    #[test]
    fn unknown_target_rejected() {
        let mut log = drafted();
        assert_eq!(
            error(&mut log, review("claude", "elsewhere", "r")),
            "Unknown draft in this project"
        );
    }

    #[test]
    fn same_review_twice_rejected() {
        let mut log = drafted();
        apply(&mut log, review("claude", "codex", "same")).unwrap();
        assert!(error(&mut log, review("claude", "antigravity", "same")).contains("repeats"));
        assert!(error(&mut log, review("claude", "codex", "other")).contains("already submitted"));
    }

    #[test]
    fn job_attempts_are_bounded() {
        let mut log = project();
        for _ in 0..MAX_ATTEMPTS {
            apply(&mut log, Command::StartJob(job("claude"))).unwrap();
            apply(
                &mut log,
                Command::FailJob(job("claude"), FailureReason::Timeout),
            )
            .unwrap();
        }
        assert!(error(&mut log, Command::StartJob(job("claude"))).contains("attempts"));
    }

    #[test]
    fn succeeded_job_never_restarts() {
        let mut log = project();
        apply(&mut log, Command::StartJob(job("claude"))).unwrap();
        assert!(apply(&mut log, Command::StartJob(job("claude"))).is_err());
        apply(&mut log, Command::SucceedJob(job("claude"))).unwrap();
        assert!(apply(&mut log, Command::StartJob(job("claude"))).is_err());
    }

    #[test]
    fn cancel_is_final() {
        let mut log = project();
        apply(&mut log, Command::StartJob(job("claude"))).unwrap();
        apply(&mut log, Command::Cancel).unwrap();
        for command in [
            draft("claude"),
            Command::StartJob(job("codex")),
            Command::SucceedJob(job("claude")),
            Command::Cancel,
        ] {
            assert_eq!(error(&mut log, command), "Project is cancelled");
        }
        apply(&mut log, Command::CancelJob(job("claude"))).unwrap();
    }
}
