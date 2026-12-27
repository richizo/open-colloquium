use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};
use std::path::Path;
use uuid::Uuid;

pub mod adapters;
pub mod artifacts;
pub mod protocol;
pub mod store;
#[cfg(test)]
mod testutil;

pub const AGENTS: [&str; 3] = ["claude", "codex", "antigravity"];

pub struct Council {
    db: Connection,
}

impl Council {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS projects(
              id TEXT PRIMARY KEY, question TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS drafts(
              project TEXT NOT NULL REFERENCES projects(id),
              agent TEXT NOT NULL, alias TEXT NOT NULL UNIQUE, body TEXT NOT NULL,
              PRIMARY KEY(project,agent));
             CREATE TABLE IF NOT EXISTS reviews(
              project TEXT NOT NULL, reviewer TEXT NOT NULL, target TEXT NOT NULL,
              body TEXT NOT NULL, PRIMARY KEY(project,reviewer,target),
              FOREIGN KEY(project,reviewer) REFERENCES drafts(project,agent),
              FOREIGN KEY(target) REFERENCES drafts(alias));",
        )?;
        Ok(Self { db })
    }

    pub fn init(&self, question: &str) -> Result<String> {
        if question.trim().is_empty() {
            bail!("Question cannot be empty");
        }
        let id = Uuid::new_v4().to_string();
        self.db
            .execute("INSERT INTO projects VALUES (?1,?2)", params![id, question])?;
        Ok(id)
    }

    pub fn question(&self, project: &str) -> Result<String> {
        self.db
            .query_row(
                "SELECT question FROM projects WHERE id=?1",
                [project],
                |r| r.get(0),
            )
            .context("Unknown project")
    }

    fn check_agent(agent: &str) -> Result<()> {
        if !AGENTS.contains(&agent) {
            bail!("Unknown agent: {agent}");
        }
        Ok(())
    }

    pub fn submit(&self, project: &str, agent: &str, body: &str) -> Result<()> {
        Self::check_agent(agent)?;
        self.question(project)?;
        if body.trim().is_empty() {
            bail!("Draft cannot be empty");
        }
        // Drafts are write-once. No read API exposes other drafts before the barrier.
        self.db
            .execute(
                "INSERT INTO drafts VALUES (?1,?2,?3,?4)",
                params![project, agent, Uuid::new_v4().to_string(), body],
            )
            .context("Draft already submitted or cannot be saved")?;
        Ok(())
    }

    pub fn counts(&self, project: &str) -> Result<(i64, i64)> {
        self.question(project)?;
        let drafts = self.db.query_row(
            "SELECT count(*) FROM drafts WHERE project=?1",
            [project],
            |r| r.get(0),
        )?;
        let reviews = self.db.query_row(
            "SELECT count(*) FROM reviews WHERE project=?1",
            [project],
            |r| r.get(0),
        )?;
        Ok((drafts, reviews))
    }

    pub fn review_packet(&self, project: &str, reviewer: &str) -> Result<String> {
        Self::check_agent(reviewer)?;
        if self.counts(project)?.0 != AGENTS.len() as i64 {
            bail!("Independent draft barrier is not complete");
        }
        let mut out = format!(
            "# Blind review\n\nQuestion: {}\n\n",
            self.question(project)?
        );
        out.push_str(include_str!("../prompts/review.md"));
        let mut stmt = self.db.prepare(
            "SELECT alias,body FROM drafts WHERE project=?1 AND agent!=?2 ORDER BY alias",
        )?;
        let rows = stmt.query_map(params![project, reviewer], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (alias, body) = row?;
            out.push_str(&format!("\n\n## Draft {alias}\n\n{body}\n"));
        }
        Ok(out)
    }

    pub fn review(&self, project: &str, reviewer: &str, alias: &str, body: &str) -> Result<()> {
        Self::check_agent(reviewer)?;
        if self.counts(project)?.0 != AGENTS.len() as i64 {
            bail!("Draft barrier is not complete");
        }
        if body.trim().is_empty() {
            bail!("Review cannot be empty");
        }
        let author: String = self
            .db
            .query_row(
                "SELECT agent FROM drafts WHERE project=?1 AND alias=?2",
                params![project, alias],
                |r| r.get(0),
            )
            .context("Unknown draft in this project")?;
        if author == reviewer {
            bail!("Self-review is forbidden");
        }
        self.db
            .execute(
                "INSERT INTO reviews VALUES (?1,?2,?3,?4)",
                params![project, reviewer, alias, body],
            )
            .context("Review already submitted or cannot be saved")?;
        Ok(())
    }

    pub fn synthesis_packet(&self, project: &str) -> Result<String> {
        let (drafts, reviews) = self.counts(project)?;
        let n = AGENTS.len() as i64;
        if drafts != n || reviews != n * (n - 1) {
            bail!("Review barrier is not complete");
        }
        let mut out = format!(
            "# Synthesis packet\n\nQuestion: {}\n\n",
            self.question(project)?
        );
        out.push_str(include_str!("../prompts/synthesis.md"));
        let mut stmt = self
            .db
            .prepare("SELECT alias,body FROM drafts WHERE project=?1 ORDER BY alias")?;
        for row in stmt.query_map([project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (alias, body) = row?;
            out.push_str(&format!("\n\n## Draft {alias}\n\n{body}\n"));
            // Never order by reviewer: a stable name order would reveal who wrote each review.
            let mut reviews = self
                .db
                .prepare("SELECT body FROM reviews WHERE project=?1 AND target=?2 ORDER BY body")?;
            for (i, review) in reviews
                .query_map(params![project, alias], |r| r.get::<_, String>(0))?
                .enumerate()
            {
                out.push_str(&format!("\n### Blind review {}\n\n{}\n", i + 1, review?));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barriers_and_blind_reviews() -> Result<()> {
        let c = Council::open(Path::new(":memory:"))?;
        let p = c.init("Test question")?;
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
        let mut stmt =
            c.db.prepare("SELECT agent,alias FROM drafts WHERE project=?1")?;
        let entries = stmt
            .query_map([&p], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for reviewer in AGENTS {
            for (author, alias) in &entries {
                if author == reviewer {
                    assert!(c.review(&p, reviewer, alias, "test").is_err());
                } else {
                    c.review(&p, reviewer, alias, "Review evidence")?;
                }
            }
        }
        assert_eq!(c.counts(&p)?, (3, 6));
        assert!(c.synthesis_packet(&p)?.contains("Independent finding C"));
        Ok(())
    }

    #[test]
    fn synthesis_review_order_does_not_follow_reviewer_names() -> Result<()> {
        let c = Council::open(Path::new(":memory:"))?;
        let p = c.init("Test question")?;
        for agent in AGENTS {
            c.submit(&p, agent, &format!("Finding by {agent}"))?;
        }
        let target: String = c.db.query_row(
            "SELECT alias FROM drafts WHERE project=?1 AND agent='antigravity'",
            [&p],
            |r| r.get(0),
        )?;
        // Bodies sort opposite to reviewer names, so name ordering is detectable.
        c.review(&p, "claude", &target, "zulu review")?;
        c.review(&p, "codex", &target, "alpha review")?;
        let mut stmt =
            c.db.prepare("SELECT alias FROM drafts WHERE project=?1 AND agent!=?2")?;
        for reviewer in AGENTS {
            for alias in stmt
                .query_map(params![p, reviewer], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
            {
                if alias != target {
                    c.review(&p, reviewer, &alias, "other review")?;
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
}
