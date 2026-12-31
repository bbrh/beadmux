//! The checks of the combined revision of a deliver run.
//!
//! The code of a proposal comes from agents, so no check runs on the host.
//! [`Steps::start_validation`] starts a validation session: an agent session
//! with its own detached worktree at the present head and an enforced
//! sandbox. `bdm` puts the check list of the operator in the result
//! directory of the session ([`CheckRequest`]). In the sandbox,
//! `bdm run-checks` runs each command and writes a file with the results
//! ([`CheckReport`]).
//!
//! [`Steps::complete_validation`] reads that file. **The results are
//! reported by a sandboxed session. They are a report, not a proof:** the
//! commands of the checks run code of agents, and this code can write the
//! file too. Thus `bdm` compares the file with its own record of the run,
//! the commit and the commands, and examines the worktree of the session
//! itself. A difference never gives a passed check. The evidence names the
//! session and the sandbox.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::record::{CheckEvidence, CheckResult, ProposalRecord, ValidationRun};
use super::review::{DeliverHost, head_of, tail};
use super::{check_active, check_open};
use crate::agent::prompt::ChecksBrief;
use crate::agent::status::strip_ansi;
use crate::config::CheckConfig;
use crate::delegate::dispatch::Steps;
use crate::delegate::outcome::SessionFacts;
use crate::delegate::run::{RunAgent, RunRecord, read_record, write_record};
use crate::delegate::text::{clean_block, clean_line, counted, printable};
use crate::delegate::{DelegateError, Result};
use crate::paths::{CHECK_REPORT_FILE_NAME, CHECK_REQUEST_FILE_NAME};
use crate::session::model::AgentStatus;

/// The version of [`CheckRequest`] and of [`CheckReport`].
pub const CHECKS_VERSION: u32 = 1;

/// The longest text of an error from the session in a reason, in characters.
const ERROR_LIMIT: usize = 300;

/// The messages of the operating system for an access that a sandbox
/// refuses.
const SANDBOX_MESSAGES: [&str; 2] = ["Operation not permitted", "Read-only file system"];

/// The check list that `bdm` gives to a validation session. The session can
/// change its copy, so `bdm` compares the results with the proposal record
/// and not with this file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRequest {
    /// The version ([`CHECKS_VERSION`]).
    pub version: u32,
    /// The id of the deliver run.
    pub run: String,
    /// The full commit id that the checks are for.
    pub commit: String,
    /// The worktree of the session. The commands run there.
    pub worktree: PathBuf,
    /// The checks, in their order.
    pub checks: Vec<CheckConfig>,
}

impl CheckRequest {
    /// The request of `brief` for the session with the worktree `worktree`.
    pub fn new(brief: &ChecksBrief, worktree: &Path) -> Self {
        Self {
            version: CHECKS_VERSION,
            run: brief.run.clone(),
            commit: brief.head_oid.clone(),
            worktree: worktree.to_path_buf(),
            checks: brief.checks.clone(),
        }
    }

    /// Writes the request to the result directory `dir`.
    pub(crate) fn write(&self, dir: &Path) -> crate::Result<()> {
        crate::fsutil::write_json(&dir.join(CHECK_REQUEST_FILE_NAME), self)
    }

    /// Reads the request from the result directory `dir`. `None`: the
    /// directory has no request.
    pub fn read(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(CHECK_REQUEST_FILE_NAME);
        let request: Option<Self> = read_record(&path)?;
        match request {
            Some(request) if request.version != CHECKS_VERSION => {
                Err(DelegateError::UnsupportedVersion {
                    path,
                    found: request.version,
                    supported: CHECKS_VERSION,
                })
            }
            request => Ok(request),
        }
    }
}

/// The results that `bdm run-checks` writes in the sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReport {
    /// The version ([`CHECKS_VERSION`]).
    pub version: u32,
    /// The id of the deliver run.
    pub run: String,
    /// The full commit id of the request.
    pub commit: String,
    /// True after the last check. A file with `false` is from a run that
    /// did not end.
    pub complete: bool,
    /// The results, in the order of the request.
    pub checks: Vec<CheckEntry>,
}

impl CheckReport {
    /// Writes the report to the result directory `dir`, with a temporary
    /// file and a rename.
    pub fn write(&self, dir: &Path) -> Result<()> {
        write_record(&dir.join(CHECK_REPORT_FILE_NAME), self)
    }
}

/// One check in a [`CheckReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckEntry {
    /// The name of the check.
    pub name: String,
    /// The command that ran.
    pub command: Vec<String>,
    /// How the command ended.
    #[serde(flatten)]
    pub exit: CheckExit,
    /// The problem of the worktree after the command: another `HEAD` or a
    /// changed tracked file. Then the check did not examine the commit only.
    #[serde(default)]
    pub changed_tree: Option<String>,
    /// The run time in milliseconds.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// The end of the output.
    #[serde(default)]
    pub output: Option<String>,
}

/// How the command of a check ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "exit", rename_all = "snake_case")]
pub enum CheckExit {
    /// The command ended with an exit code.
    Code {
        /// The exit code.
        code: i32,
    },
    /// A signal ended the command.
    Signal {
        /// The number of the signal.
        signal: i32,
    },
    /// `bdm run-checks` stopped the command at its time limit.
    TimedOut,
    /// The program did not start.
    NotStarted {
        /// The error of the operating system.
        error: String,
    },
    /// `bdm run-checks` did not start the command.
    NotRun {
        /// The cause.
        reason: String,
    },
}

/// The inputs of the start of a validation session.
#[derive(Debug, Clone, Copy)]
pub struct ValidationRequest<'a> {
    /// The deliver run.
    pub run: &'a RunRecord,
    /// The agent choice of the session.
    pub agent: &'a RunAgent,
    /// The commit and the checks.
    pub brief: &'a ChecksBrief,
}

/// A validation session of `bdm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationSession {
    /// The session name.
    pub session: String,
    /// The agent definition.
    pub agent: String,
    /// The id of the deliver run.
    pub run: String,
    /// The full commit id that the worktree of the session got.
    pub commit: String,
    /// The sandbox that the launch plan forces on the session
    /// ([`LaunchPlan::enforced_sandbox`](crate::LaunchPlan::enforced_sandbox)).
    /// `None`: no sandbox. `bdm` does not accept such a session.
    pub sandbox: Option<String>,
}

/// The worktree of a validation session now, from git on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeState {
    /// The full commit id of `HEAD`.
    pub head: String,
    /// The number of tracked files with a change.
    pub changed: u32,
}

/// What the validation steps need from the machine. No function runs a
/// command of a check.
pub trait ValidationHost {
    /// Starts a validation session in a new detached worktree at
    /// `request.brief.head_oid`. `Err` gives the reason: the agent has no
    /// enforced sandbox, the start failed, or the agent exited at once.
    fn start_validation(
        &self,
        request: ValidationRequest<'_>,
    ) -> impl Future<Output = std::result::Result<ValidationSession, String>> + Send;

    /// The validation session `session`. `None`: `bdm` has no such session,
    /// or it is not a validation session.
    fn validation_session(
        &self,
        session: &str,
    ) -> impl Future<Output = Option<ValidationSession>> + Send;

    /// The text of the results file of the session `session`. `None`: the
    /// file does not exist. `Err` gives the reason why `bdm` does not read
    /// it, for example because it is not a regular file.
    fn check_report(
        &self,
        session: &str,
    ) -> impl Future<Output = std::result::Result<Option<String>, String>> + Send;

    /// The state of the worktree of the session `session`.
    fn validation_tree(
        &self,
        session: &str,
    ) -> impl Future<Output = std::result::Result<TreeState, String>> + Send;
}

/// The present state of the work of a validation session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationOutcome {
    /// The record has a result for each check.
    Recorded,
    /// The agent starts or works on a turn.
    Working,
    /// The agent shows a dialog. Only the operator answers it.
    NeedsOperator,
    /// No signal gives the status of the agent.
    StatusUnknown,
    /// The agent is idle, and the results file is missing or not complete.
    /// The checks can still run in the background.
    NoResult,
}

impl ValidationOutcome {
    /// The short name in the JSON output.
    pub fn name(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::Working => "working",
            Self::NeedsOperator => "needs_operator",
            Self::StatusUnknown => "status_unknown",
            Self::NoResult => "no_result",
        }
    }
}

impl fmt::Display for ValidationOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Recorded => "the results of the checks are recorded",
            Self::Working => "the validation session works",
            Self::NeedsOperator => {
                "the validation session shows a dialog, and only the operator answers it"
            }
            Self::StatusUnknown => "the status of the validation session is not known",
            Self::NoResult => "the validation session is idle, and its results are not complete",
        })
    }
}

/// The result of [`Steps::complete_validation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    /// The validation in the proposal record.
    pub validation: ValidationRun,
    /// The state of the work of the session.
    pub outcome: ValidationOutcome,
    /// True when the session checked another commit than the present head.
    /// Such results do not count.
    pub stale: bool,
    /// The evidence of this validation. Empty without
    /// [`ValidationOutcome::Recorded`].
    pub checks: Vec<CheckEvidence>,
}

impl fmt::Display for CheckEvidence {
    /// One line for the operator. It says who reported the result.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.required {
            "required"
        } else {
            "optional"
        };
        write!(f, "{} ({kind}): ", printable(&self.name))?;
        match &self.result {
            CheckResult::Passed => write!(f, "passed")?,
            CheckResult::Failed { reason } => write!(f, "failed: {}", printable(reason))?,
            CheckResult::CouldNotRun { reason } => {
                write!(f, "could not run: {}", printable(reason))?;
            }
        }
        write!(
            f,
            " (commit {}, reported by the sandboxed session {}, sandbox {})",
            self.commit, self.session, self.sandbox
        )
    }
}

impl<H: DeliverHost> Steps<'_, H> {
    /// Starts a validation session for the present head of the proposal of
    /// the deliver run `id` with the agent choice `agent`, and records it.
    /// The run must be active.
    ///
    /// `checks` are the checks of the operator for this project
    /// ([`DelegateConfig::checks_for`](crate::config::DelegateConfig::checks_for)).
    /// The function runs none of them.
    pub async fn start_validation(
        &self,
        id: &str,
        agent: &RunAgent,
        checks: Vec<CheckConfig>,
        now: DateTime<Utc>,
    ) -> Result<ValidationRun> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_active(&run)?;
        let proposal = self.proposals().load_async(id).await?;
        let head = head_of(&proposal)?.to_owned();
        if checks.is_empty() {
            return Err(DelegateError::NoChecks);
        }
        let brief = ChecksBrief {
            run: run.id.clone(),
            head_oid: head.clone(),
            checks,
            voyage: false,
        };
        let request = ValidationRequest {
            run: &run,
            agent,
            brief: &brief,
        };
        let started = self.host.start_validation(request).await;
        let found = started.map_err(DelegateError::ValidationStart)?;
        let refused = |reason: &str| {
            let session = &found.session;
            DelegateError::ValidationStart(format!("the session {session} {reason}"))
        };
        if found.commit != head || found.run != run.id {
            return Err(refused("is not for the present head of this run"));
        }
        let Some(sandbox) = found.sandbox.clone().filter(|name| !name.is_empty()) else {
            return Err(refused("has no enforced sandbox"));
        };
        self.check_independent(&run, &found.session).await?;
        if proposal.review(&found.session).is_some() {
            return Err(refused("is a reviewer of the proposal"));
        }
        let validation = ValidationRun {
            session: found.session,
            agent: found.agent,
            sandbox,
            commit: head,
            checks: brief.checks,
            started_at: now,
            ended_at: None,
        };
        let stored = validation.clone();
        self.proposals()
            .update_async(id, now, move |record| {
                record.validations.push(stored);
                Ok(())
            })
            .await?;
        Ok(validation)
    }

    /// Reads the results of the validation session `session` and records
    /// one result for each check, when the session ended its work.
    ///
    /// A session that is gone or that exited gives `could_not_run` for each
    /// check without a usable result. While the session works, or when it is
    /// idle without a complete file, the record does not change, and a later
    /// call can complete the validation. A second call for a recorded
    /// validation changes nothing.
    pub async fn complete_validation(
        &self,
        id: &str,
        session: &str,
        now: DateTime<Utc>,
    ) -> Result<ValidationReport> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_open(&run)?;
        let proposal = self.proposals().load_async(id).await?;
        let validation = proposal
            .validation(session)
            .cloned()
            .ok_or_else(|| DelegateError::UnknownValidation(session.to_owned()))?;
        let stale = !proposal.is_head(&validation.commit);
        if let Some(ended) = validation.ended_at {
            return Ok(ValidationReport {
                checks: recorded(&proposal, &validation, ended),
                validation,
                outcome: ValidationOutcome::Recorded,
                stale,
            });
        }
        // A later session can have the name of a session that was removed.
        let present = self.host.validation_session(session).await;
        let same = present.is_some_and(|found| {
            found.commit == validation.commit
                && found.run == run.id
                && found.sandbox.as_ref() == Some(&validation.sandbox)
        });
        let (facts, text) = if same {
            let facts = self.host.facts(session).await;
            (facts, self.host.check_report(session).await)
        } else {
            let gone = "the validation session does not exist any more";
            (SessionFacts::unknown(), Err(gone.to_owned()))
        };
        let report = match text {
            Ok(Some(text)) => parse(&text, &run.id, &validation).map(Some),
            Ok(None) => Ok(None),
            Err(reason) => Err(reason),
        };
        let outcome = outcome(&facts, &report);
        if outcome != ValidationOutcome::Recorded {
            return Ok(ValidationReport {
                validation,
                outcome,
                stale,
                checks: Vec::new(),
            });
        }
        let report = report.and_then(|report| {
            report.ok_or_else(|| "the validation session wrote no results file".to_owned())
        });
        let tree = if same {
            self.host.validation_tree(session).await
        } else {
            Err("the validation session does not exist any more".to_owned())
        };
        let checks = evaluate(&validation, &report, &tree, now);
        let mut ended = validation;
        ended.ended_at = Some(now);
        let (new, evidence) = (ended.clone(), checks.clone());
        self.proposals()
            .update_async(id, now, move |record| {
                let mut old = record.validations.iter_mut().rev();
                if let Some(old) = old.find(|old| old.session == new.session) {
                    *old = new;
                }
                record.checks.extend(evidence);
                Ok(())
            })
            .await?;
        Ok(ValidationReport {
            validation: ended,
            outcome,
            stale,
            checks,
        })
    }
}

/// The evidence of a validation that ended at `ended`.
fn recorded(
    proposal: &ProposalRecord,
    validation: &ValidationRun,
    ended: DateTime<Utc>,
) -> Vec<CheckEvidence> {
    let own = |check: &&CheckEvidence| {
        check.session == validation.session
            && check.commit == validation.commit
            && check.recorded_at == ended
    };
    proposal.checks.iter().filter(own).cloned().collect()
}

pub(crate) type Report = std::result::Result<Option<CheckReport>, String>;

/// The state of the work from the status of the session and its file.
pub(crate) fn outcome(facts: &SessionFacts, report: &Report) -> ValidationOutcome {
    let ended = match report {
        Ok(Some(report)) => report.complete,
        Ok(None) => false,
        // No later write of `bdm run-checks` is probable.
        Err(_) => true,
    };
    match facts.status {
        None | Some(AgentStatus::Exited { .. }) => ValidationOutcome::Recorded,
        Some(AgentStatus::Starting | AgentStatus::Running) => ValidationOutcome::Working,
        Some(AgentStatus::Waiting) => ValidationOutcome::NeedsOperator,
        Some(AgentStatus::Unknown) => ValidationOutcome::StatusUnknown,
        Some(AgentStatus::Idle) if ended => ValidationOutcome::Recorded,
        Some(AgentStatus::Idle) => ValidationOutcome::NoResult,
    }
}

/// Reads the untrusted results file `text`. `Err` gives the reason why it is
/// not a report about `validation`.
pub(crate) fn parse(
    text: &str,
    run: &str,
    validation: &ValidationRun,
) -> std::result::Result<CheckReport, String> {
    let report: CheckReport = serde_json::from_str(text).map_err(|error| {
        format!(
            "the results file is not valid: {}",
            short(&error.to_string())
        )
    })?;
    if report.version != CHECKS_VERSION {
        return Err(format!(
            "the results file has the version {}, not {CHECKS_VERSION}",
            report.version
        ));
    }
    if report.run != run {
        return Err("the results file is for another run".to_owned());
    }
    if report.commit != validation.commit {
        return Err(format!(
            "the results file is for another commit than {}",
            validation.commit
        ));
    }
    Ok(report)
}

/// The evidence for each check of `validation`. Only an exit code 0 of the
/// right command in a worktree without a change gives a passed check.
pub(crate) fn evaluate(
    validation: &ValidationRun,
    report: &std::result::Result<CheckReport, String>,
    tree: &std::result::Result<TreeState, String>,
    now: DateTime<Utc>,
) -> Vec<CheckEvidence> {
    let tree = match tree {
        Ok(tree) if tree.head != validation.commit => {
            Some("the worktree of the session is not at the commit any more".to_owned())
        }
        Ok(tree) if tree.changed > 0 => Some(format!(
            "the worktree of the session has {} with a change",
            counted(tree.changed, "tracked file", "tracked files")
        )),
        Ok(_) => None,
        Err(reason) => Some(format!(
            "bdm cannot examine the worktree of the session: {}",
            short(reason)
        )),
    };
    let one = |check: &CheckConfig| {
        let entry = match report {
            Ok(report) => entry_of(report, check),
            Err(reason) => Err(reason.clone()),
        };
        let output = entry.as_ref().ok().and_then(|entry| {
            let text = clean_block(&strip_ansi(entry.output.as_deref()?));
            (!text.is_empty()).then(|| tail(&text).to_owned())
        });
        let result = match &entry {
            Err(reason) => CheckResult::CouldNotRun {
                reason: reason.clone(),
            },
            Ok(entry) => match result_of(entry, check, output.as_deref()) {
                CheckResult::Passed => match &tree {
                    Some(reason) => CheckResult::CouldNotRun {
                        reason: format!("the result does not count: {reason}"),
                    },
                    None => CheckResult::Passed,
                },
                result => result,
            },
        };
        CheckEvidence {
            name: check.name.clone(),
            command: check.command.clone(),
            required: check.required,
            commit: validation.commit.clone(),
            session: validation.session.clone(),
            sandbox: validation.sandbox.clone(),
            result,
            duration_ms: entry.ok().and_then(|entry| entry.duration_ms),
            output,
            recorded_at: now,
        }
    };
    validation.checks.iter().map(one).collect()
}

/// The one entry of `check` in `report`.
fn entry_of<'r>(
    report: &'r CheckReport,
    check: &CheckConfig,
) -> std::result::Result<&'r CheckEntry, String> {
    let mut entries = report.checks.iter().filter(|e| e.name == check.name);
    let entry = entries
        .next()
        .ok_or("the results file has no entry for the check")?;
    if entries.next().is_some() {
        return Err("the results file has more than one entry for the check".to_owned());
    }
    if entry.command != check.command {
        return Err("the results file has another command for the check".to_owned());
    }
    Ok(entry)
}

fn result_of(entry: &CheckEntry, check: &CheckConfig, output: Option<&str>) -> CheckResult {
    let could_not = |reason: String| CheckResult::CouldNotRun { reason };
    let refused = || {
        let output = output.unwrap_or_default();
        SANDBOX_MESSAGES.into_iter().find(|m| output.contains(m))
    };
    let ended = |how: String| match refused() {
        Some(message) => could_not(format!(
            "{how}, and the output shows a restriction of the sandbox ({message})"
        )),
        None => CheckResult::Failed { reason: how },
    };
    if let Some(change) = &entry.changed_tree {
        return could_not(format!(
            "the worktree changed during the check: {}",
            short(change)
        ));
    }
    match &entry.exit {
        CheckExit::Code { code: 0 } => CheckResult::Passed,
        CheckExit::Code { code } => ended(format!("exit code {code}")),
        CheckExit::Signal { signal } => ended(format!("the signal {signal} ended the command")),
        CheckExit::TimedOut => could_not(format!(
            "the command did not end in its time limit of {} seconds",
            check.timeout_secs
        )),
        CheckExit::NotStarted { error } => {
            could_not(format!("the program did not start: {}", short(error)))
        }
        CheckExit::NotRun { reason } => {
            could_not(format!("the command did not run: {}", short(reason)))
        }
    }
}

/// One short line of the untrusted text `text`.
fn short(text: &str) -> String {
    let line: String = printable(&clean_line(&strip_ansi(text)));
    line.chars().take(ERROR_LIMIT).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_goes_through_the_result_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(CheckRequest::read(dir.path()).unwrap(), None);
        let brief = ChecksBrief {
            run: "run-0000000b".to_owned(),
            head_oid: "c".repeat(40),
            checks: vec![CheckConfig {
                name: "test".to_owned(),
                command: vec!["cargo".to_owned(), "test".to_owned()],
                required: true,
                timeout_secs: 60,
                project: None,
            }],
            voyage: false,
        };
        let mut request = CheckRequest::new(&brief, Path::new("/tree"));
        request.write(dir.path()).unwrap();
        assert_eq!(
            CheckRequest::read(dir.path()).unwrap().as_ref(),
            Some(&request)
        );
        request.version = 2;
        request.write(dir.path()).unwrap();
        let other = CheckRequest::read(dir.path());
        assert!(matches!(
            other,
            Err(DelegateError::UnsupportedVersion { found: 2, .. })
        ));
    }
}
