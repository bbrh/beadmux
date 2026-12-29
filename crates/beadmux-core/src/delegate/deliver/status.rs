//! The state of a deliver run for the operator and for its coordinator: the
//! proposal, the verdict with all reasons, the evidence and the next steps.
//!
//! The titles, the findings, the reasons and the outputs come from agents
//! and from `bd`. The text shows each of them on one line, without control
//! characters and with an escape for each hidden character.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use super::facts::ProposalFacts;
use super::record::{
    CheckResult, FindingState, Hold, HoldKind, ProposalBead, ProposalRecord, ReviewState,
};
use super::verdict::{NotReadyReason, Verdict, current_check};
use crate::config::CheckConfig;
use crate::decisions::State;
use crate::delegate::handoff::one_line;
use crate::delegate::run::{BeadState, RunState};
use crate::delegate::text::printable;
use crate::session::model::AgentStatus;

/// The longest text of an agent on one line of the report, in characters.
const TEXT_CHARS: usize = 300;

/// What a session gives to the proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceKind {
    /// A branch review.
    Review,
    /// The results of the checks.
    Validation,
}

impl EvidenceKind {
    /// The name in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Validation => "validation",
        }
    }
}

/// A review session of the proposal branch or a validation session of the
/// run that `bdm` knows now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceSession {
    /// The session name.
    pub session: String,
    /// What the session gives.
    pub kind: EvidenceKind,
    /// The full commit id that the session examines.
    pub commit: String,
    /// The status of the agent.
    pub status: AgentStatus,
}

/// The proposal of [`RunStatus`](crate::delegate::RunStatus): the state, or
/// the reason why `bdm` cannot read it.
pub type DeliverPart = std::result::Result<Box<DeliverStatus>, String>;

/// The state of a deliver run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverStatus {
    /// The records and the present facts.
    pub facts: ProposalFacts,
    /// The present checks of the operator for the project.
    pub checks: Vec<CheckConfig>,
    /// The verdict of these facts and checks.
    pub verdict: Verdict,
    /// The sessions of the proposal, also those that the record does not
    /// have.
    pub sessions: Vec<EvidenceSession>,
}

impl DeliverStatus {
    /// The state from `facts`, the checks of the operator and the sessions.
    pub fn new(
        facts: ProposalFacts,
        checks: Vec<CheckConfig>,
        sessions: Vec<EvidenceSession>,
    ) -> Self {
        Self {
            verdict: facts.verdict(&checks),
            facts,
            checks,
            sessions,
        }
    }

    /// Returns true when the record has `session` with its commit.
    pub fn is_recorded(&self, session: &EvidenceSession) -> bool {
        let proposal = &self.facts.proposal;
        let commit = match session.kind {
            EvidenceKind::Review => proposal.review(&session.session).map(|r| &r.commit),
            EvidenceKind::Validation => proposal.validation(&session.session).map(|v| &v.commit),
        };
        commit == Some(&session.commit)
    }

    /// The sessions that no record names, for example because a step refused
    /// the session after its start.
    pub fn unrecorded(&self) -> Vec<&EvidenceSession> {
        let sessions = self.sessions.iter();
        sessions.filter(|s| !self.is_recorded(s)).collect()
    }

    /// The beads whose comment with the pull request failed.
    pub fn failed_comments(&self) -> Vec<&str> {
        let proposal = &self.facts.proposal;
        let done = &proposal.publication;
        if done.pull_request.is_none() || done.described.is_none() {
            return Vec::new();
        }
        let missing = |bead: &&ProposalBead| !done.commented.contains(&bead.bead);
        let beads = proposal.beads.iter().filter(missing);
        beads.map(|bead| bead.bead.as_str()).collect()
    }

    /// What the operator or the coordinator can do now, in a useful order.
    /// A run that is ended has no next step.
    pub fn next_steps(&self) -> Vec<String> {
        let run = &self.facts.run;
        let mut steps = Vec::new();
        match run.state {
            RunState::HandedOff => return steps,
            RunState::Paused => steps
                .push("The operator continues the paused run with `bdm delegate resume`.".into()),
            RunState::Active => {}
        }
        let proposal = &self.facts.proposal;
        for hold in &proposal.holds {
            steps.push(self.hold_step(hold));
        }
        self.decision_steps(&mut steps);
        let mut work = !proposal.holds.is_empty();
        for bead in &proposal.beads {
            if let Some(step) = self.bead_step(bead) {
                work = true;
                steps.push(step);
            }
        }
        let integrate = self.verdict.reasons().iter();
        let mut integrate =
            integrate.filter(|reason| matches!(reason, NotReadyReason::BeadNotIntegrated { .. }));
        if !work && integrate.next().is_some() {
            work = true;
            steps.push("Make the combined revision with `bdm delegate integrate`.".into());
        }
        // A new head makes a review and a check stale, so they come later.
        self.session_steps(&mut steps);
        if !work {
            self.evidence_steps(&mut steps);
        }
        self.finding_steps(&mut steps);
        for session in self.unrecorded() {
            let name = &session.session;
            let record = match session.kind {
                EvidenceKind::Review if proposal.is_head(&session.commit) => {
                    format!(". Or record the review with `bdm delegate review --record {name}`")
                }
                EvidenceKind::Review | EvidenceKind::Validation => String::new(),
            };
            steps.push(format!(
                "The run does not count the {} session {name}. The operator can examine it with \
                 `bdm attach {name}` and remove it with `bdm stop {name}` and `bdm remove \
                 {name}`{record}.",
                session.kind.as_str()
            ));
        }
        if self.verdict.is_ready() {
            steps.extend(self.ready_steps());
        }
        steps
    }

    fn hold_step(&self, hold: &Hold) -> String {
        let run = &self.facts.run.id;
        let bead = hold.beads.first().map_or("<bead>", String::as_str);
        let kind = hold.kind.as_str();
        let ask = |kind: &str| {
            format!(
                "Ask the operator with `bdm decisions ask --run {run}`. After the answer, send \
                 the hold to the worker with `bdm delegate fix {bead} --hold {} --decision <id>`",
                kind.replace('_', "-")
            )
        };
        match hold.kind {
            HoldKind::Conflict => format!("Hold ({kind}) of the bead {bead}: {}.", ask(kind)),
            HoldKind::UnexpectedFile => {
                let proposal = &self.facts.proposal;
                let session = proposal.bead(bead).and_then(|b| b.session.as_deref());
                format!(
                    "Hold ({kind}) of the bead {bead}: {}. Or the operator accepts the files with \
                     `bdm paths {} --accept`, then run `bdm delegate integrate`.",
                    ask(kind),
                    session.unwrap_or("<session>")
                )
            }
            HoldKind::UnknownCommit => format!(
                "Hold ({kind}) of the bead {bead}: bdm has no command that releases it. The \
                 operator examines the commits. When a branch below bead/ without a session \
                 record has them, rename or delete that branch. When they are the work of \
                 another verified bead, end this run with `bdm delegate reject` and start a \
                 deliver run that has this bead too. Else remove the commits from the session \
                 branch and record its new commit with `bdm delegate verify {bead} --checks \
                 passed --commit <id>`. Then run `bdm delegate integrate`."
            ),
            HoldKind::BranchMoved => format!(
                "Hold ({kind}) of the bead {bead}: examine the present commits of its branch and \
                 record them with `bdm delegate verify {bead} --checks passed --commit <id>`. A \
                 branch without the integrated commit needs the operator. Then run `bdm delegate \
                 integrate`."
            ),
            HoldKind::MissingCommit => format!(
                "Hold ({kind}) of the bead {bead}: the operator restores the commit and runs \
                 `bdm delegate integrate`, or ends the run with `bdm delegate reject`."
            ),
            HoldKind::PullRequestClosed => format!(
                "Hold ({kind}): somebody closed or merged the pull request. The operator opens it \
                 again and runs `bdm delegate publish`, or ends the run with `bdm delegate \
                 handoff`."
            ),
        }
    }

    fn decision_steps(&self, steps: &mut Vec<String>) {
        let run = &self.facts.run.id;
        for decision in self.facts.decisions.iter().filter(|d| d.is_open()) {
            let id = printable(&decision.id);
            steps.push(match decision.state {
                Some(State::Closed) | None => format!(
                    "The decision {id} has no answer, because it was withdrawn, replaced or \
                     removed. Ask the operator again with `bdm decisions ask --run {run}` and \
                     give its finding the new decision with `bdm delegate findings dispute \
                     <number> --decision <id>`, or dismiss the finding with `bdm delegate \
                     findings dismiss <number> --reason-file <file>`."
                ),
                _ => format!(
                    "The operator answers the decision {id}. See it with `bdm decisions show {id}`."
                ),
            });
        }
    }

    /// The step for a bead whose worker or branch has work that no verify
    /// has.
    fn bead_step(&self, bead: &ProposalBead) -> Option<String> {
        let id = &bead.bead;
        let entry = self.facts.run.beads.get(id);
        let state = entry.map(|entry| entry.state);
        let session = bead.session.as_deref().unwrap_or("<session>");
        let verify = format!("`bdm delegate verify {id} --checks passed --commit <id>`");
        let moved = self.facts.branch_heads.get(id) != Some(&bead.verified);
        let open = bead.fix_open() || moved;
        match state {
            Some(BeadState::Manual) => Some(format!(
                "The operator has the bead {id}, and the proposal waits for it. When the bead is \
                 closed and its worktree is clean, the operator runs {verify}. The coordinator \
                 cannot do this. Then run `bdm delegate integrate`. Or the operator refuses the \
                 proposal with `bdm delegate reject`."
            )),
            Some(BeadState::Escalated) => Some(format!(
                "The bead {id} needs the operator. Its session is {session}. When only this \
                 session stopped, continue it with `bdm resume {session}` and send the fix again. \
                 After the branch \
                 has the right commit, record it with {verify}, or take the bead over with `bdm \
                 delegate takeover {id}`."
            )),
            Some(BeadState::Failed) => {
                let problem = format!(
                    "The last check of the bead {id} failed. Send the problem with `bdm delegate \
                     fix {id}` and its `--finding`, `--check` or `--hold`, then verify the new \
                     commit. Or give the bead to the operator with `bdm delegate escalate {id} \
                     --file <file>`."
                );
                Some(if bead.fix_open() {
                    problem
                } else {
                    format!(
                        "{problem} When the present commit is right, the operator closes the bead \
                         again, then run {verify}."
                    )
                })
            }
            Some(BeadState::Running) => Some(format!(
                "The worker {session} has a fix for the bead {id}. Wait with `bdm wait {session} \
                 --json`, examine the new commit, then run {verify}."
            )),
            // The hold of the integration gives the step.
            _ if open && !self.has_hold(id) => Some(format!(
                "The branch of the bead {id} is not at the verified commit. Examine its present \
                 commit, then run {verify}."
            )),
            _ => None,
        }
    }

    fn has_hold(&self, bead: &str) -> bool {
        let mut holds = self.facts.proposal.holds.iter();
        holds.any(|hold| hold.beads.iter().any(|b| b == bead))
    }

    /// The steps for the reviews and the validations that are not complete.
    fn session_steps(&self, steps: &mut Vec<String>) {
        let proposal = &self.facts.proposal;
        let reviews = proposal.reviews.iter();
        let reviews = reviews
            .filter(|r| r.state == ReviewState::Running && proposal.is_head(&r.commit))
            .map(|r| (&r.session, EvidenceKind::Review));
        let validations = proposal.validations.iter();
        let validations = validations
            .filter(|v| v.ended_at.is_none() && proposal.is_head(&v.commit))
            .map(|v| (&v.session, EvidenceKind::Validation));
        for (name, kind) in reviews.chain(validations) {
            let found = self.sessions.iter().find(|s| &s.session == name);
            let command = match kind {
                EvidenceKind::Review => "review",
                EvidenceKind::Validation => "check",
            };
            let read = format!("`bdm delegate {command} {name}`");
            steps.push(match found.map(|s| s.status) {
                Some(AgentStatus::Waiting) => format!(
                    "The session {name} shows a dialog. The operator answers it with `bdm attach \
                     {name}`."
                ),
                Some(AgentStatus::Starting | AgentStatus::Running) => format!(
                    "The session {name} works. Wait with `bdm wait {name} --json`, then read its \
                     result with {read}."
                ),
                Some(AgentStatus::Idle | AgentStatus::Unknown) => format!(
                    "Read the result of the session {name} with {read}. When it has no result, \
                     its work can still run in the background: look with `bdm attach {name}` and \
                     read the result later, or start again with `bdm delegate {command}`."
                ),
                Some(AgentStatus::Exited { .. }) | None => format!(
                    "The session {name} does not run any more. Record this with {read}, then \
                     start again with `bdm delegate {command}`."
                ),
            });
        }
    }

    /// The steps for a review and for checks that the present head needs.
    fn evidence_steps(&self, steps: &mut Vec<String>) {
        let reasons = self.verdict.reasons();
        let review = reasons.iter().any(|reason| {
            matches!(
                reason,
                NotReadyReason::ReviewMissing
                    | NotReadyReason::ReviewStale { .. }
                    | NotReadyReason::ReviewFailed { .. }
                    | NotReadyReason::ReviewNotIndependent { .. }
            )
        });
        if review {
            steps.push("Start a review of the present head with `bdm delegate review`.".into());
        }
        let has = |test: fn(&NotReadyReason) -> bool| reasons.iter().any(test);
        if has(|reason| matches!(reason, NotReadyReason::NoRequiredCheck)) {
            steps.push(
                "The operator adds a required check to [[delegate.checks]] in the global \
                 configuration file. Without one, the proposal is never ready."
                    .into(),
            );
        }
        let runs = self.facts.proposal.validations.iter();
        let mut runs =
            runs.filter(|v| v.ended_at.is_none() && self.facts.proposal.is_head(&v.commit));
        let missing = has(|reason| {
            matches!(
                reason,
                NotReadyReason::CheckMissing { .. }
                    | NotReadyReason::CheckStale { .. }
                    | NotReadyReason::CheckCommandChanged { .. }
            )
        });
        if missing && runs.next().is_none() {
            steps.push("Run the checks of the present head with `bdm delegate check`.".into());
        }
        for reason in reasons {
            match reason {
                NotReadyReason::CheckFailed { name, .. } => steps.push(format!(
                    "Send the check {name} to the worker of the responsible bead with `bdm \
                     delegate fix <bead> --check {name}`."
                )),
                NotReadyReason::CheckCouldNotRun { name, .. } => steps.push(format!(
                    "The check {name} could not run. When the cause is the change, use `bdm \
                     delegate fix <bead> --check {name}`. When it is the computer or the sandbox, \
                     tell the operator, then run `bdm delegate check` again."
                )),
                _ => {}
            }
        }
    }

    fn finding_steps(&self, steps: &mut Vec<String>) {
        for finding in &self.facts.proposal.findings {
            if finding.state != FindingState::Open {
                continue;
            }
            let id = finding.id;
            let bead = finding.bead.as_deref().unwrap_or("<bead>");
            steps.push(format!(
                "Verify the finding {id} yourself. Then send it with `bdm delegate fix {bead} \
                 --finding {id}`, dismiss it with `bdm delegate findings dismiss {id} \
                 --reason-file <file>`, or ask the operator and run `bdm delegate findings \
                 dispute {id} --decision <id>`. After a fix and a new review, run `bdm delegate \
                 findings fixed {id}`."
            ));
        }
    }

    fn ready_steps(&self) -> Vec<String> {
        let proposal = &self.facts.proposal;
        let done = &proposal.publication;
        let mut steps = Vec::new();
        let published = done.described.is_some() && done.described == proposal.head;
        if proposal.authority.is_some()
            && (!published || done.error.is_some() || !self.failed_comments().is_empty())
        {
            steps.push("Publish the ready proposal with `bdm delegate publish`.".into());
        }
        steps.push(format!(
            "The operator examines the branch {} and the text of `bdm delegate summary`, and \
             merges the proposal. bdm never merges it. End the run with `bdm delegate handoff`, \
             or refuse the proposal with `bdm delegate reject`.",
            proposal.branch
        ));
        steps
    }

    /// The state as text, for the report of the run.
    pub(in crate::delegate) fn write(&self, text: &mut String) {
        let proposal = &self.facts.proposal;
        self.write_proposal(text);
        match &self.verdict {
            Verdict::Ready { commit } => {
                let _ = writeln!(text, "\nVerdict: ready at the commit {commit}");
            }
            Verdict::NotReady(reasons) => {
                let _ = writeln!(text, "\nVerdict: not ready");
                for reason in reasons {
                    let _ = writeln!(text, "  - {}", line(&reason.to_string()));
                }
            }
        }
        let _ = writeln!(text, "\nReviews: {}", proposal.reviews.len());
        for review in &proposal.reviews {
            let state = match &review.state {
                ReviewState::Running => "not complete".to_owned(),
                ReviewState::Completed => "completed".to_owned(),
                ReviewState::Failed { reason } => format!("failed: {}", line(reason)),
            };
            let model = review
                .model
                .as_deref()
                .map(|m| format!(", model {}", line(m)));
            let _ = writeln!(
                text,
                "  {} (agent {}{}): {state}, commit {}{}",
                review.session,
                line(&review.agent),
                model.unwrap_or_default(),
                review.commit,
                stale(proposal, &review.commit)
            );
        }
        let _ = writeln!(text, "Findings: {}", proposal.findings.len());
        for finding in &proposal.findings {
            let state = match &finding.state {
                FindingState::Open => "open".to_owned(),
                FindingState::Fixed { fix_commit, .. } => format!("fixed at {fix_commit}"),
                FindingState::Dismissed { reason } => format!("dismissed: {}", line(reason)),
                FindingState::Disputed { decision } => {
                    format!("disputed, decision {}", line(decision))
                }
            };
            let _ = writeln!(
                text,
                "  {} ({}, {}): {}\n      {state}",
                finding.id,
                finding.severity.as_str(),
                finding.bead.as_deref().unwrap_or("combination"),
                line(&finding.text)
            );
        }
        self.write_checks(text);
        if !self.facts.decisions.is_empty() {
            text.push_str("Decisions:\n");
        }
        for decision in &self.facts.decisions {
            let _ = writeln!(
                text,
                "  {} ({}): {}",
                line(&decision.id),
                decision.state.map_or("not found", State::as_str),
                line(
                    decision
                        .title
                        .as_deref()
                        .unwrap_or("no such decision record")
                )
            );
        }
        let unrecorded = self.unrecorded();
        if !unrecorded.is_empty() {
            text.push_str("Sessions that the run does not count:\n");
        }
        for session in unrecorded {
            let (kind, name) = (session.kind.as_str(), &session.session);
            let _ = writeln!(
                text,
                "  {name} ({kind}, {}), commit {}",
                session.status, session.commit
            );
        }
        let steps = self.next_steps();
        if !steps.is_empty() {
            text.push_str("\nNext steps:\n");
        }
        for step in steps {
            let _ = writeln!(text, "  - {step}");
        }
    }

    fn write_proposal(&self, text: &mut String) {
        let proposal = &self.facts.proposal;
        let head = proposal.head.as_deref();
        let _ = writeln!(text, "\nProposal: the branch {}", proposal.branch);
        let _ = writeln!(text, "  Commit: {}", head.unwrap_or("none yet"));
        if self.facts.branch != proposal.head {
            let found = self.facts.branch.as_deref();
            let _ = writeln!(
                text,
                "  The branch is not at this commit. It is at: {}",
                found.unwrap_or("no commit, the branch does not exist")
            );
        }
        let base = &proposal.base;
        let _ = write!(text, "  Base: {} at {}", base.branch, base.commit);
        if let Some(moved) = &base.moved_to {
            let _ = write!(text, ". The branch is now at {moved}");
        }
        text.push('\n');
        for bead in &proposal.beads {
            let state = match &bead.integrated {
                Some(commit) if *commit == bead.verified => "integrated",
                Some(_) => "an older commit is integrated",
                None => "not integrated",
            };
            let _ = writeln!(text, "  {}: verified {}, {state}", bead.bead, bead.verified);
        }
        let Some(authority) = &proposal.authority else {
            text.push_str("  Publishing: not authorized. The proposal stays on this computer.\n");
            return;
        };
        let _ = writeln!(
            text,
            "  Publishing: authorized to {} ({}), target branch {}",
            line(&authority.remote),
            line(&authority.url),
            line(&authority.target)
        );
        let done = &proposal.publication;
        if let Some(pushed) = &done.pushed {
            let _ = writeln!(text, "  Pushed: {pushed}{}", stale(proposal, pushed));
        }
        if let Some(pull) = &done.pull_request {
            let _ = writeln!(text, "  Pull request: {}", line(&pull.url));
        }
        let failed = self.failed_comments();
        if !failed.is_empty() {
            let _ = writeln!(
                text,
                "  Beads without the comment about the pull request: {}",
                failed.join(", ")
            );
        }
        if let Some(error) = &done.error {
            let _ = writeln!(text, "  The last publish failed: {}", line(error));
        }
    }

    fn write_checks(&self, text: &mut String) {
        let proposal = &self.facts.proposal;
        if self.checks.is_empty() {
            text.push_str("Checks: none is configured for this project\n");
        } else {
            let _ = writeln!(text, "Checks: {}", self.checks.len());
        }
        for check in &self.checks {
            let kind = if check.required {
                "required"
            } else {
                "optional"
            };
            match current_check(proposal, check) {
                Some(found) => {
                    let _ = writeln!(text, "  {}", one_line(&found.to_string(), 2 * TEXT_CHARS));
                    if let (CheckResult::Failed { .. }, Some(output)) =
                        (&found.result, &found.output)
                    {
                        let last = output.trim().lines().last().unwrap_or_default();
                        let _ = writeln!(text, "      last line of the output: {}", line(last));
                    }
                }
                None => {
                    let name = line(&check.name);
                    let _ = writeln!(text, "  {name} ({kind}): no result for this commit");
                }
            }
        }
        // The sessions that gave no results yet.
        let open: BTreeSet<&str> = proposal
            .validations
            .iter()
            .filter(|run| run.ended_at.is_none())
            .map(|run| run.session.as_str())
            .collect();
        for name in open {
            let status = self.sessions.iter().find(|s| s.session == name);
            let status = status.map_or("not found".to_owned(), |s| s.status.to_string());
            let _ = writeln!(text, "  validation session {name}: no results ({status})");
        }
    }
}

fn stale(proposal: &ProposalRecord, commit: &str) -> &'static str {
    if proposal.is_head(commit) {
        ""
    } else {
        " (not the present commit)"
    }
}

/// A text of an agent on one line.
fn line(text: &str) -> String {
    one_line(&printable(text), TEXT_CHARS)
}
