//! Reconciliation of the session store with the tmux sessions (ARCHITECTURE
//! 10.2, step 6).
//!
//! | Record | tmux session | Result |
//! | --- | --- | --- |
//! | Yes | Yes | [`ReconcileKind::Live`] |
//! | Yes | No | [`ReconcileKind::Exited`] |
//! | No | Yes | [`ReconcileKind::Adopted`]: a new record from the tmux row |

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use crate::session::model::{AgentSession, TmuxState, Worktree};

/// One row of the tmux pane list of the `bdm` socket, with the user options
/// that `bdm` sets on each session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRow {
    /// `#{session_name}`.
    pub name: String,
    /// `@bdm_bead`.
    pub bead_id: String,
    /// `@bdm_project`: the canonical workspace path.
    pub project: PathBuf,
    /// `@bdm_agent`.
    pub agent: String,
    /// `#{pane_dead}` is 1.
    pub pane_dead: bool,
    /// `#{pane_dead_status}`, when the pane is dead.
    pub dead_status: Option<i32>,
    /// `@bdm_agent_session`, when the session has this option.
    pub agent_session_id: Option<String>,
    /// `#{session_created}`, when known.
    pub created: Option<DateTime<Utc>>,
    /// `@bdm_workdir`: the directory where the agent runs, when known.
    pub workdir: Option<PathBuf>,
    /// `@bdm_worktree` and `@bdm_branch`, when the session has a worktree.
    pub worktree: Option<Worktree>,
}

impl LiveRow {
    /// The tmux state that this row shows.
    pub fn tmux_state(&self) -> TmuxState {
        if self.pane_dead {
            TmuxState::Dead {
                code: self.dead_status,
            }
        } else {
            TmuxState::Alive
        }
    }
}

/// How a session came out of the reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReconcileKind {
    /// A record and a tmux session exist.
    Live,
    /// A record exists, but no tmux session. The user can resume or remove it.
    Exited,
    /// A tmux session exists, but no record. The record is new.
    Adopted,
}

/// One session after the reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciledSession {
    /// The record, updated with what tmux shows.
    pub session: AgentSession,
    /// How the session came out of the reconciliation.
    pub kind: ReconcileKind,
    /// The tmux state of the session.
    pub tmux: TmuxState,
}

/// The result of [`reconcile`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reconciled {
    /// The records first, in their order, then the adopted sessions.
    pub sessions: Vec<ReconciledSession>,
    /// True when the records differ from the input records.
    pub changed: bool,
}

impl Reconciled {
    /// The records to write back to the session store.
    pub fn records(&self) -> Vec<AgentSession> {
        self.sessions.iter().map(|s| s.session.clone()).collect()
    }
}

/// Reconciles the store records of one workspace with the tmux rows.
///
/// Rows of other workspaces are ignored. `workspace` and the `project` of each
/// row must both be canonical paths. An adopted session gets the `workdir` of
/// its row, else `project_root`, as its working directory. `now` is the time for `ended_at` and for an unknown
/// start time. An adopted session has no owner, because tmux does not keep
/// the owner (ARCHITECTURE 8.20).
pub fn reconcile(
    records: &[AgentSession],
    rows: &[LiveRow],
    workspace: &Path,
    project_root: &Path,
    now: DateTime<Utc>,
) -> Reconciled {
    let mut seen = HashSet::new();
    let rows: Vec<&LiveRow> = rows
        .iter()
        .filter(|row| !row.name.is_empty() && row.project == workspace)
        .filter(|row| seen.insert(row.name.as_str()))
        .collect();

    let mut sessions = Vec::with_capacity(records.len() + rows.len());
    for record in records {
        let row = rows.iter().find(|row| row.name == record.name);
        let mut session = record.clone();
        let (kind, tmux) = match row {
            Some(row) => {
                let tmux = row.tmux_state();
                match tmux {
                    TmuxState::Dead { code } => mark_ended(&mut session, code, now),
                    TmuxState::Alive | TmuxState::Missing => {
                        session.ended_at = None;
                        session.exit_code = None;
                    }
                }
                (ReconcileKind::Live, tmux)
            }
            None => {
                session.ended_at = session.ended_at.or(Some(now));
                (ReconcileKind::Exited, TmuxState::Missing)
            }
        };
        sessions.push(ReconciledSession {
            session,
            kind,
            tmux,
        });
    }

    for row in rows {
        if records.iter().any(|r| r.name == row.name) {
            continue;
        }
        let tmux = row.tmux_state();
        let mut session = AgentSession {
            name: row.name.clone(),
            bead_id: row.bead_id.clone(),
            agent: row.agent.clone(),
            workdir: row
                .workdir
                .clone()
                .unwrap_or_else(|| project_root.to_path_buf()),
            agent_session_id: row.agent_session_id.clone(),
            created_at: row.created.unwrap_or(now),
            resumed_at: None,
            start_prompt: false,
            ended_at: None,
            exit_code: None,
            review: None,
            branch_review: None,
            validation: None,
            reading: None,
            worktree: row.worktree.clone(),
            wrapper: None,
            sandbox: None,
            model: None,
            effort: None,
            custom_name: None,
            owner: None,
            promotion: None,
            paths: None,
            start_commit: None,
            root_start: None,
            root_lock: None,
            run: None,
        };
        if let TmuxState::Dead { code } = tmux {
            mark_ended(&mut session, code, now);
        }
        sessions.push(ReconciledSession {
            session,
            kind: ReconcileKind::Adopted,
            tmux,
        });
    }

    let changed = sessions.len() != records.len()
        || sessions
            .iter()
            .zip(records)
            .any(|(new, old)| new.session != *old);
    Reconciled { sessions, changed }
}

fn mark_ended(session: &mut AgentSession, code: Option<i32>, now: DateTime<Utc>) {
    session.ended_at = session.ended_at.or(Some(now));
    session.exit_code = code.or(session.exit_code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const WS: &str = "/repo/.beads";

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap()
    }

    fn record(name: &str) -> AgentSession {
        AgentSession {
            name: name.to_string(),
            bead_id: "x.1".to_string(),
            agent: "claude".to_string(),
            workdir: PathBuf::from("/repo"),
            agent_session_id: Some("00000000-0000-0000-0000-000000000000".to_owned()),
            created_at: Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap(),
            resumed_at: None,
            start_prompt: false,
            ended_at: None,
            exit_code: None,
            review: None,
            branch_review: None,
            validation: None,
            reading: None,
            worktree: None,
            wrapper: Some(Vec::new()),
            sandbox: None,
            model: None,
            effort: None,
            custom_name: None,
            owner: None,
            promotion: None,
            paths: None,
            start_commit: None,
            root_start: None,
            root_lock: None,
            run: None,
        }
    }

    fn row(name: &str, project: &str) -> LiveRow {
        LiveRow {
            name: name.to_string(),
            bead_id: "y.2".to_string(),
            project: PathBuf::from(project),
            agent: "claude".to_string(),
            pane_dead: false,
            dead_status: None,
            agent_session_id: None,
            created: None,
            workdir: None,
            worktree: None,
        }
    }

    fn run(records: &[AgentSession], rows: &[LiveRow]) -> Reconciled {
        reconcile(records, rows, Path::new(WS), Path::new("/repo"), now())
    }

    #[test]
    fn record_with_live_row_is_live_and_unchanged() {
        let out = run(&[record("bdm-a")], &[row("bdm-a", WS)]);
        assert_eq!(out.sessions.len(), 1);
        assert_eq!(out.sessions[0].kind, ReconcileKind::Live);
        assert_eq!(out.sessions[0].tmux, TmuxState::Alive);
        assert!(!out.changed);
    }

    #[test]
    fn a_record_keeps_its_owner_live_and_exited() {
        let mut helper = record("bdm-a");
        helper.owner = Some("bdm-root-repo".to_owned());
        for rows in [vec![row("bdm-a", WS)], Vec::new()] {
            let out = run(std::slice::from_ref(&helper), &rows);
            let owner = out.sessions[0].session.owner.as_deref();
            assert_eq!(owner, Some("bdm-root-repo"));
        }
    }

    #[test]
    fn record_without_row_is_exited_with_end_time() {
        let out = run(&[record("bdm-a")], &[]);
        assert_eq!(out.sessions[0].kind, ReconcileKind::Exited);
        assert_eq!(out.sessions[0].tmux, TmuxState::Missing);
        assert_eq!(out.sessions[0].session.ended_at, Some(now()));
        assert!(out.changed);
        // A second run keeps the first end time and changes nothing.
        let again = run(&out.records(), &[]);
        assert!(!again.changed);
    }

    #[test]
    fn dead_pane_keeps_the_exit_code() {
        let mut dead = row("bdm-a", WS);
        dead.pane_dead = true;
        dead.dead_status = Some(3);
        let out = run(&[record("bdm-a")], &[dead]);
        assert_eq!(out.sessions[0].kind, ReconcileKind::Live);
        assert_eq!(out.sessions[0].tmux, TmuxState::Dead { code: Some(3) });
        assert_eq!(out.sessions[0].session.exit_code, Some(3));
        assert_eq!(out.sessions[0].session.ended_at, Some(now()));
    }

    #[test]
    fn ended_record_with_live_row_runs_again() {
        let mut ended = record("bdm-a");
        ended.ended_at = Some(now());
        ended.exit_code = Some(1);
        let out = run(&[ended], &[row("bdm-a", WS)]);
        assert_eq!(out.sessions[0].session.ended_at, None);
        assert_eq!(out.sessions[0].session.exit_code, None);
        assert!(out.changed);
    }

    #[test]
    fn row_without_record_is_adopted() {
        let mut live = row("bdm-y_2", WS);
        let id = "ses_dbcbbc96cffe909Gt17990mrAk".to_owned();
        live.agent_session_id = Some(id.clone());
        live.created = Some(Utc.with_ymd_and_hms(2026, 12, 4, 9, 0, 0).unwrap());
        let out = run(&[], &[live]);
        assert_eq!(out.sessions.len(), 1);
        let adopted = &out.sessions[0];
        assert_eq!(adopted.kind, ReconcileKind::Adopted);
        assert_eq!(adopted.session.name, "bdm-y_2");
        assert_eq!(adopted.session.bead_id, "y.2");
        assert_eq!(adopted.session.workdir, PathBuf::from("/repo"));
        assert_eq!(adopted.session.agent_session_id, Some(id));
        // bdm does not know the wrapper and the owner of an adopted session.
        assert_eq!(adopted.session.wrapper, None);
        assert_eq!(adopted.session.owner, None);
        assert_eq!(adopted.session.created_at, live_created());
        assert!(out.changed);
    }

    fn live_created() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 9, 0, 0).unwrap()
    }

    #[test]
    fn adopted_row_keeps_its_workdir_and_worktree() {
        let mut live = row("bdm-y_2-2", WS);
        let tree = PathBuf::from("/repo/.bdm/worktrees/bdm-y_2-2");
        live.workdir = Some(tree.clone());
        live.worktree = Some(Worktree {
            path: tree.clone(),
            branch: "bead/y.2-2".to_string(),
            chosen: false,
        });
        let out = run(&[], &[live.clone()]);
        let adopted = &out.sessions[0].session;
        assert_eq!(adopted.workdir, tree);
        assert_eq!(adopted.worktree, live.worktree);
    }

    #[test]
    fn adopted_row_without_start_time_uses_now() {
        let out = run(&[], &[row("bdm-y_2", WS)]);
        assert_eq!(out.sessions[0].session.created_at, now());
        assert_eq!(out.sessions[0].session.agent_session_id, None);
    }

    #[test]
    fn rows_of_other_projects_are_ignored() {
        let out = run(
            &[record("bdm-a")],
            &[row("bdm-a", "/other/.beads"), row("bdm-b", "/other/.beads")],
        );
        assert_eq!(out.sessions.len(), 1);
        assert_eq!(out.sessions[0].kind, ReconcileKind::Exited);
    }

    #[test]
    fn duplicate_rows_count_once_and_order_is_records_then_adopted() {
        let out = run(
            &[record("bdm-b"), record("bdm-a")],
            &[
                row("bdm-c", WS),
                row("bdm-a", WS),
                row("bdm-c", WS),
                row("bdm-d", WS),
            ],
        );
        let names: Vec<_> = out
            .sessions
            .iter()
            .map(|s| (s.session.name.as_str(), s.kind))
            .collect();
        assert_eq!(
            names,
            vec![
                ("bdm-b", ReconcileKind::Exited),
                ("bdm-a", ReconcileKind::Live),
                ("bdm-c", ReconcileKind::Adopted),
                ("bdm-d", ReconcileKind::Adopted),
            ]
        );
    }
}
