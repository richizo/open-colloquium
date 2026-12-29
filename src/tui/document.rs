//! Text that fills the body of the screen, and the files that documents are saved to.

use crate::{
    coordinator::check_private,
    store::{create_private_dir, private_file},
    tui::view::log_line,
};
use anyhow::{Context, Result};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// A line, and one of the rows that it is wrapped into.
pub type Position = (usize, usize);

/// Moves through lines by the rows that they take on the screen.
pub(super) struct Pager<'a> {
    pub lines: &'a [String],
    pub width: usize,
    /// The rows of a page.
    pub height: usize,
}

impl Pager<'_> {
    fn rows(&self, line: usize) -> usize {
        log_line(&self.lines[line], self.width).len()
    }

    /// The row that is `count` rows before this one, or the first.
    fn back(&self, (mut line, mut row): Position, mut count: usize) -> Position {
        while count > row {
            if line == 0 {
                return (0, 0);
            }
            count -= row + 1;
            line -= 1;
            row = self.rows(line) - 1;
        }
        (line, row - count)
    }

    /// The row that is `count` rows after this one, if the text goes that far.
    fn forward(&self, (mut line, mut row): Position, mut count: usize) -> Option<Position> {
        loop {
            let left = self.rows(line) - 1 - row;
            if count <= left {
                return Some((line, row + count));
            }
            count -= left + 1;
            line += 1;
            row = 0;
            if line == self.lines.len() {
                return None;
            }
        }
    }

    /// The last row shown after moving by `count` rows. `None` follows the end, also as an answer.
    pub fn moved(&self, scroll: Option<Position>, older: bool, count: usize) -> Option<Position> {
        let last = self.lines.len().checked_sub(1)?;
        let end = (last, self.rows(last) - 1);
        // The last row of the first page. There is none if the whole text fits.
        let top = self.forward((0, 0), self.height - 1)?;
        let shown = scroll.map_or(end, |(line, row)| {
            let line = line.min(last);
            (line, row.min(self.rows(line) - 1)).max(top)
        });
        let next = if older {
            Some(self.back(shown, count).max(top))
        } else {
            self.forward(shown, count)
        };
        next.filter(|&next| next < end)
    }
}

/// A document, or the text of a paste area.
#[derive(Debug, Default)]
pub struct Text {
    /// Split at each line end, so an empty last line stands for a final line end.
    lines: Vec<String>,
    /// As `App::scroll`.
    pub scroll: Option<Position>,
}

impl Text {
    pub fn new(body: &str) -> Self {
        let mut text = Self::default();
        text.push(body);
        text
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn body(&self) -> String {
        self.lines.join("\n")
    }

    /// Adds text at the end. Terminals paste a line end as a carriage return, which the coordinator
    /// would remove.
    pub fn push(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut parts = text.split('\n');
        if let (Some(last), Some(first)) = (self.lines.last_mut(), parts.next()) {
            last.push_str(first);
        } else {
            parts = text.split('\n');
        }
        self.lines.extend(parts.map(str::to_owned));
    }

    /// Removes the last character or line end.
    pub fn pop(&mut self) {
        if let Some(last) = self.lines.last_mut() {
            if last.pop().is_none() {
                self.lines.pop();
            }
        }
    }
}

/// Writes a new file that only the owner can read. The directory is made private if it is created.
pub fn save(dir: &Path, kind: &str, body: &str) -> Result<PathBuf> {
    let path = dir.join(format!("{kind}-{}.md", Uuid::new_v4()));
    let advice = "start the program in another directory";
    check_private(std::slice::from_ref(&path), advice)?;
    create_private_dir(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    write_new(&path, body)?;
    Ok(path)
}

/// Fails if the file exists.
fn write_new(path: &Path, body: &str) -> Result<()> {
    let failed = || format!("Cannot save {}", path.display());
    let mut file = private_file()
        .create_new(true)
        .open(path)
        .with_context(failed)?;
    if let Err(error) = file.write_all(body.as_bytes()) {
        // Half a document is of no use, and nobody would be reminded to delete it.
        let _ = fs::remove_file(path);
        return Err(error).with_context(failed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{agent_readable_dir, temp_dir};

    #[cfg(unix)]
    #[test]
    fn saved_file_is_private_and_unique() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = temp_dir().join("runs");
        let first = save(&dir, "prompt", "one").unwrap();
        let second = save(&dir, "prompt", "two").unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(&first).unwrap(), "one");
        assert_eq!(fs::read_to_string(&second).unwrap(), "two");
        assert_eq!((mode(&dir), mode(&first)), (0o700, 0o600));
        let name = first.file_name().unwrap().to_str().unwrap();
        let id = name.strip_prefix("prompt-").unwrap();
        Uuid::parse_str(id.strip_suffix(".md").unwrap()).unwrap();
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn nothing_is_saved_where_agents_can_read() {
        let dir = agent_readable_dir();
        let error = save(&dir, "prompt", "x").unwrap_err().to_string();
        assert!(error.contains("agents can"), "{error}");
        assert!(!dir.exists());
    }

    #[test]
    fn an_existing_file_is_never_overwritten() {
        let dir = temp_dir();
        fs::create_dir(&dir).unwrap();
        let path = dir.join("prompt.md");
        fs::write(&path, "kept, and longer").unwrap();
        write_new(&path, "new").unwrap_err();
        assert_eq!(fs::read_to_string(&path).unwrap(), "kept, and longer");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn text_is_built_from_pastes_and_keys() {
        let mut text = Text::default();
        assert_eq!(text.body(), "");
        text.pop();
        text.push("a\r\nb\rc\n");
        assert_eq!(text.lines(), ["a", "b", "c", ""]);
        text.push("d");
        text.push("\n\n");
        assert_eq!(text.body(), "a\nb\nc\nd\n\n");
        for _ in 0..3 {
            text.pop();
        }
        assert_eq!(text.body(), "a\nb\nc\n");
        text.pop();
        text.pop();
        assert_eq!(text.body(), "a\nb\n");
    }
}
