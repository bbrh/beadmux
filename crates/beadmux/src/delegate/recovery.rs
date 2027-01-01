//! The recovery of a delegated run for the CLI and the TUI (ARCHITECTURE
//! 8.21): the recovery summary as text and as JSON, the commands that are
//! possible for each finding, and the recovery actions of the operator.
//!
//! An action has two steps. [`Delegation::plan_recovery`] reads the state,
//! checks the action and gives the text before the question.
//! [`Delegation::recover`] does the action with the finding of the plan. A
//! state that changed between the two gives an error, and nothing changes.
//!
//! The summary has text from `bd` and from agents. [`shown`] cleans each
//! such value.

use std::fmt::Write as _;

use anyhow::Context as _;
use beadmux_core::decisions::printable;
use beadmux_core::delegate::{
    Action, AttemptPhase, BeadReport, BeadState, BranchChange, BranchFact, Change, ChangeKind,
    CheckOutcome, CoordinatorFinding, DelegateError, Finding, HoldReason, InterruptedWorker,
    PendingQuestion, QuestionState, Reconciliation, Relation, RunMode, RunRecord, RunState,
    SeenSession, StepCaller, TreeFact, VerifiedChange, counted, one_line, scope_text,
};
use beadmux_core::start::coordinated::{check_enabled, check_worker_actor};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::{Delegation, add_launches, refused_worker};

/// What a recovery action does, for the check of the caller.
const RECOVER: &str = "recover a delegated run";

/// The longest value that one line shows, in characters.
const VALUE_CHARS: usize = 300;

/// `text` for one line of an output: without control characters and without
/// hidden characters.
pub fn shown(text: &str) -> String {
    one_line(&printable(text), VALUE_CHARS)
}

/// The text of an error of a recovery on one line. The error can have a
/// value from `bd`.
pub fn shown_error(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow::Error::msg(one_line(&printable(&error.to_string()), 4 * VALUE_CHARS))
}

/// A recovery action that the operator asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryRequest {
    /// Give the run a new coordinator.
    ReplaceCoordinator,
    /// Start a worker again on the bead, in the worktree of the worker that
    /// is gone.
    Restart(String),
    /// Record the session of an interrupted launch as the worker of the bead.
    Adopt(String),
    /// Give an interrupted step or an abandoned claim of the bead a clear
    /// state.
    Settle(String),
}

/// The finding that the operator saw.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Coordinator(CoordinatorFinding),
    Bead(Finding),
}

/// A recovery action that is possible: the result of
/// [`Delegation::plan_recovery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryPlan {
    run: String,
    request: RecoveryRequest,
    seen: Seen,
    /// The text that the operator reads before the question.
    pub summary: String,
    /// The question.
    pub question: &'static str,
}

impl RecoveryPlan {
    /// The id of the run.
    pub fn run(&self) -> &str {
        &self.run
    }

    /// The action that the operator asked for.
    pub fn request(&self) -> &RecoveryRequest {
        &self.request
    }
}

/// A command or an examination that is possible for a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextStep {
    /// The action.
    pub action: Action,
    /// What it does, or what the operator examines.
    pub text: String,
    /// The command. `None`: the text tells what to examine.
    pub command: Option<String>,
}

impl Delegation<'_> {
    /// Compares the run `id` with the machine. Without `id`: the run that is
    /// not ended. `None`: the project has no such run, and the function read
    /// only the run records. The function changes nothing.
    pub async fn recovery(&self, id: Option<&str>) -> anyhow::Result<Option<Reconciliation>> {
        let store = self.store();
        let run = match id {
            Some(id) => store.load_async(id).await?,
            None => match store.open_run_async().await? {
                Some(run) => run,
                None => return Ok(None),
            },
        };
        Ok(Some(self.reconcile(&run).await?))
    }

    /// [`Delegation::recovery`] of the run that is not ended, for a screen
    /// that shows each run. `None` also for a deliver run, which has no
    /// recovery for now (bdd-qqlz).
    pub async fn open_recovery(&self) -> anyhow::Result<Option<Reconciliation>> {
        let open = self.store().open_run_async().await?;
        match open.filter(|run| run.mode != RunMode::Deliver) {
            Some(run) => Ok(Some(self.reconcile(&run).await?)),
            None => Ok(None),
        }
    }

    async fn reconcile(&self, run: &RunRecord) -> anyhow::Result<Reconciliation> {
        let store = self.store();
        let host = self.host((0, 0));
        // The comparison changes nothing, so it checks no caller.
        let steps = self.steps(&store, &host, &StepCaller::Operator);
        Ok(steps.reconcile(&run.id).await?)
    }

    /// Records that the operator saw the summary of `seen`, so the next
    /// summary shows only later changes. Call it after the summary is on the
    /// screen. When the caller is not the operator
    /// ([`Delegation::require_operator`]), the function does nothing.
    pub async fn record_visit(&self, seen: &Reconciliation) -> anyhow::Result<()> {
        let what = "record a visit";
        if let Err(error) = self.require_operator(&seen.run, what).await {
            tracing::debug!(%error, "this caller makes no visit");
            return Ok(());
        }
        let store = self.store();
        Ok(store.record_visit_async(&seen.run.id, seen.read_at).await?)
    }

    /// Checks the recovery action `request` on the run of the project that
    /// is not ended. Only the operator can do this. An action that starts a
    /// session also gets the checks of the start of a run: the setting
    /// `delegate.enabled`, the runtime and the agent CLIs. The function
    /// changes nothing.
    pub async fn plan_recovery(&self, request: RecoveryRequest) -> anyhow::Result<RecoveryPlan> {
        let (_, run) = self.open_run().await?;
        self.require_operator(&run, RECOVER).await?;
        let found = self.reconcile(&run).await?;
        let plan = plan(&found, request).map_err(shown_error)?;
        match &plan.request {
            RecoveryRequest::ReplaceCoordinator => {
                self.check_recovery_start(&found.run, None).await?;
            }
            RecoveryRequest::Restart(bead) => {
                self.check_recovery_start(&found.run, Some(bead)).await?;
            }
            RecoveryRequest::Adopt(_) | RecoveryRequest::Settle(_) => {}
        }
        Ok(plan)
    }

    /// The checks before a recovery action starts a session of `run`.
    /// `bead` is the bead of a worker that starts again. `None`: the
    /// coordinator starts. A routed run has no fixed worker to check, only the
    /// recorded choice of `bead`.
    async fn check_recovery_start(
        &self,
        run: &RunRecord,
        bead: Option<&String>,
    ) -> anyhow::Result<()> {
        check_enabled(self.config).map_err(anyhow::Error::msg)?;
        let runtime = self.require_runtime()?;
        if run.routing.is_some()
            && let Some(bead) = bead
        {
            let route = run.beads.get(bead).and_then(|entry| entry.route());
            let route = route.context("the run record does not have the profile of the worker")?;
            let refused = refused_worker(self.config, runtime, &route.choice.agent).await;
            return match refused {
                Some((_, error)) => Err(anyhow::Error::msg(error).context("a worker cannot start")),
                None => Ok(()),
            };
        }
        let has_fixed_worker = run.mode == RunMode::Implement && run.routing.is_none();
        let worker = has_fixed_worker.then_some(&run.worker);
        if let Some(worker) = worker {
            check_worker_actor(self.config, worker).map_err(anyhow::Error::msg)?;
        }
        let coordinator = bead.is_none().then_some(&run.coordinator);
        self.check_agents(runtime, coordinator, worker).await
    }

    /// Does the action of `plan` after the operator confirmed it. A new
    /// session gets the pane size `size`. Returns the text of the result.
    /// When the state is not the state of the plan, the result is an error
    /// and nothing changes.
    pub async fn recover(&self, plan: &RecoveryPlan, size: (u16, u16)) -> anyhow::Result<String> {
        let store = self.store();
        let run = store.load_async(&plan.run).await?;
        let caller = self.require_operator(&run, RECOVER).await?;
        let host = self.host(size);
        let steps = self.steps(&store, &host, &caller);
        let id = run.id.as_str();
        let done = match (&plan.request, &plan.seen) {
            (RecoveryRequest::ReplaceCoordinator, Seen::Coordinator(seen)) => {
                steps.replace_coordinator(id, seen).await.map(|run| {
                    let session = run.coordinator_session.as_deref().unwrap_or_default();
                    format!(
                        "Started the coordinator session {session} for the delegated run {id}.\n\
                         Attach with: bdm attach {session}\n"
                    )
                })
            }
            (RecoveryRequest::Restart(bead), Seen::Bead(seen)) => {
                steps.restart(id, bead, seen).await.map(|started| {
                    let session = started.worker.session.name;
                    format!(
                        "Started the worker session {session} on the bead {bead} in the worktree \
                         of the earlier worker. This is attempt {} of {}.\n\
                         Attach with: bdm attach {session}\n",
                        started.attempt, run.limits.max_attempts
                    )
                })
            }
            (RecoveryRequest::Adopt(bead), Seen::Bead(seen)) => {
                steps.adopt(id, bead, seen).await.map(|worker| {
                    format!(
                        "The session {} is now the recorded worker of the bead {bead}.\n",
                        worker.session.name
                    )
                })
            }
            (RecoveryRequest::Settle(bead), Seen::Bead(seen)) => {
                steps.settle(id, bead, seen).await.map(|settled| {
                    let mut text = format!(
                        "The bead {bead} has the state {} in the delegated run now.\n",
                        settled.state.as_str()
                    );
                    if let Some(note) = &settled.note {
                        let _ = writeln!(text, "{}", shown(note));
                    }
                    text
                })
            }
            // `plan` gives each request its finding.
            (_, Seen::Coordinator(_) | Seen::Bead(_)) => {
                anyhow::bail!("the plan of the recovery has no finding for its action")
            }
        };
        done.map_err(shown_error)
    }
}

/// Checks `request` against the state `found` and makes the plan. `Err`
/// gives the reason of the refusal. The function does no I/O.
pub(super) fn plan(
    found: &Reconciliation,
    request: RecoveryRequest,
) -> Result<RecoveryPlan, DelegateError> {
    let run = &found.run;
    let (bead, action, step) = match &request {
        RecoveryRequest::ReplaceCoordinator => return plan_replacement(found),
        RecoveryRequest::Restart(bead) => (bead, Action::Restart, "restart"),
        RecoveryRequest::Adopt(bead) => (bead, Action::Adopt, "adopt the worker of"),
        RecoveryRequest::Settle(bead) => (bead, Action::Settle, "settle"),
    };
    if run.mode == RunMode::Plan {
        return Err(DelegateError::PlanRun { id: run.id.clone() });
    }
    let report = found.beads.iter().find(|report| report.bead == *bead);
    let report = report.ok_or_else(|| DelegateError::NotInRun { bead: bead.clone() })?;
    if let Some(reason) = refusal(found, report, action) {
        return Err(DelegateError::Refused {
            bead: bead.clone(),
            step,
            reason: format!("{reason}. `bdm delegate recover` shows what is possible"),
        });
    }
    let mut summary = format!("Delegated run {}\n", run.id);
    let _ = writeln!(summary, "  Bead:     {bead}  {}", shown(&report.title));
    let _ = writeln!(
        summary,
        "  Finding:  {}",
        shown(&report.finding.to_string())
    );
    for line in facts(run, report) {
        let _ = writeln!(summary, "  {line}");
    }
    let (effect, question) = match action {
        Action::Restart => {
            let attempts = run.beads.get(bead).map_or(0, |entry| entry.attempts);
            let _ = writeln!(
                summary,
                "  Attempt:  {} of {}",
                attempts.saturating_add(1),
                run.limits.max_attempts
            );
            (
                "bdm starts a new worker in this worktree and on this branch. The commits and the \
                 changes that are not committed stay.",
                "Start this worker?",
            )
        }
        Action::Adopt => (
            "bdm checks the session and records it as the worker of the bead. bdm starts and stops \
             no session.",
            "Record this worker?",
        ),
        _ => (
            "bdm gives the bead a clear state in the run. It releases the claim only when it can \
             prove that the run made it. It starts no session, sends no prompt, and changes no \
             worktree and no branch.",
            "Settle this step?",
        ),
    };
    let _ = writeln!(summary, "{effect}");
    Ok(RecoveryPlan {
        run: run.id.clone(),
        seen: Seen::Bead(report.finding.clone()),
        request,
        summary,
        question,
    })
}

fn plan_replacement(found: &Reconciliation) -> Result<RecoveryPlan, DelegateError> {
    let (run, coordinator) = (&found.run, &found.coordinator);
    if !coordinator.actions.contains(&Action::ReplaceCoordinator) {
        return Err(DelegateError::CannotReplace {
            id: run.id.clone(),
            finding: coordinator.finding.to_string(),
        });
    }
    let list = |ids: &[String]| match ids {
        [] => "none".to_owned(),
        ids => shown(&ids.join(", ")),
    };
    let mut summary = format!(
        "Delegated run {} ({}): {}\n",
        run.id,
        run.mode.as_str(),
        run.state.as_str()
    );
    let _ = writeln!(summary, "  Scope:          {}", scope_text(&run.scope));
    let _ = writeln!(summary, "  Finding:        {}", coordinator.finding);
    let _ = writeln!(
        summary,
        "  Completed work: {}",
        list(&found.summary.completed)
    );
    let _ = writeln!(summary, "  Active workers: {}", list(&found.summary.active));
    summary.push_str(
        "bdm starts a new coordinator session in the project root. The run keeps its scope, its \
         limits and its state.\n\
         The earlier coordinator can do no step of the run after that. The workers continue.\n",
    );
    Ok(RecoveryPlan {
        run: run.id.clone(),
        request: RecoveryRequest::ReplaceCoordinator,
        seen: Seen::Coordinator(coordinator.finding.clone()),
        summary,
        question: "Start this coordinator?",
    })
}

/// The reason why `action` is not possible for `report`. `None`: it is
/// possible.
fn refusal(found: &Reconciliation, report: &BeadReport, action: Action) -> Option<String> {
    let run = &found.run;
    if report.actions.contains(&action) {
        // The coordinator is the owner of the worker.
        let has_owner = action != Action::Restart || found.coordinator.session.is_some();
        return (!has_owner).then(|| {
            "the coordinator of the run has no session record. Give the run a new coordinator \
             first with `bdm delegate replace-coordinator`"
                .to_owned()
        });
    }
    let finding = report.finding.to_string();
    let is_stopped = matches!(
        report.finding,
        Finding::WorkerGone { .. }
            | Finding::Incomplete(_)
            | Finding::StaleResult
            | Finding::CheckFailed
            | Finding::ManualEdit { .. }
    );
    if action != Action::Restart || !is_stopped {
        return Some(finding);
    }
    let attempts = run.beads.get(&report.bead).map_or(0, |e| e.attempts);
    Some(
        if report.worker.as_ref().is_some_and(SeenSession::is_live) {
            format!(
                "its worker lives: {finding}. `bdm delegate retry {}` sends it a prompt",
                report.bead
            )
        } else if run.state == RunState::Paused {
            "the run is paused. Continue it first with `bdm delegate resume`".to_owned()
        } else if attempts >= run.limits.max_attempts {
            HoldReason::AttemptsSpent { attempts }.to_string()
        } else if report.state != BeadState::Running
            && run.running() >= usize::from(run.limits.max_workers)
        {
            let max_workers = run.limits.max_workers;
            HoldReason::NoSlot { max_workers }.to_string()
        } else {
            "bd does not show it in progress. A closed bead needs a failed check first: \
         `bdm delegate verify <bead> --checks failed`"
                .to_owned()
        },
    )
}

/// True when the operator must look at the bead before the run can go on. A
/// change in `bd` after the verify can be a comment, so it does not count.
fn bead_needs_operator(found: &Reconciliation, report: &BeadReport) -> bool {
    let is_blocker = found.summary.blockers.iter().any(|b| b.bead == report.bead);
    is_blocker && report.finding != Finding::VerifiedChanged(VerifiedChange::Bead)
}

/// True when a run that is not ended needs the operator: its coordinator
/// does not work, or a bead needs the operator.
fn needs_attention(found: &Reconciliation) -> bool {
    let is_coordinated = matches!(
        found.coordinator.finding,
        CoordinatorFinding::Live(_) | CoordinatorFinding::InStep
    );
    found.run.is_open()
        && (!is_coordinated || found.beads.iter().any(|b| bead_needs_operator(found, b)))
}

/// The beads of `found`. The beads that need the operator come first, then
/// the beads with an unresolved check.
fn sorted_beads(found: &Reconciliation) -> Vec<&BeadReport> {
    let mut beads: Vec<&BeadReport> = found.beads.iter().collect();
    beads.sort_by_key(|report| {
        let is_unresolved = found.summary.unresolved.contains(&report.bead);
        (!bead_needs_operator(found, report), !is_unresolved)
    });
    beads
}

fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// The session, the worktree and the branch of the bead of `report`, one line
/// for each.
fn facts(run: &RunRecord, report: &BeadReport) -> Vec<String> {
    let mut lines = Vec::new();
    let Some(entry) = run.beads.get(&report.bead) else {
        return lines;
    };
    let session = report.worker.as_ref().map(|worker| {
        let status = match worker.in_tmux {
            true => worker.status.to_string(),
            false => "its tmux session is gone".to_owned(),
        };
        (worker.identity.name.as_str(), status)
    });
    let recorded = || {
        let what = match report.finding {
            Finding::ReusedName { .. } => "another session has this name now",
            Finding::UnknownIdentity { .. } => "bdm cannot prove its identity",
            _ => "not found",
        };
        entry.session.as_deref().map(|name| (name, what.to_owned()))
    };
    if let Some((name, status)) = session.or_else(recorded) {
        lines.push(format!("Session:  {} ({status})", shown(name)));
    }
    if let Some(route) = entry.route() {
        lines.push(format!("Worker:   {}", shown(&route.to_string())));
    }
    let git = report.git.as_ref();
    let tree = report.worker.as_ref().and_then(|w| w.worktree.as_ref());
    let path = entry.worktree.as_ref().or(tree.map(|tree| &tree.path));
    if let Some(path) = path {
        let state = match git.map(|git| git.worktree) {
            Some(TreeFact::Missing) => " (missing)".to_owned(),
            Some(TreeFact::Present { uncommitted, .. }) => {
                let files = counted(uncommitted, "file", "files");
                format!(" ({files} with changes that are not committed)")
            }
            Some(TreeFact::NotAsked | TreeFact::Unreadable) | None => String::new(),
        };
        lines.push(format!(
            "Worktree: {}{state}",
            shown(&path.display().to_string())
        ));
    }
    let branch = entry.branch.as_ref().or(tree.map(|tree| &tree.branch));
    if let Some(branch) = branch {
        let state = match git.map(|git| &git.branch) {
            Some(BranchFact::Missing) => " (missing)".to_owned(),
            Some(BranchFact::Head { commit, base, .. }) => match base {
                Relation::Has { ahead } => {
                    let noun = if *ahead == 1 { "commit" } else { "commits" };
                    format!(" at {commit} ({ahead} {noun} after the start of the work)")
                }
                _ => format!(" at {commit}"),
            },
            Some(BranchFact::NotAsked | BranchFact::Unreadable) | None => String::new(),
        };
        lines.push(format!("Branch:   {}{state}", shown(branch)));
    }
    if let Some(commit) = &entry.commit {
        lines.push(format!("Verified: {}", shown(commit)));
    }
    if let Some(note) = &entry.note {
        lines.push(format!("Note:     {}", shown(note)));
    }
    lines
}

/// What the operator examines when `bdm` cannot decide about a bead.
fn examine(report: &BeadReport) -> String {
    let show = format!("`bd show {}`", shown(&report.bead));
    match &report.finding {
        Finding::ReusedName { session } => format!(
            "look at the worktree and the branch: they have the work of the run. The session {} \
             has only the name of the worker (`bdm ls`)",
            shown(session)
        ),
        Finding::UnknownIdentity { session } => format!(
            "look at the session {} (`bdm ls`), the worktree and the branch, and decide if the \
             session is the worker",
            shown(session)
        ),
        Finding::UnrecordedSession { session } => format!(
            "look at the session {}: stop it, or let it work and take the bead over",
            shown(session)
        ),
        Finding::MissingWorktree => {
            "look at the branch: it has the commits of the worker. Changes that were not committed \
             were only in the worktree"
                .to_owned()
        }
        Finding::BranchChanged(change) => match change {
            BranchChange::Missing => {
                "look at the worktree, and for the commits in `git reflog`".to_owned()
            }
            BranchChange::NotCheckedOut => {
                "look at the worktree with `git status` and `git branch`, and at the branch \
                 with `git log`"
                    .to_owned()
            }
            BranchChange::BaseLost | BranchChange::ResultLost { .. } => {
                "look at the branch with `git log` and `git reflog`: somebody replaced its commits"
                    .to_owned()
            }
        },
        Finding::ManualEdit { .. } => {
            "look at the worktree with `git status`, `git diff` and `git log`".to_owned()
        }
        Finding::VerifiedChanged(VerifiedChange::Bead) => {
            format!("look at {show}: a comment is also a change. The verified commit is the same")
        }
        Finding::VerifiedChanged(VerifiedChange::NotClosed { .. }) => {
            format!("look at {show}: somebody opened the bead again")
        }
        Finding::VerifiedChanged(_) => {
            "compare the branch and the worktree with the verified commit".to_owned()
        }
        Finding::Interrupted {
            worker: InterruptedWorker::Uncertain(names),
            ..
        } => format!(
            "look at these sessions: {}. Stop a session that is not necessary with `bdm stop`, \
             then read this summary again",
            shown(&names.join(", "))
        ),
        Finding::MissingBead => format!("look for the bead in bd: {show}"),
        Finding::ClaimedByOther { .. } => format!("look at {show} and ask its assignee"),
        Finding::Unknown(_) => {
            "find out why bdm cannot read this fact, then read this summary again".to_owned()
        }
        _ => format!("look at {show}, the session, the worktree and the branch"),
    }
}

/// The commands and examinations that are possible for the bead of `report`.
pub fn bead_steps(run: &RunRecord, report: &BeadReport) -> Vec<NextStep> {
    let bead = shown(&report.bead);
    let session = match (&report.worker, &report.finding) {
        (_, Finding::UnrecordedSession { session }) => shown(session),
        (Some(worker), _) => shown(&worker.identity.name),
        (None, _) => String::new(),
    };
    let step = |action: &Action| {
        let (text, command) = match action {
            Action::Attach => ("look at the session", format!("bdm attach {session}")),
            Action::Dispatch => (
                "start a new worker",
                match run.routing {
                    None => format!("bdm delegate dispatch {bead}"),
                    Some(_) => {
                        format!("bdm delegate dispatch {bead} --task {bead}=<TYPE>:<COMPLEXITY>")
                    }
                },
            ),
            Action::Verify => match &report.finding {
                Finding::Complete { commit } => (
                    "after a check of the result, record it",
                    format!("bdm delegate verify {bead} --checks passed --commit {commit}"),
                ),
                _ => (
                    "record a failed check, which opens the bead again",
                    format!("bdm delegate verify {bead} --checks failed"),
                ),
            },
            Action::Prompt => (
                "send the idle worker a prompt",
                format!("bdm delegate retry {bead} --file <FILE>"),
            ),
            Action::Restart => (
                "start a worker again in the same worktree",
                format!("bdm delegate restart {bead}"),
            ),
            Action::Adopt => (
                "record the session as the worker",
                format!("bdm delegate adopt {bead}"),
            ),
            Action::Settle => (
                "give the stopped step a clear state",
                format!("bdm delegate settle {bead}"),
            ),
            Action::Takeover => (
                "take the bead over",
                format!("bdm delegate takeover {bead}"),
            ),
            Action::Inspect => {
                return NextStep {
                    action: *action,
                    text: examine(report),
                    command: None,
                };
            }
            Action::ReplaceCoordinator | Action::Resume | Action::Handoff => {
                return run_step(*action);
            }
        };
        NextStep {
            action: *action,
            text: text.to_owned(),
            command: Some(command),
        }
    };
    report.actions.iter().map(step).collect()
}

/// The step for an action on the run.
fn run_step(action: Action) -> NextStep {
    let (text, command) = match action {
        Action::ReplaceCoordinator => (
            "give the run a new coordinator",
            "bdm delegate replace-coordinator",
        ),
        Action::Resume => ("continue the paused run", "bdm delegate resume"),
        _ => ("end the run", "bdm delegate handoff"),
    };
    NextStep {
        action,
        text: text.to_owned(),
        command: Some(command.to_owned()),
    }
}

/// The commands and examinations that are possible for the coordinator and
/// for the run.
pub fn coordinator_steps(found: &Reconciliation) -> Vec<NextStep> {
    let name = found.run.coordinator_session.as_deref().unwrap_or_default();
    let step = |action: &Action| match action {
        Action::Attach => NextStep {
            action: *action,
            text: "look at the session".to_owned(),
            command: Some(format!("bdm attach {}", shown(name))),
        },
        Action::Inspect => NextStep {
            action: *action,
            text: match &found.coordinator.finding {
                CoordinatorFinding::Interrupted { sessions } => format!(
                    "look at these sessions: {}. Stop each one with `bdm stop`, then give the run \
                     a new coordinator",
                    shown(&sessions.join(", "))
                ),
                CoordinatorFinding::UnknownIdentity => "decide if this session is the \
                     coordinator. If it is not, stop it with `bdm stop`, then give the run a new \
                     coordinator"
                    .to_owned(),
                _ => "look at the agent sessions with `bdm ls`, and examine tmux with `bdm doctor`"
                    .to_owned(),
            },
            command: None,
        },
        action => run_step(*action),
    };
    found.coordinator.actions.iter().map(step).collect()
}

fn write_steps(text: &mut String, indent: &str, steps: &[NextStep]) {
    for step in steps {
        let _ = match &step.command {
            Some(command) => writeln!(text, "{indent}> {}: {command}", step.text),
            None => writeln!(text, "{indent}> {}", step.text),
        };
    }
}

fn question_state(state: QuestionState) -> &'static str {
    match state {
        QuestionState::Open => "open",
        QuestionState::Deferred => "deferred",
        QuestionState::AnswerWaits => "answer_waits",
        QuestionState::Missing => "missing",
    }
}

fn question_text(question: &PendingQuestion) -> String {
    let record = shown(&question.record);
    let state = match question.state {
        QuestionState::Open => "waits for your answer",
        QuestionState::Deferred => "you deferred it",
        QuestionState::AnswerWaits => "the asker did not take the answer",
        QuestionState::Missing => return format!("{record}: bd does not have this record"),
    };
    let bead = question.bead.as_deref().map(shown);
    let bead = bead.map_or(String::new(), |bead| format!(" for {bead}"));
    format!(
        "{record}{bead} ({state}): {}\n      > bdm decisions show {record}",
        shown(&question.title)
    )
}

fn change_text(change: &Change) -> String {
    let what = match change.kind {
        ChangeKind::RunStarted => "the run started",
        ChangeKind::RunEnded => "the run ended",
        ChangeKind::CoordinatorStarted => "a coordinator started",
        ChangeKind::Attempt(phase) => match phase {
            AttemptPhase::Claiming => "the claim began",
            AttemptPhase::Claimed => "the run claimed the bead",
            AttemptPhase::Launching => "the start of a worker began",
            AttemptPhase::Launched => "a worker started",
            AttemptPhase::Prompting => "the send of a prompt began",
            AttemptPhase::Prompted => "the worker got a prompt",
            AttemptPhase::Failed => "an attempt failed",
        },
        ChangeKind::Checked(CheckOutcome::Passed) => "a check passed",
        ChangeKind::Checked(CheckOutcome::Failed) => "a check failed",
        ChangeKind::Escalated => "the bead went to the operator",
        ChangeKind::TakenOver => "you took the bead over",
        ChangeKind::SessionEnded => "the agent exited",
        ChangeKind::BeadClosed => "the bead was closed in bd",
        ChangeKind::BeadUpdated => "the bead changed in bd",
        ChangeKind::QuestionAsked => "the run asked a question",
        ChangeKind::QuestionDone => "a question was closed",
    };
    match &change.bead {
        Some(bead) => format!("{}  {}: {what}", time(change.at), shown(bead)),
        None => format!("{}  {what}", time(change.at)),
    }
}

/// The recovery summary of a run as text. The CLI and the TUI show it.
pub fn recovery_text(found: &Reconciliation) -> String {
    let (run, summary) = (&found.run, &found.summary);
    let mut text = format!(
        "Delegated run {} ({}): {}\n",
        run.id,
        run.mode.as_str(),
        run.state.as_str()
    );
    let _ = writeln!(text, "Goal: {}", shown(&run.goal));
    text.push_str(match (run.is_open(), needs_attention(found)) {
        (false, _) => "The run is ended.\n",
        (true, true) => "This run needs you. bdm starts nothing by itself.\n",
        (true, false) => "The run needs nothing from you now.\n",
    });
    if found.step_active {
        text.push_str(
            "Another command does a step of the run now. Read the summary again later.\n",
        );
    }
    text.push('\n');
    let list = |ids: &mut dyn Iterator<Item = &String>| {
        let ids: Vec<String> = ids.map(|id| shown(id)).collect();
        match ids.is_empty() {
            true => "none".to_owned(),
            false => ids.join(", "),
        }
    };
    let blockers = &mut summary.blockers.iter().map(|blocker| &blocker.bead);
    let questions = match &summary.questions {
        Some(questions) => questions.len().to_string(),
        None => "not known, because bdm cannot read bd".to_owned(),
    };
    for (label, value) in [
        ("Completed work:", list(&mut summary.completed.iter())),
        ("Active workers:", list(&mut summary.active.iter())),
        ("Blockers:", list(blockers)),
        ("Unresolved checks:", list(&mut summary.unresolved.iter())),
        ("Taken over:", list(&mut summary.manual.iter())),
        ("Pending questions:", questions),
    ] {
        let _ = writeln!(text, "{label:<19}{value}");
    }

    let session = run.coordinator_session.as_deref().map(shown);
    let _ = writeln!(
        text,
        "\nCoordinator: {}",
        session.as_deref().unwrap_or("no session")
    );
    let finding = shown(&found.coordinator.finding.to_string());
    let _ = writeln!(text, "      {finding}");
    write_steps(&mut text, "      ", &coordinator_steps(found));

    if !found.beads.is_empty() {
        let _ = writeln!(text, "\nBeads of the run: {}", found.beads.len());
    }
    for report in sorted_beads(found) {
        let attempts = run.beads.get(&report.bead).map_or(0, |e| e.attempts);
        let _ = writeln!(
            text,
            "  {}  {}  attempts {attempts}  {}",
            shown(&report.bead),
            report.state.as_str(),
            shown(&report.title)
        );
        let _ = writeln!(text, "      {}", shown(&report.finding.to_string()));
        for line in facts(run, report) {
            let _ = writeln!(text, "      {line}");
        }
        write_steps(&mut text, "      ", &bead_steps(run, report));
    }

    if let Some(questions) = summary.questions.as_ref().filter(|q| !q.is_empty()) {
        text.push_str("\nPending questions:\n");
        for question in questions {
            let _ = writeln!(text, "  {}", question_text(question));
        }
    }

    let _ = match run.last_visit {
        Some(at) => writeln!(
            text,
            "\nChanges since your last visit ({}): {}",
            time(at),
            summary.changes.len()
        ),
        None => writeln!(text, "\nChanges of the run: {}", summary.changes.len()),
    };
    for change in &summary.changes {
        let _ = writeln!(text, "  {}", change_text(change));
    }
    text
}

fn steps_json(steps: &[NextStep]) -> Vec<Value> {
    steps
        .iter()
        .map(|step| {
            json!({
                "action": step.action.name(),
                "command": step.command,
                "text": step.text,
            })
        })
        .collect()
}

/// The status of a session of the run: `gone` when its tmux session does not
/// exist.
fn session_status(session: Option<&SeenSession>) -> Option<String> {
    session.map(|session| match session.in_tmux {
        true => session.status.label().to_lowercase(),
        false => "gone".to_owned(),
    })
}

fn bead_json(found: &Reconciliation, report: &BeadReport) -> Value {
    let entry = found.run.beads.get(&report.bead);
    let git = report.git.as_ref();
    let files = match git.map(|git| git.worktree) {
        Some(TreeFact::Present { uncommitted, .. }) => Some(uncommitted),
        _ => None,
    };
    let (head, commits) = match git.map(|git| &git.branch) {
        Some(BranchFact::Head { commit, base, .. }) => {
            let ahead = match base {
                Relation::Has { ahead } => Some(*ahead),
                _ => None,
            };
            (Some(commit), ahead)
        }
        _ => (None, None),
    };
    let mut value = json!({
        "bead": report.bead,
        "title": report.title,
        "state": report.state.as_str(),
        "attempts": entry.map(|entry| entry.attempts),
        "finding": report.finding.name(),
        "text": report.finding.to_string(),
        "needs_operator": bead_needs_operator(found, report),
        "session": entry.and_then(|entry| entry.session.as_ref()),
        "status": session_status(report.worker.as_ref()),
        "worktree": entry.and_then(|entry| entry.worktree.as_ref()),
        "uncommitted_files": files,
        "branch": entry.and_then(|entry| entry.branch.as_ref()),
        "head": head,
        "commits": commits,
        "commit": entry.and_then(|entry| entry.commit.as_ref()),
        "note": entry.and_then(|entry| entry.note.as_ref()),
        "actions": steps_json(&bead_steps(&found.run, report)),
    });
    add_launches(&mut value, &found.run, entry);
    value
}

/// The recovery summary of a run as JSON, for `bdm delegate recover --json`.
pub fn recovery_json(found: &Reconciliation) -> Value {
    let (run, summary) = (&found.run, &found.summary);
    let beads: Vec<Value> = sorted_beads(found)
        .into_iter()
        .map(|report| bead_json(found, report))
        .collect();
    let blockers: Vec<Value> = summary
        .blockers
        .iter()
        .map(|blocker| json!({"bead": blocker.bead, "reason": blocker.reason}))
        .collect();
    let questions = summary.questions.as_ref().map(|questions| {
        let row = |question: &PendingQuestion| {
            json!({
                "record": question.record,
                "bead": question.bead,
                "title": question.title,
                "asked_at": question.asked_at,
                "state": question_state(question.state),
            })
        };
        questions.iter().map(row).collect::<Vec<Value>>()
    });
    let changes: Vec<Value> = summary
        .changes
        .iter()
        .map(|change| json!({"at": change.at, "bead": change.bead, "change": change.kind.name()}))
        .collect();
    json!({
        "id": run.id,
        "mode": run.mode.as_str(),
        "state": run.state.as_str(),
        "goal": run.goal,
        "read_at": found.read_at,
        "last_visit": run.last_visit,
        "step_active": found.step_active,
        "needs_attention": needs_attention(found),
        "coordinator": {
            "session": run.coordinator_session,
            "status": session_status(found.coordinator.session.as_ref()),
            "finding": found.coordinator.finding.name(),
            "text": found.coordinator.finding.to_string(),
            "actions": steps_json(&coordinator_steps(found)),
        },
        "beads": beads,
        "completed": summary.completed,
        "active": summary.active,
        "manual": summary.manual,
        "blockers": blockers,
        "unresolved": summary.unresolved,
        "questions": questions,
        "changes": changes,
    })
}

#[cfg(test)]
mod tests;
