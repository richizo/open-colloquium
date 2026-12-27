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

/// The tool that answered a job, recorded so that a result can be traced to a version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub name: String,
    pub version: String,
}

/// Where a job's proxy was asked to connect. The agent chose these names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Egress {
    /// Hosts to which a connection was attempted.
    pub contacted: Vec<String>,
    /// `host:port` destinations that were refused or did not resolve.
    pub refused: Vec<String>,
    /// How many known names do not fit in the two lists.
    pub omitted: usize,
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
        // Logs written before providers were recorded have no such field.
        #[serde(default)]
        provider: Option<ProviderInfo>,
    },
    // `egress` is absent if it is not known: in older logs, for a job that a dead coordinator left
    // running and for a provider without a proxy.
    JobSucceeded {
        job: JobKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        egress: Option<Egress>,
    },
    JobFailed {
        job: JobKey,
        reason: FailureReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        egress: Option<Egress>,
    },
    JobCancelled {
        job: JobKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        egress: Option<Egress>,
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
    StartJob(JobKey, Option<ProviderInfo>),
    SucceedJob(JobKey, Option<Egress>),
    FailJob(JobKey, FailureReason, Option<Egress>),
    CancelJob(JobKey, Option<Egress>),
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
            Event::JobStarted { job, .. } => {
                let state = self.jobs.entry(job.clone()).or_default();
                state.attempts += 1;
                state.running = true;
            }
            Event::JobSucceeded { job, .. } => {
                let state = self.jobs.entry(job.clone()).or_default();
                state.running = false;
                state.succeeded = true;
            }
            Event::JobFailed { job, .. } | Event::JobCancelled { job, .. } => {
                self.jobs.entry(job.clone()).or_default().running = false;
            }
            Event::ProjectCancelled => self.cancelled = true,
        }
        Ok(())
    }

    /// Whether the draft or review this job would produce is already recorded.
    pub fn filled(&self, job: &JobKey) -> bool {
        match &job.target {
            None => self.drafts.contains_key(&job.agent),
            Some(target) => self
                .reviews
                .contains_key(&(job.agent.clone(), target.clone())),
        }
    }

    fn check_job(&self, job: &JobKey) -> Result<()> {
        check_agent(&job.agent)?;
        match (job.phase, &job.target) {
            (Phase::Draft, None) => {}
            (Phase::Draft, Some(_)) => bail!("Draft job has a target"),
            (Phase::Review, None) => bail!("Review job has no target"),
            (Phase::Review, Some(target)) => self.check_review_target(&job.agent, target)?,
        }
        ensure!(!self.filled(job), "Job slot is already filled");
        Ok(())
    }

    fn check_review_target(&self, reviewer: &str, target: &str) -> Result<()> {
        ensure!(
            self.drafts_complete(),
            "Independent draft barrier is not complete"
        );
        let (author, _) = self
            .drafts
            .iter()
            .find(|(_, draft)| draft.alias == target)
            .context("Unknown draft in this project")?;
        ensure!(author != reviewer, "Self-review is forbidden");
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
    if state.cancelled && !matches!(command, Command::CancelJob(..)) {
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
            state.check_review_target(&reviewer, &target)?;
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
        Command::StartJob(job, provider) => {
            if let Some(known) = state.jobs.get(&job) {
                ensure!(!known.succeeded, "Job already succeeded");
                ensure!(!known.running, "Job is already running");
                ensure!(known.attempts < MAX_ATTEMPTS, "Job has no attempts left");
            }
            state.check_job(&job)?;
            vec![Event::JobStarted { job, provider }]
        }
        Command::SucceedJob(job, egress) => {
            ensure!(state.running(&job), "Job is not running");
            vec![Event::JobSucceeded { job, egress }]
        }
        Command::FailJob(job, reason, egress) => {
            ensure!(state.running(&job), "Job is not running");
            vec![Event::JobFailed {
                job,
                reason,
                egress,
            }]
        }
        Command::CancelJob(job, egress) => {
            ensure!(state.running(&job), "Job is not running");
            vec![Event::JobCancelled { job, egress }]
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
            apply(&mut log, Command::StartJob(job("claude"), None)).unwrap();
            apply(
                &mut log,
                Command::FailJob(job("claude"), FailureReason::Timeout, None),
            )
            .unwrap();
        }
        assert!(error(&mut log, Command::StartJob(job("claude"), None)).contains("attempts"));
    }

    #[test]
    fn succeeded_job_never_restarts() {
        let mut log = project();
        apply(&mut log, Command::StartJob(job("claude"), None)).unwrap();
        assert!(apply(&mut log, Command::StartJob(job("claude"), None)).is_err());
        apply(&mut log, Command::SucceedJob(job("claude"), None)).unwrap();
        assert!(apply(&mut log, Command::StartJob(job("claude"), None)).is_err());
    }

    #[test]
    fn cancel_is_final() {
        let mut log = project();
        apply(&mut log, Command::StartJob(job("claude"), None)).unwrap();
        apply(&mut log, Command::Cancel).unwrap();
        for command in [
            draft("claude"),
            Command::StartJob(job("codex"), None),
            Command::SucceedJob(job("claude"), None),
            Command::Cancel,
        ] {
            assert_eq!(error(&mut log, command), "Project is cancelled");
        }
        apply(&mut log, Command::CancelJob(job("claude"), None)).unwrap();
    }

    fn review_job(reviewer: &str, author: &str) -> JobKey {
        JobKey {
            phase: Phase::Review,
            agent: reviewer.into(),
            target: Some(format!("alias-{author}")),
        }
    }

    fn start(job: JobKey) -> Command {
        Command::StartJob(job, None)
    }

    #[test]
    fn start_job_needs_open_slot() {
        let mut log = project();
        apply(&mut log, draft("claude")).unwrap();
        assert!(error(&mut log, start(job("claude"))).contains("already filled"));
        let mut log = drafted();
        apply(&mut log, review("claude", "codex", "r")).unwrap();
        assert!(error(&mut log, start(review_job("claude", "codex"))).contains("already filled"));
        apply(&mut log, start(review_job("claude", "antigravity"))).unwrap();
    }

    #[test]
    fn review_job_needs_draft_barrier() {
        let mut log = project();
        apply(&mut log, draft("claude")).unwrap();
        assert_eq!(
            error(&mut log, start(review_job("codex", "claude"))),
            "Independent draft barrier is not complete"
        );
    }

    #[test]
    fn self_review_job_rejected() {
        let mut log = drafted();
        assert_eq!(
            error(&mut log, start(review_job("claude", "claude"))),
            "Self-review is forbidden"
        );
    }

    #[test]
    fn malformed_job_rejected() {
        let mut log = drafted();
        assert_eq!(
            error(&mut log, start(review_job("claude", "elsewhere"))),
            "Unknown draft in this project"
        );
        let mut targetless = review_job("claude", "codex");
        targetless.target = None;
        assert_eq!(
            error(&mut log, start(targetless)),
            "Review job has no target"
        );
        let mut log = project();
        let mut targeted = job("claude");
        targeted.target = Some("alias-codex".into());
        assert_eq!(error(&mut log, start(targeted)), "Draft job has a target");
    }

    #[test]
    fn job_start_records_provider() {
        let mut log = project();
        let provider = ProviderInfo {
            name: "name".into(),
            version: "1.0".into(),
        };
        let command = Command::StartJob(job("claude"), Some(provider.clone()));
        let events = apply(&mut log, command).unwrap();
        assert_eq!(
            events,
            [Event::JobStarted {
                job: job("claude"),
                provider: Some(provider),
            }]
        );
    }

    #[test]
    fn old_job_ends_still_load_and_keep_their_form() {
        let job = r#""job":{"phase":"Draft","agent":"claude","target":null}"#;
        for json in [
            format!(r#"{{"kind":"JobSucceeded",{job}}}"#),
            format!(r#"{{"kind":"JobFailed",{job},"reason":"Timeout"}}"#),
            format!(r#"{{"kind":"JobCancelled",{job}}}"#),
        ] {
            let event: Event = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&event).unwrap(), json);
        }
    }

    #[test]
    fn job_ends_record_egress() {
        let egress = Some(Egress {
            contacted: vec!["a.example".into()],
            refused: vec!["b.example:80".into()],
            omitted: 1,
        });
        for command in [
            Command::SucceedJob(job("claude"), egress.clone()),
            Command::FailJob(job("claude"), FailureReason::Timeout, egress.clone()),
            Command::CancelJob(job("claude"), egress.clone()),
        ] {
            let mut log = project();
            apply(&mut log, start(job("claude"))).unwrap();
            let events = apply(&mut log, command).unwrap();
            let (Event::JobSucceeded { egress: seen, .. }
            | Event::JobFailed { egress: seen, .. }
            | Event::JobCancelled { egress: seen, .. }) = &events[0]
            else {
                panic!("{events:?}");
            };
            assert_eq!(*seen, egress);
        }
    }

    #[test]
    fn old_job_started_still_loads() {
        let json =
            r#"{"kind":"JobStarted","job":{"phase":"Draft","agent":"claude","target":null}}"#;
        let event: Event = serde_json::from_str(json).unwrap();
        assert_eq!(
            event,
            Event::JobStarted {
                job: job("claude"),
                provider: None,
            }
        );
    }
}
