//! The types of the conversation history.

use std::fmt;
use std::ops::Range;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::text::{safe_label, safe_path};

/// An agent CLI that keeps conversations on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
    /// OpenCode.
    Opencode,
}

impl Provider {
    /// All providers, in the order of the status report.
    pub const ALL: [Provider; 3] = [Provider::Claude, Provider::Codex, Provider::Opencode];

    /// The id of the provider in a setting, an option and a conversation
    /// key, for example `claude`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }

    /// The display name, for example `Claude Code`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Opencode => "OpenCode",
        }
    }

    /// The provider with this id.
    pub fn parse(id: &str) -> Option<Provider> {
        Self::ALL.into_iter().find(|provider| provider.id() == id)
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// How `bdm` knows a value of a [`Link`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Certainty {
    /// A record of the session store has the session id of the conversation.
    Recorded,
    /// `bdm` derived the value from the working directory, the run time or
    /// the branch. The value can be wrong.
    Inferred,
}

/// A value of a [`Link`] with its certainty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Linked {
    /// The session name or the bead id, as one safe line: the value can
    /// come from a branch or a directory name of a provider file.
    pub value: String,
    /// How `bdm` knows the value.
    pub certainty: Certainty,
}

impl Linked {
    pub(crate) fn recorded(value: impl Into<String>) -> Self {
        Self {
            value: safe_label(&value.into()),
            certainty: Certainty::Recorded,
        }
    }

    pub(crate) fn inferred(value: impl Into<String>) -> Self {
        Self {
            value: safe_label(&value.into()),
            certainty: Certainty::Inferred,
        }
    }

    /// The value, with `?` after an inferred value.
    pub fn label(&self) -> String {
        match self.certainty {
            Certainty::Recorded => self.value.clone(),
            Certainty::Inferred => format!("{}?", self.value),
        }
    }
}

/// The agent session, the bead and the owner of a conversation. `None`
/// means that `bdm` does not know the value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// The name of the agent session of `bdm`.
    pub session: Option<Linked>,
    /// The bead id.
    pub bead: Option<Linked>,
    /// The owner of a helper session: the name of the project session that
    /// started it.
    pub owner: Option<String>,
}

/// Where the working directory of a conversation is in the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind", content = "name")]
pub enum Place {
    /// The project root.
    Root,
    /// A worktree of the project, or a directory in it. The value is the
    /// directory name of the worktree.
    Worktree(String),
    /// A directory in the project root that is not a worktree.
    Subdirectory,
}

impl Place {
    /// A short text, for example `worktree bdm-x-1`.
    pub fn label(&self) -> String {
        match self {
            Self::Root => "project root".to_owned(),
            Self::Worktree(name) => format!("worktree {}", safe_label(name)),
            Self::Subdirectory => "subdirectory".to_owned(),
        }
    }
}

/// One conversation of a provider: the data of its first records, without
/// its entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    /// The provider that wrote the conversation.
    pub provider: Provider,
    /// The session id of the provider, as one safe line.
    pub id: String,
    /// The file of the provider.
    pub file: PathBuf,
    /// The working directory of the first record.
    pub cwd: PathBuf,
    /// The place of the working directory in the project.
    pub place: Place,
    /// The git branch of the first record, as one safe line. `None`: the
    /// records do not have it.
    pub branch: Option<String>,
    /// The time of the first record. `None`: the records have no time.
    pub started_at: Option<DateTime<Utc>>,
    /// The time of the last change of the file. `None`: the file system
    /// does not give it.
    pub updated_at: Option<DateTime<Utc>>,
    /// The first operator prompt in the first records, as one line. `None`:
    /// the first records have no operator prompt.
    pub title: Option<String>,
    /// The agent session, the bead and the owner.
    pub link: Link,
}

impl Conversation {
    /// The key of the conversation: the provider id, `:` and the session id
    /// of the provider, for example `claude:1f0c9a2e-…`.
    pub fn key(&self) -> String {
        format!("{}:{}", self.provider.id(), self.id)
    }

    /// The key with the first characters of the session id: 16 for
    /// OpenCode, 8 for the other providers. An OpenCode id is `ses_` and 12
    /// digits of the time, so all sessions of some minutes have the same
    /// first 8 characters.
    pub fn short_key(&self) -> String {
        let length = match self.provider {
            Provider::Opencode => 16,
            Provider::Claude | Provider::Codex => 8,
        };
        let short: String = self.id.chars().take(length).collect();
        format!("{}:{short}", self.provider.id())
    }

    /// The time for the order and the date filters: the last change, else
    /// the first record.
    pub fn time(&self) -> Option<DateTime<Utc>> {
        self.updated_at.or(self.started_at)
    }
}

/// Who wrote an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Author {
    /// The operator typed the text.
    Operator,
    /// A prompt that the operator, `bdm` or another agent session wrote:
    /// the first prompt of a bead session, and each prompt of a helper
    /// session.
    Unverified,
    /// A program wrote the text into the turn of the user: a command
    /// wrapper, the summary of a compaction or the environment context.
    Generated,
    /// A visible reply of the agent.
    Agent,
}

impl Author {
    /// The label of the author in the output, for example `operator`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Unverified => "prompt?",
            Self::Generated => "generated",
            Self::Agent => "agent",
        }
    }

    /// True for a prompt: the text of the operator, or a prompt with an
    /// author that `bdm` cannot verify.
    pub fn is_prompt(self) -> bool {
        matches!(self, Self::Operator | Self::Unverified)
    }
}

/// One prompt or one reply of a conversation. The text is safe to print: it
/// has no escape sequence and no control character other than the line
/// break and the tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The number of the entry in its conversation. The first entry has the
    /// number 1.
    pub index: usize,
    /// Who wrote the text.
    pub author: Author,
    /// The time of the record. `None`: the record has no time.
    pub time: Option<DateTime<Utc>>,
    /// The text.
    pub text: String,
    /// The text of the record was longer, and `bdm` cut it.
    pub truncated: bool,
}

/// The entries of one conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Loaded {
    /// The entries in the order of the file.
    pub entries: Vec<Entry>,
    /// The lines that `bdm` could not use.
    pub skipped: SkippedLines,
}

/// The lines of a provider file that gave no record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedLines {
    /// Complete lines that are not a JSON object of a known form.
    pub malformed: usize,
    /// Lines longer than the line limit.
    pub too_long: usize,
    /// The last line has no line break and is not complete JSON: the
    /// provider writes it at this time, or its write stopped.
    pub partial: bool,
}

impl SkippedLines {
    /// True when `bdm` used each line.
    pub fn is_empty(&self) -> bool {
        self.malformed == 0 && self.too_long == 0 && !self.partial
    }
}

/// A source or a file that gave no result. A problem never stops the other
/// results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// The provider of the source.
    pub provider: Provider,
    /// The directory or the file.
    pub path: PathBuf,
    /// What is wrong.
    pub reason: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {}: {}",
            self.provider.name(),
            safe_path(&self.path),
            safe_label(&self.reason)
        )
    }
}

/// The exchanges of `entries`, as index ranges. An exchange starts at a
/// prompt and ends before the next prompt. Entries before the first prompt
/// are one exchange.
pub fn exchanges(entries: &[Entry]) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (i, entry) in entries.iter().enumerate() {
        if entry.author.is_prompt() && i > start {
            ranges.push(start..i);
            start = i;
        }
    }
    if start < entries.len() {
        ranges.push(start..entries.len());
    }
    ranges
}

/// The exchange that contains the entry at the position `at` of `entries`.
pub fn exchange_at(entries: &[Entry], at: usize) -> Range<usize> {
    let at = at.min(entries.len().saturating_sub(1));
    let start = (0..=at)
        .rev()
        .find(|&i| entries.get(i).is_some_and(|entry| entry.author.is_prompt()))
        .unwrap_or(0);
    let end = (at + 1..entries.len())
        .find(|&i| entries[i].author.is_prompt())
        .unwrap_or(entries.len());
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(index: usize, author: Author) -> Entry {
        Entry {
            index,
            author,
            time: None,
            text: format!("text {index}"),
            truncated: false,
        }
    }

    #[test]
    fn a_provider_has_an_id_and_a_name() {
        for provider in Provider::ALL {
            assert_eq!(Provider::parse(provider.id()), Some(provider));
        }
        assert_eq!(Provider::parse("Claude"), None);
        assert_eq!(Provider::Opencode.name(), "OpenCode");
        assert_eq!(Provider::Codex.to_string(), "codex");
    }

    #[test]
    fn an_inferred_value_has_a_mark() {
        assert_eq!(Linked::recorded("x-1").label(), "x-1");
        assert_eq!(Linked::inferred("x-1").label(), "x-1?");
    }

    #[test]
    fn an_exchange_starts_at_a_prompt() {
        use Author::{Agent, Generated, Operator, Unverified};
        let authors = [
            Generated, Unverified, Agent, Agent, Operator, Generated, Agent, Operator,
        ];
        let entries: Vec<Entry> = authors
            .iter()
            .enumerate()
            .map(|(i, author)| entry(i + 1, *author))
            .collect();
        assert_eq!(exchanges(&entries), vec![0..1, 1..4, 4..7, 7..8]);
        assert_eq!(exchange_at(&entries, 0), 0..1);
        assert_eq!(exchange_at(&entries, 3), 1..4);
        assert_eq!(exchange_at(&entries, 4), 4..7);
        assert_eq!(exchange_at(&entries, 6), 4..7);
        assert_eq!(exchange_at(&entries, 99), 7..8);
        assert!(exchanges(&[]).is_empty());
        assert_eq!(exchange_at(&[], 0), 0..0);
    }
}
