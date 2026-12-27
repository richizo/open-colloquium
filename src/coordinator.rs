//! Use cases. The only module that sees both the event log and artifact bodies.

use crate::artifacts::ArtifactStore;
use crate::protocol::{decide, replay, Command, Event, State, AGENTS};
use crate::store::EventStore;
use anyhow::{ensure, Context, Result};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Actor recorded for actions taken by the human through the CLI.
const DIRECTOR: &str = "director";

pub struct Coordinator {
    store: EventStore,
    artifacts: ArtifactStore,
}

fn check_project(project: &str) -> Result<()> {
    ensure!(
        Uuid::parse_str(project).is_ok_and(|id| id.to_string() == project),
        "Unknown project"
    );
    Ok(())
}

impl Coordinator {
    pub fn open(db: &Path) -> Result<Self> {
        let store = EventStore::open(db)?;
        let parent = db
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        Ok(Self {
            store,
            artifacts: ArtifactStore::new(parent.join("artifacts")),
        })
    }

    fn state(&self, project: &str) -> Result<State> {
        check_project(project)?;
        replay(&self.store.load(project)?)?.context("Unknown project")
    }

    fn apply(&self, project: &str, actor: &str, command: Command) -> Result<Vec<Event>> {
        check_project(project)?;
        self.store
            .execute(project, actor, |log| decide(replay(log)?.as_ref(), command))
    }

    pub fn init(&self, question: &str, fake: bool) -> Result<String> {
        let project = Uuid::new_v4().to_string();
        let question = question.to_owned();
        self.apply(&project, DIRECTOR, Command::Create { question, fake })?;
        Ok(project)
    }

    pub fn question(&self, project: &str) -> Result<String> {
        Ok(self.state(project)?.question)
    }

    pub fn submit(&self, project: &str, agent: &str, body: &str) -> Result<()> {
        self.state(project)?;
        ensure!(!body.trim().is_empty(), "Draft cannot be empty");
        let command = Command::SubmitDraft {
            agent: agent.to_owned(),
            alias: Uuid::new_v4().to_string(),
            artifact: self.artifacts.put(project, body)?,
        };
        self.apply(project, DIRECTOR, command)?;
        Ok(())
    }

    /// Drafts as (author, alias, body), ordered by alias. Authors never leave this module.
    fn drafts(&self, project: &str, state: &State) -> Result<Vec<(String, String, String)>> {
        let mut drafts = state
            .drafts
            .iter()
            .map(|(agent, draft)| {
                let body = self.artifacts.get(project, &draft.artifact)?;
                Ok((agent.clone(), draft.alias.clone(), body))
            })
            .collect::<Result<Vec<_>>>()?;
        drafts.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(drafts)
    }

    pub fn review_packet(&self, project: &str, reviewer: &str) -> Result<String> {
        ensure!(AGENTS.contains(&reviewer), "Unknown agent: {reviewer}");
        let state = self.state(project)?;
        ensure!(
            state.drafts_complete(),
            "Independent draft barrier is not complete"
        );
        let mut out = format!("# Blind review\n\nQuestion: {}\n\n", state.question);
        out.push_str(include_str!("../prompts/review.md"));
        for (author, alias, body) in self.drafts(project, &state)? {
            if author != reviewer {
                out.push_str(&format!("\n\n## Draft {alias}\n\n{body}\n"));
            }
        }
        Ok(out)
    }

    pub fn review(&self, project: &str, reviewer: &str, alias: &str, body: &str) -> Result<()> {
        let state = self.state(project)?;
        ensure!(!body.trim().is_empty(), "Review cannot be empty");
        // Naming another draft would let a reader work out who wrote this review.
        let lowercase = body.to_lowercase();
        ensure!(
            !state
                .drafts
                .values()
                .any(|draft| draft.alias != alias && lowercase.contains(&draft.alias)),
            "Review mentions another draft's alias"
        );
        let command = Command::SubmitReview {
            reviewer: reviewer.to_owned(),
            target: alias.to_owned(),
            artifact: self.artifacts.put(project, body)?,
        };
        self.apply(project, DIRECTOR, command)?;
        Ok(())
    }

    pub fn synthesis_packet(&self, project: &str) -> Result<String> {
        let state = self.state(project)?;
        ensure!(state.reviews_complete(), "Review barrier is not complete");
        let mut out = format!("# Synthesis packet\n\nQuestion: {}\n\n", state.question);
        out.push_str(include_str!("../prompts/synthesis.md"));
        for (_, alias, body) in self.drafts(project, &state)? {
            out.push_str(&format!("\n\n## Draft {alias}\n\n{body}\n"));
            let mut reviews = state
                .reviews
                .iter()
                .filter(|((_, target), _)| *target == alias)
                .map(|(_, artifact)| self.artifacts.get(project, artifact))
                .collect::<Result<Vec<_>>>()?;
            // Never order by reviewer: a stable name order would reveal who wrote each review.
            reviews.sort();
            for (number, review) in reviews.iter().enumerate() {
                out.push_str(&format!("\n### Blind review {}\n\n{review}\n", number + 1));
            }
        }
        Ok(out)
    }

    /// Number of drafts and reviews.
    pub fn counts(&self, project: &str) -> Result<(usize, usize)> {
        let state = self.state(project)?;
        Ok((state.drafts.len(), state.reviews.len()))
    }

    pub fn cancel(&self, project: &str) -> Result<()> {
        self.state(project)?;
        self.apply(project, DIRECTOR, Command::Cancel)?;
        Ok(())
    }

    /// Checks the hash chain and every artifact the log refers to.
    pub fn verify(&self, project: &str) -> Result<()> {
        check_project(project)?;
        self.store.verify(project)?;
        let state = self.state(project)?;
        let drafts = state.drafts.values().map(|draft| &draft.artifact);
        for artifact in drafts.chain(state.reviews.values()) {
            self.artifacts.get(project, artifact)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use anyhow::{Context, Result};
    use uuid::Uuid;

    fn coordinator() -> (Coordinator, PathBuf) {
        let db = temp_dir().join("state.sqlite");
        (Coordinator::open(&db).unwrap(), db)
    }

    fn drafted(c: &Coordinator) -> String {
        let project = c.init("Test question", false).unwrap();
        for (number, agent) in AGENTS.iter().enumerate() {
            c.submit(&project, agent, &format!("Finding number {number}"))
                .unwrap();
        }
        project
    }

    /// (author, alias) pairs, read from the log the way only the coordinator may.
    fn aliases(c: &Coordinator, project: &str) -> Vec<(String, String)> {
        let state = c.state(project).unwrap();
        state
            .drafts
            .into_iter()
            .map(|(agent, draft)| (agent, draft.alias))
            .collect()
    }

    fn review_all(c: &Coordinator, project: &str) {
        for reviewer in AGENTS {
            for (number, (author, alias)) in aliases(c, project).iter().enumerate() {
                if author != reviewer {
                    c.review(project, reviewer, alias, &format!("Review {number}"))
                        .unwrap();
                }
            }
        }
    }

    #[test]
    fn barriers_and_blind_reviews() -> Result<()> {
        let (c, _) = coordinator();
        let p = c.init("Test question", false)?;
        c.submit(&p, "claude", "Independent finding A")?;
        assert!(c.review_packet(&p, "codex").is_err());
        assert!(c.submit(&p, "claude", "Replacement").is_err());
        c.submit(&p, "codex", "Independent finding B")?;
        c.submit(&p, "antigravity", "Independent finding C")?;
        let packet = c.review_packet(&p, "claude")?;
        assert!(!packet.contains("Independent finding A"));
        assert!(!packet.contains("codex"));
        assert!(packet.contains("Independent finding B"));
        assert!(c.synthesis_packet(&p).is_err());
        for reviewer in AGENTS {
            for (author, alias) in aliases(&c, &p) {
                if author == reviewer {
                    assert!(c.review(&p, reviewer, &alias, "test").is_err());
                } else {
                    let body = format!("Review evidence for {alias}");
                    c.review(&p, reviewer, &alias, &body)?;
                }
            }
        }
        assert_eq!(c.counts(&p)?, (3, 6));
        assert!(c.synthesis_packet(&p)?.contains("Independent finding C"));
        Ok(())
    }

    #[test]
    fn synthesis_review_order_does_not_follow_reviewer_names() -> Result<()> {
        let (c, _) = coordinator();
        let p = drafted(&c);
        let drafts = aliases(&c, &p);
        let target = drafts
            .iter()
            .find(|(author, _)| author == "antigravity")
            .map(|(_, alias)| alias.clone())
            .context("no draft")?;
        // Bodies sort opposite to reviewer names, so name ordering is detectable.
        c.review(&p, "claude", &target, "zulu review")?;
        c.review(&p, "codex", &target, "alpha review")?;
        for reviewer in AGENTS {
            for (number, (author, alias)) in drafts.iter().enumerate() {
                if author != reviewer && *alias != target {
                    c.review(&p, reviewer, alias, &format!("other review {number}"))?;
                }
            }
        }
        let packet = c.synthesis_packet(&p)?;
        let alpha = packet
            .find("alpha review")
            .context("alpha review missing")?;
        let zulu = packet.find("zulu review").context("zulu review missing")?;
        assert!(alpha < zulu);
        Ok(())
    }

    #[test]
    fn packets_never_name_agents() {
        let (c, _) = coordinator();
        let p = drafted(&c);
        let mut packets = vec![c.review_packet(&p, "claude").unwrap()];
        review_all(&c, &p);
        packets.push(c.synthesis_packet(&p).unwrap());
        for packet in packets {
            for agent in AGENTS {
                assert!(!packet.to_lowercase().contains(agent), "{agent}");
            }
        }
    }

    #[test]
    fn review_mentioning_other_alias_rejected() {
        let (c, _) = coordinator();
        let p = drafted(&c);
        let others: Vec<_> = aliases(&c, &p)
            .into_iter()
            .filter(|(author, _)| author != "claude")
            .map(|(_, alias)| alias)
            .collect();
        let body = format!("Compared with {}", others[1].to_uppercase());
        assert!(c.review(&p, "claude", &others[0], &body).is_err());
        let body = format!("About draft {}", others[0]);
        c.review(&p, "claude", &others[0], &body).unwrap();
    }

    #[test]
    fn empty_input_rejected() {
        let (c, _) = coordinator();
        assert!(c.init("  ", false).is_err());
        let p = c.init("Q", false).unwrap();
        assert!(c.submit(&p, "claude", " \n").is_err());
        let p = drafted(&c);
        let (_, alias) = aliases(&c, &p).pop().unwrap();
        assert!(c.review(&p, "antigravity", &alias, "").is_err());
    }

    #[test]
    fn state_survives_reopen() {
        let (c, db) = coordinator();
        let p = drafted(&c);
        drop(c);
        let c = Coordinator::open(&db).unwrap();
        review_all(&c, &p);
        assert_eq!(c.counts(&p).unwrap(), (3, 6));
        c.verify(&p).unwrap();
    }

    #[test]
    fn verify_detects_missing_artifact() {
        let (c, db) = coordinator();
        let p = drafted(&c);
        c.verify(&p).unwrap();
        let directory = db.parent().unwrap().join("artifacts").join(&p);
        let file = std::fs::read_dir(directory).unwrap().next().unwrap();
        std::fs::remove_file(file.unwrap().path()).unwrap();
        assert!(c.verify(&p).is_err());
    }

    #[test]
    fn non_uuid_project_is_unknown() {
        let (c, db) = coordinator();
        let p = "../x";
        let results = [
            c.question(p).map(drop),
            c.submit(p, "claude", "body"),
            c.review_packet(p, "claude").map(drop),
            c.review(p, "claude", &Uuid::new_v4().to_string(), "body"),
            c.synthesis_packet(p).map(drop),
            c.counts(p).map(drop),
            c.cancel(p),
            c.verify(p),
        ];
        for result in results {
            assert_eq!(result.unwrap_err().to_string(), "Unknown project");
        }
        assert!(!db.parent().unwrap().join("artifacts").exists());
    }
}
