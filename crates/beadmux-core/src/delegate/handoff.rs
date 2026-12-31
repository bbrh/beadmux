//! The report of a delegated run for the operator: the run, each bead that
//! the run touched, and what the operator must do.
//!
//! The titles and the notes come from `bd` and from agents, so the report
//! shows them on one line, without control characters and with an escape for
//! each hidden character.

use std::fmt::Write as _;

use super::dispatch::{RunStatus, WorkerStatus};
use super::route::policy_lines;
use super::run::{AttemptKind, BeadState, RunAgent, RunMode, RunRecord, RunState};
use super::select::HoldReason;
use super::text::{counted, limits_text, printable};

/// The longest note that the report shows, in characters.
const NOTE_CHARS: usize = 300;
/// The most characters of a hold reason. It can name some branches.
const HELD_CHARS: usize = 900;

/// The report of the run of `status` as text.
pub fn report(status: &RunStatus) -> String {
    let run = &status.run;
    let mut text = String::new();
    let _ = writeln!(
        text,
        "Delegated run {} ({}): {}",
        run.id,
        run.mode.as_str(),
        state_text(run.state)
    );
    let _ = writeln!(text, "Goal: {}", one_line(&run.goal, NOTE_CHARS));
    let _ = writeln!(text, "Scope: {}", scope_text(run));
    if run.mode == RunMode::Implement {
        let _ = writeln!(text, "Limits: {}", limits_text(run.limits));
    }
    let session = match (&run.coordinator_session, status.coordinator) {
        (Some(session), Some(agent)) => format!("session {session} ({agent})"),
        (Some(session), None) => format!("session {session} (not found)"),
        (None, _) => "no session".to_owned(),
    };
    let _ = writeln!(
        text,
        "Coordinator: {}, {session}",
        agent_text(&run.coordinator)
    );
    if run.mode == RunMode::Deliver {
        let _ = writeln!(
            text,
            "Limit: {} for each bead",
            counted(run.limits.max_attempts, "fix", "fixes")
        );
        let _ = writeln!(text, "Reviews and checks: {}", agent_text(&run.worker));
    }
    if run.mode == RunMode::Implement {
        match &run.routing {
            None => {
                let _ = writeln!(text, "Workers: {}", agent_text(&run.worker));
            }
            Some(policy) => {
                text.push_str("Workers: an approved profile for each bead\n");
                for line in policy_lines(policy) {
                    let _ = writeln!(text, "  {}", one_line(&line, NOTE_CHARS));
                }
            }
        }
        let _ = writeln!(text, "Claimant: {}", one_line(&run.claimant, NOTE_CHARS));
    }
    if let Some(note) = &run.note {
        let _ = writeln!(text, "Note: {}", one_line(note, NOTE_CHARS));
    }
    match run.mode {
        RunMode::Plan => plan_part(&mut text, run),
        RunMode::Implement => implement_part(&mut text, status),
        RunMode::Deliver => deliver_part(&mut text, status),
    }
    if run.state == RunState::HandedOff {
        text.push('\n');
        text.push_str(match run.mode {
            RunMode::Plan | RunMode::Implement => HANDED_OFF,
            RunMode::Deliver => DELIVER_HANDED_OFF,
        });
    }
    text
}

/// The text for the operator after a handoff.
const HANDED_OFF: &str = "\
The run is ended. bdm made no push, no pull request and no merge.
The sessions, the worktrees, the branches and the claims of the beads stay.
The manual workflow continues: examine each branch, then merge it or open a
pull request, and stop each session that you do not need.
";

/// The text for the operator after the handoff of a deliver run.
const DELIVER_HANDED_OFF: &str = "\
The run is ended. bdm made no merge.
The sessions, the worktrees, the branches and the records of the run stay.
A pull request of the proposal stays as it is. The operator merges it or closes it.
";

fn state_text(state: RunState) -> &'static str {
    match state {
        RunState::Active => "active",
        RunState::Paused => "paused",
        RunState::HandedOff => "ended with a handoff",
    }
}

fn scope_text(run: &RunRecord) -> String {
    let mut parts = Vec::new();
    if let Some(epic) = &run.scope.epic {
        parts.push(format!("the epic {epic}"));
    }
    if !run.scope.beads.is_empty() {
        parts.push(format!("the beads {}", run.scope.beads.join(", ")));
    }
    if parts.is_empty() {
        "no bead".to_owned()
    } else {
        parts.join(" and ")
    }
}

fn agent_text(agent: &RunAgent) -> String {
    let mut text = match &agent.agent {
        Some(id) => format!("the agent {id}"),
        None => "the default agent".to_owned(),
    };
    if let Some(model) = &agent.model {
        let _ = write!(text, ", model {model}");
    }
    if let Some(effort) = &agent.effort {
        let _ = write!(text, ", effort {effort}");
    }
    text
}

fn plan_part(text: &mut String, run: &RunRecord) {
    let _ = writeln!(
        text,
        "\nBeads from accepted proposals: {}",
        run.applied.len()
    );
    for (key, id) in &run.applied {
        let _ = writeln!(text, "  {id} (key {key})");
    }
}

fn deliver_part(text: &mut String, status: &RunStatus) {
    let source = status.run.source_run.as_deref().unwrap_or("not known");
    let _ = writeln!(text, "\nSource run: {source}");
    let _ = writeln!(text, "Beads of the run: {}", status.workers.len());
    for worker in &status.workers {
        worker_part(text, worker);
    }
    match &status.deliver {
        Some(Ok(deliver)) => deliver.write(text),
        Some(Err(error)) => {
            let error = one_line(error, NOTE_CHARS);
            let _ = writeln!(text, "\nbdm cannot read the proposal: {error}");
        }
        None => {}
    }
}

fn implement_part(text: &mut String, status: &RunStatus) {
    let run = &status.run;
    let _ = writeln!(text, "\nBeads of the run: {}", status.workers.len());
    for worker in &status.workers {
        worker_part(text, worker);
    }
    if run.state == RunState::HandedOff {
        return;
    }
    let selection = &status.selection;
    if !selection.starts.is_empty() {
        let ids: Vec<&str> = selection.starts.iter().map(|s| s.bead.as_str()).collect();
        let can_start = match run.routing {
            None => "A dispatch can start now",
            Some(_) => {
                "A dispatch can start now, with a classification and a profile that qualifies"
            }
        };
        let _ = writeln!(text, "\n{can_start}: {}", ids.join(", "));
    }
    // The beads with an entry are in the list above. But their entry does not
    // show the hold of a blocker or of an old branch, for example after a launch that failed.
    let waiting: Vec<_> = selection
        .held
        .iter()
        .filter(|held| {
            !run.beads.contains_key(&held.bead)
                || matches!(
                    held.reason,
                    HoldReason::Unmerged { .. }
                        | HoldReason::Separate(_)
                        | HoldReason::OldBranch(_)
                )
        })
        .collect();
    if !waiting.is_empty() {
        let _ = writeln!(text, "\nBeads that do not start now: {}", waiting.len());
        // An assignee and an area come from `bd`.
        for held in waiting {
            let reason = one_line(&held.reason.to_string(), HELD_CHARS);
            let _ = writeln!(text, "  {}: {reason}", held.bead);
        }
    }
    let operator: Vec<&str> = status
        .workers
        .iter()
        .filter(|worker| needs_operator(worker))
        .map(|worker| worker.bead.as_str())
        .collect();
    if !operator.is_empty() {
        let _ = writeln!(
            text,
            "\nBeads that need the operator: {}",
            operator.join(", ")
        );
    }
}

/// True for a bead that only the operator can move on: an escalated bead,
/// and a worker that shows a dialog.
fn needs_operator(worker: &WorkerStatus) -> bool {
    let dialog = worker.status == Some(crate::session::model::AgentStatus::Waiting);
    match worker.entry.state {
        BeadState::Escalated => true,
        BeadState::Running | BeadState::Failed => dialog,
        BeadState::Verified | BeadState::Manual => false,
    }
}

fn worker_part(text: &mut String, worker: &WorkerStatus) {
    let entry = &worker.entry;
    let _ = writeln!(
        text,
        "  {}  {}  attempts {}  {}",
        worker.bead,
        entry.state.as_str(),
        entry.attempts,
        one_line(&worker.title, NOTE_CHARS)
    );
    match (&entry.session, worker.status) {
        (Some(session), Some(status)) => {
            let _ = writeln!(text, "      session: {session} ({status})");
        }
        (Some(session), None) => {
            let _ = writeln!(text, "      session: {session} (not found)");
        }
        (None, _) => {}
    }
    if let Some(worktree) = &entry.worktree {
        let _ = writeln!(text, "      worktree: {}", worktree.display());
    }
    match (&entry.branch, &entry.commit) {
        (Some(branch), Some(commit)) => {
            let _ = writeln!(text, "      branch: {branch}, verified commit {commit}");
        }
        (Some(branch), None) => {
            let _ = writeln!(text, "      branch: {branch}");
        }
        (None, _) => {}
    }
    for attempt in &entry.history {
        // A retry goes to the session of the attempt before it.
        if let Some(route) = &attempt.route
            && attempt.kind != AttemptKind::Retry
        {
            let route = one_line(&route.to_string(), HELD_CHARS);
            let _ = writeln!(text, "      attempt {}: {route}", attempt.number);
        }
    }
    // The outcome of a verified bead and of a bead of the operator says
    // nothing new.
    if matches!(entry.state, BeadState::Running | BeadState::Failed)
        && let Some(outcome) = &worker.outcome
    {
        let _ = writeln!(text, "      facts: {outcome}");
    }
    if let Some(note) = &entry.note {
        let _ = writeln!(text, "      note: {}", one_line(note, NOTE_CHARS));
    }
}

/// `text` on one line: each control character becomes a space, and an escape
/// such as `\u{202e}` replaces each hidden character. A text with more than `limit` characters ends with `...`.
pub fn one_line(text: &str, limit: usize) -> String {
    let clean = printable(text.trim());
    if clean.chars().count() <= limit {
        return clean;
    }
    let mut short: String = clean.chars().take(limit).collect();
    short.push_str("...");
    short
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use chrono::{DateTime, TimeZone, Utc};

    use super::*;
    use crate::delegate::outcome::WorkerOutcome;
    use crate::delegate::run::{BeadEntry, RUN_VERSION, RunLimits, RunScope};
    use crate::delegate::select::{Held, HoldReason, Selection, Start};
    use crate::hidden::NORMAL;
    use crate::session::model::AgentStatus;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap()
    }

    fn run(mode: RunMode) -> RunRecord {
        RunRecord {
            version: RUN_VERSION,
            id: "run-0123abcd".to_owned(),
            mode,
            source_run: None,
            state: RunState::Active,
            goal: "Do the epic.".to_owned(),
            scope: RunScope {
                epic: Some("x".to_owned()),
                beads: vec!["y.1".to_owned()],
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 3,
            },
            coordinator: RunAgent {
                agent: Some("claude".to_owned()),
                model: Some("opus".to_owned()),
                effort: Some("high".to_owned()),
            },
            coordinator_session: Some("bdm-root-repo".to_owned()),
            coordinator_start: None,
            coordinator_intent: None,
            replaced: Vec::new(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
            created_at: now(),
            updated_at: now(),
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
            decisions: Vec::new(),
            last_visit: None,
            routing: None,
        }
    }

    #[test]
    fn a_deliver_run_shows_its_source_and_does_not_deny_a_push() {
        let mut run = run(RunMode::Deliver);
        run.source_run = Some("run-0000000a".to_owned());
        run.state = RunState::HandedOff;
        let text = report(&RunStatus {
            run,
            coordinator: None,
            workers: vec![worker("x.1", BeadState::Escalated, None)],
            selection: Selection::default(),
            deliver: None,
        });
        assert!(text.contains("Source run: run-0000000a\n"), "{text}");
        assert!(text.contains("  x.1  escalated  attempts 1"), "{text}");
        assert!(text.contains("bdm made no merge."), "{text}");
        assert!(!text.contains("no push"), "{text}");
    }

    fn worker(bead: &str, state: BeadState, status: Option<AgentStatus>) -> WorkerStatus {
        let mut entry = BeadEntry::new(state, now());
        entry.attempts = 1;
        if status.is_some() {
            entry.session = Some(format!("bdm-{bead}"));
            entry.worktree = Some(PathBuf::from(format!("/repo/.bdm/worktrees/bdm-{bead}")));
            entry.branch = Some(format!("bead/{bead}"));
        }
        WorkerStatus {
            bead: bead.to_owned(),
            title: format!("Title {bead}"),
            entry,
            status,
            outcome: None,
        }
    }

    fn implement_status() -> RunStatus {
        let mut verified = worker("x.1", BeadState::Verified, Some(AgentStatus::Idle));
        verified.entry.commit = Some("0123abc".to_owned());
        let mut running = worker("x.2", BeadState::Running, Some(AgentStatus::Waiting));
        running.outcome = Some(WorkerOutcome::NeedsOperator);
        let mut failed = worker("x.3", BeadState::Failed, None);
        failed.entry.note = Some("the worker did not start:\n\u{1b}[31mno agent".to_owned());
        let mut escalated = worker("x.4", BeadState::Escalated, Some(AgentStatus::Idle));
        escalated.entry.note = Some("n".repeat(NOTE_CHARS + 5));
        let manual = worker("x.5", BeadState::Manual, None);
        let mut run = run(RunMode::Implement);
        let workers = vec![verified, running, failed, escalated, manual];
        for worker in &workers {
            run.beads.insert(worker.bead.clone(), worker.entry.clone());
        }
        let held = |bead: &str, reason: HoldReason| Held {
            bead: bead.to_owned(),
            title: String::new(),
            reason,
        };
        RunStatus {
            run,
            coordinator: Some(AgentStatus::Idle),
            workers,
            selection: Selection {
                starts: vec![Start {
                    bead: "x.6".to_owned(),
                    title: "Title x.6".to_owned(),
                    attempt: 1,
                    after: Vec::new(),
                    warning: None,
                }],
                held: vec![
                    held("x.1", HoldReason::Verified),
                    held("x.7", HoldReason::NoSlot { max_workers: 2 }),
                    held(
                        "x.8",
                        HoldReason::Owned {
                            assignee: "alice\n  x.9: free".to_owned(),
                        },
                    ),
                ],
            },
            deliver: None,
        }
    }

    #[test]
    fn the_report_of_an_implement_run_lists_each_bead_and_the_blockers() {
        let text = report(&implement_status());
        let expected = "\
Delegated run run-0123abcd (implement): active
Goal: Do the epic.
Scope: the epic x and the beads y.1
Limits: 2 workers at the same time, 3 attempts for each bead
Coordinator: the agent claude, model opus, effort high, session bdm-root-repo (Idle)
Workers: the default agent
Claimant: Operator

Beads of the run: 5
  x.1  verified  attempts 1  Title x.1
      session: bdm-x.1 (Idle)
      worktree: /repo/.bdm/worktrees/bdm-x.1
      branch: bead/x.1, verified commit 0123abc
  x.2  running  attempts 1  Title x.2
      session: bdm-x.2 (Waiting)
      worktree: /repo/.bdm/worktrees/bdm-x.2
      branch: bead/x.2
      facts: the worker shows a dialog, and only the operator answers it
  x.3  failed  attempts 1  Title x.3
      note: the worker did not start:  [31mno agent
";
        assert!(text.starts_with(expected), "{text}");
        // A long note is cut, and no control character stays.
        let cut = format!("      note: {}...\n", "n".repeat(NOTE_CHARS));
        assert!(text.contains(&cut), "{text}");
        assert!(!text.contains('\u{1b}'));
        let end = "\
  x.5  manual  attempts 1  Title x.5

A dispatch can start now: x.6

Beads that do not start now: 2
  x.7: all 2 worker slots are in use
  x.8: the bead has the assignee alice   x.9: free

Beads that need the operator: x.2, x.4
";
        assert!(text.ends_with(end), "{text}");
    }

    #[test]
    fn one_line_shows_a_hidden_character_as_an_escape() {
        assert_eq!(
            one_line(" a\u{202e}b\u{200b}c\u{e0041}\u{2028}d\ne ", 100),
            "a\\u{202e}b\\u{200b}c\\u{e0041} d e"
        );
        assert_eq!(one_line(NORMAL, 100), NORMAL);
        let mut status = implement_status();
        status.run.goal = "Do\u{202e} it.".to_owned();
        let text = report(&status);
        assert!(text.contains("Goal: Do\\u{202e} it.\n"), "{text}");
    }

    #[test]
    fn the_report_of_an_ended_run_says_what_bdm_did_not_do() {
        let mut status = implement_status();
        status.run.state = RunState::HandedOff;
        status.run.note = Some("The coordinator did not start.".to_owned());
        status.coordinator = None;
        let text = report(&status);
        assert!(text.starts_with("Delegated run run-0123abcd (implement): ended with a handoff\n"));
        assert!(
            text.contains("session bdm-root-repo (not found)\n"),
            "{text}"
        );
        assert!(
            text.contains("Note: The coordinator did not start.\n"),
            "{text}"
        );
        // Each bead stays in the report with its session and its branch.
        assert!(text.contains("      branch: bead/x.2\n"), "{text}");
        assert!(text.contains("  x.5  manual"), "{text}");
        assert!(!text.contains("A dispatch can start now"), "{text}");
        assert!(!text.contains("need the operator"), "{text}");
        assert!(text.ends_with(HANDED_OFF), "{text}");
        assert!(text.contains("no push, no pull request and no merge"));
    }

    #[test]
    fn the_report_of_a_plan_run_lists_the_beads_of_the_accepted_proposals() {
        let mut run = run(RunMode::Plan);
        run.scope.beads.clear();
        run.coordinator_session = None;
        run.state = RunState::Paused;
        run.applied.insert("parser".to_owned(), "x.8".to_owned());
        let status = RunStatus {
            run,
            coordinator: None,
            workers: Vec::new(),
            selection: Selection::default(),
            deliver: None,
        };
        let expected = "\
Delegated run run-0123abcd (plan): paused
Goal: Do the epic.
Scope: the epic x
Coordinator: the agent claude, model opus, effort high, no session

Beads from accepted proposals: 1
  x.8 (key parser)
";
        assert_eq!(report(&status), expected);
    }
}
