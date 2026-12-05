//! The events journal of `bd` (ARCHITECTURE 7.3).
//!
//! `bd` 1.3.4 writes one journal record for each change of a bead, in the
//! same transaction as the change, when the setting `events-journal` is on.
//! The record names the changed bead, so `bdm` can load that bead again
//! instead of all beads. The journal holds only the changes of this clone: a
//! Dolt pull gives no record.
//!
//! [`follow_bd`] runs `bd events tail --follow --since <seq> --json`. `bd` has
//! no command that gives the newest sequence number. Thus the caller gives
//! the last record of the previous follow, and the follow starts after it.
//! Without that record, the first run starts at 0 and gives all records that
//! `bd` keeps.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::cli::{BdCliConfig, bd_command, run_with_retry, spawn_error};
use crate::model::{Bead, BeadId};

/// The waits before a new `bd events tail` after a failed one.
const RESTART_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
];
/// A run of this length counts as a good run, also without a record.
const GOOD_RUN: Duration = Duration::from_secs(60);
/// The stderr lines that a stop report keeps.
const STDERR_LINES: usize = 5;

/// One record of the events journal. `bd` gives more fields, for example the
/// full bead after the change, but not its dependencies.
///
/// All fields together identify a record. Each clone has its own sequence
/// numbers, so the same `seq` in two clones is two different records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRecord {
    /// The sequence number. It increases by 1 for each record.
    pub seq: u64,
    /// The UTC time of the change, in seconds. Two records can have the same
    /// time.
    #[serde(default)]
    pub ts: String,
    /// The change: `create`, `update`, `close`, `delete`, `dep_add`,
    /// `dep_remove` or `comment`.
    pub op: String,
    /// The changed bead.
    pub issue_id: BeadId,
}

/// A message of a [`Journal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEvent {
    /// A journal record: the bead can have changed.
    Record(JournalRecord),
    /// The follow lost records, for example because `bd` removed old
    /// records. Load all beads again.
    Gap,
    /// The follow stopped. No message comes after this one.
    Stopped(JournalStop),
}

/// The reason why a [`Journal`] stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JournalStop {
    /// The backend has no events journal, for example `bd` 1.0.5.
    #[error("this version of bd has no events journal")]
    Unsupported,
    /// The setting `events-journal` of the workspace is off.
    #[error("the events journal of the workspace is off (bd config set events-journal true)")]
    Disabled,
    /// The follow failed too many times.
    #[error("cannot follow the events journal: {0}")]
    Failed(String),
}

/// The messages of a journal follow. A drop stops the follow.
#[derive(Debug)]
pub struct Journal {
    events: mpsc::UnboundedReceiver<JournalEvent>,
    task: Option<JoinHandle<()>>,
}

impl Journal {
    /// A journal that gives the messages of `events`, for a client that
    /// sends the messages itself, for example a fake client in tests.
    pub fn from_channel(events: mpsc::UnboundedReceiver<JournalEvent>) -> Self {
        Self { events, task: None }
    }

    /// A journal that gives [`JournalEvent::Stopped`] with `reason` at once.
    pub fn stopped(reason: JournalStop) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(JournalEvent::Stopped(reason));
        Self::from_channel(rx)
    }

    /// Runs `follow` in a background task. `follow` sends the messages.
    pub(crate) fn spawn<F, Fut>(follow: F) -> Self
    where
        F: FnOnce(mpsc::UnboundedSender<JournalEvent>) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(follow(tx));
        Self {
            events: rx,
            task: Some(task),
        }
    }

    /// Waits for the next message. `None` after the last message.
    pub async fn recv(&mut self) -> Option<JournalEvent> {
        self.events.recv().await
    }

    /// Returns a message that waits, without a wait.
    pub fn try_recv(&mut self) -> Option<JournalEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// The new state of some beads, from [`crate::BeadsClient::list_some`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeadChanges {
    /// The ids that `bdm` loaded again.
    pub ids: Vec<BeadId>,
    /// The beads that the backend returned. An id of `ids` without a bead
    /// here is deleted.
    pub beads: Vec<Bead>,
}

impl BeadChanges {
    /// Applies the changes to a snapshot: removes the beads of `ids`, then
    /// adds `beads`.
    pub fn apply(self, mut snapshot: Vec<Bead>) -> Vec<Bead> {
        snapshot.retain(|b| !self.ids.contains(&b.id) && !self.beads.iter().any(|n| n.id == b.id));
        snapshot.extend(self.beads);
        snapshot
    }
}

/// One stdout line of `bd events tail --json`.
#[derive(Debug, Deserialize)]
struct Line {
    #[serde(default)]
    seq: Option<u64>,
    #[serde(default)]
    ts: Option<String>,
    #[serde(default)]
    op: Option<String>,
    #[serde(default)]
    issue_id: Option<BeadId>,
}

/// The JSON error of `bd events tail` when `--since` is below the oldest
/// record that `bd` keeps. `bd` prints it on more than one line.
#[derive(Debug, Deserialize)]
struct Truncated {
    code: String,
    head: u64,
}

/// How one run of `bd events tail --follow` ended.
#[derive(Debug, PartialEq, Eq)]
enum TailEnd {
    /// The receiver is gone.
    Closed,
    /// Stop the follow.
    Stop(JournalStop),
    /// Start a new run. `good` tells if the run gave a record or ran for
    /// [`GOOD_RUN`].
    Restart { good: bool, message: String },
}

/// Follows the journal with `bd events tail --follow`. The first run starts
/// after `after` when [`start_seq`] finds that record, else at 0. A run that
/// ends starts again from the last sequence number. After
/// [`RESTART_DELAYS`]`.len()` failed runs in a row, the follow stops.
pub(crate) fn follow_bd(config: Arc<BdCliConfig>, after: Option<JournalRecord>) -> Journal {
    Journal::spawn(move |tx| async move {
        let mut since = match &after {
            Some(after) => start_seq(&config, after).await,
            None => 0,
        };
        let mut failures: usize = 0;
        loop {
            let message = match tail(&config, &mut since, &tx).await {
                TailEnd::Closed => return,
                TailEnd::Stop(reason) => {
                    tracing::info!(%reason, "the events journal follow stopped");
                    let _ = tx.send(JournalEvent::Stopped(reason));
                    return;
                }
                TailEnd::Restart { good, message } => {
                    failures = if good { 0 } else { failures + 1 };
                    message
                }
            };
            let Some(delay) = failures
                .checked_sub(1)
                .and_then(|i| RESTART_DELAYS.get(i))
                .copied()
            else {
                if failures == 0 {
                    continue;
                }
                let _ = tx.send(JournalEvent::Stopped(JournalStop::Failed(message)));
                return;
            };
            tracing::warn!(%message, ?delay, "bd events tail ended, a new run follows");
            tokio::time::sleep(delay).await;
        }
    })
}

/// Returns the sequence number where the follow starts: the `seq` of `after`
/// when the journal still has that record, else 0.
///
/// A `--since` at or above the newest `seq` gives no record, and the follow
/// then waits. Thus a record of another clone could hide new records. The
/// check reads the record at `seq` and compares it with `after`.
async fn start_seq(config: &BdCliConfig, after: &JournalRecord) -> u64 {
    let Some(before) = after.seq.checked_sub(1) else {
        return 0;
    };
    let args: Vec<String> = ["events", "tail", "--since"]
        .into_iter()
        .map(str::to_owned)
        .chain([before.to_string()])
        .chain(["--limit", "1", "--json"].into_iter().map(str::to_owned))
        .collect();
    let found = match run_with_retry(config, &args).await {
        Ok(stdout) => String::from_utf8_lossy(&stdout)
            .lines()
            .find_map(parse_line),
        Err(error) => {
            tracing::info!(%error, "cannot read the last journal record of the previous follow");
            None
        }
    };
    if found.as_ref() == Some(after) {
        tracing::info!(
            seq = after.seq,
            "the journal follow starts after the last record of the previous follow"
        );
        after.seq
    } else {
        tracing::info!(
            seq = after.seq,
            ?found,
            "the journal does not contain the last record of the previous follow: the follow starts at 0"
        );
        0
    }
}

/// Runs `bd events tail --follow` once. Sends each record, and keeps the
/// last sequence number in `since`.
async fn tail(
    config: &BdCliConfig,
    since: &mut u64,
    tx: &mpsc::UnboundedSender<JournalEvent>,
) -> TailEnd {
    let args: Vec<String> = ["events", "tail", "--follow", "--since"]
        .into_iter()
        .map(str::to_owned)
        .chain([since.to_string(), "--json".to_owned()])
        .collect();
    let command = args.join(" ");
    let mut child = match bd_command(config, &args).spawn() {
        Ok(child) => child,
        Err(e) => {
            let error = spawn_error(config, &command, &e);
            return TailEnd::Stop(JournalStop::Failed(error.to_string()));
        }
    };
    tracing::info!(%command, "bd events tail started");
    let started = std::time::Instant::now();
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return TailEnd::Stop(JournalStop::Failed("no pipe to bd".to_owned()));
    };
    let mut out = BufReader::new(stdout).lines();
    let mut err = BufReader::new(stderr).lines();
    let mut err_open = true;
    let mut records = false;
    let mut other_stdout = String::new();
    let mut stderr_tail: Vec<String> = Vec::new();
    loop {
        tokio::select! {
            line = out.next_line() => {
                let Ok(Some(line)) = line else { break };
                match parse_line(&line) {
                    Some(record) => {
                        *since = record.seq;
                        records = true;
                        if tx.send(JournalEvent::Record(record)).is_err() {
                            return TailEnd::Closed;
                        }
                    }
                    None => {
                        other_stdout.push_str(&line);
                        other_stdout.push('\n');
                    }
                }
            }
            line = err.next_line(), if err_open => {
                let Ok(Some(line)) = line else {
                    err_open = false;
                    continue;
                };
                // `bd` 1.3.4 prints this note and then waits without an end.
                if line.contains("events journal is disabled") {
                    return TailEnd::Stop(JournalStop::Disabled);
                }
                keep_line(&mut stderr_tail, &line);
            }
        }
    }
    // stdout is closed, so the process ends. Read the rest of stderr.
    while err_open {
        match err.next_line().await {
            Ok(Some(line)) => keep_line(&mut stderr_tail, &line),
            _ => err_open = false,
        }
    }
    let status = child.wait().await;
    let stderr_text = stderr_tail.join(" ");
    if let Ok(cut) = serde_json::from_str::<Truncated>(&other_stdout)
        && cut.code == "events_journal_truncated"
    {
        tracing::warn!(
            since = *since,
            head = cut.head,
            "bd removed journal records"
        );
        *since = cut.head;
        if tx.send(JournalEvent::Gap).is_err() {
            return TailEnd::Closed;
        }
        return TailEnd::Restart {
            good: true,
            message: String::new(),
        };
    }
    let lower = stderr_text.to_lowercase();
    if lower.contains("unknown command") || lower.contains("unknown flag") {
        return TailEnd::Stop(JournalStop::Unsupported);
    }
    let code = match status {
        Ok(status) => status.to_string(),
        Err(e) => e.to_string(),
    };
    let detail = [stderr_text.as_str(), other_stdout.trim()]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or("no message");
    TailEnd::Restart {
        good: records || started.elapsed() >= GOOD_RUN,
        message: format!("`bd {command}` ended ({code}): {detail}"),
    }
}

/// Keeps the last [`STDERR_LINES`] lines that are not blank.
fn keep_line(lines: &mut Vec<String>, line: &str) {
    if line.trim().is_empty() {
        return;
    }
    if lines.len() == STDERR_LINES {
        lines.remove(0);
    }
    lines.push(line.trim().to_owned());
}

/// Returns the record of one stdout line, or `None` for another line.
fn parse_line(line: &str) -> Option<JournalRecord> {
    let line: Line = serde_json::from_str(line).ok()?;
    Some(JournalRecord {
        seq: line.seq?,
        ts: line.ts.unwrap_or_default(),
        op: line.op.unwrap_or_default(),
        issue_id: line.issue_id?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::bead;

    #[test]
    fn parses_records_and_skips_other_lines() {
        let line = include_str!("../tests/fixtures/events_tail_v1_3.jsonl")
            .lines()
            .next()
            .unwrap();
        let record = parse_line(line).unwrap();
        assert_eq!(record.seq, 1);
        assert_eq!(record.op, "create");
        assert_eq!(record.issue_id, BeadId::from("ev-sgs"));
        assert_eq!(parse_line("{"), None);
        assert_eq!(parse_line(r#"{"code": "x"}"#), None);
        assert_eq!(parse_line("note: text"), None);
    }

    #[test]
    fn the_truncated_error_gives_the_head() {
        let text = include_str!("../tests/fixtures/events_truncated_v1_3.json");
        let cut: Truncated = serde_json::from_str(text).unwrap();
        assert_eq!(cut.code, "events_journal_truncated");
        assert_eq!(cut.head, 22);
    }

    #[test]
    fn changes_replace_and_remove_beads() {
        let snapshot = vec![bead("x-1", "One"), bead("x-2", "Two"), bead("x-3", "Three")];
        let changes = BeadChanges {
            ids: vec![BeadId::from("x-2"), BeadId::from("x-3")],
            beads: vec![bead("x-2", "Two again"), bead("x-4", "Four")],
        };
        let beads = changes.apply(snapshot);
        let titles: Vec<(&str, &str)> = beads
            .iter()
            .map(|b| (b.id.as_str(), b.title.as_str()))
            .collect();
        assert_eq!(
            titles,
            vec![("x-1", "One"), ("x-2", "Two again"), ("x-4", "Four")]
        );
    }

    #[tokio::test]
    async fn a_stopped_journal_reports_the_reason_once() {
        let mut journal = Journal::stopped(JournalStop::Disabled);
        assert_eq!(
            journal.recv().await,
            Some(JournalEvent::Stopped(JournalStop::Disabled))
        );
        assert_eq!(journal.recv().await, None);
    }
}
