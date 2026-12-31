//! The adapter of the navpoint Check CI, and its evidence (ARCHITECTURE 8.45).
//!
//! It only reads, so it needs no permission. Each look reads the checks of the
//! pushed commit by its id, never of a branch. The remote branch, and the pull
//! request when the voyage has one, must have exactly this commit before and
//! after a pass. A check that is absent, pending, canceled or unreadable is
//! never a pass. The adapter holds no slot and no session while it waits.
//!
//! `ci.json` in the directory of the voyage has one [`CiEntry`] for each
//! attempt. The value of the fact is only the reference of the entry.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

use super::intake::Secrets;
use super::publish::{Claim, Step, Stop};
use super::question::Revision;
use super::runner::{Actions, Found, Observed, Outcome, Report, Voyage};
use super::verify::reference_of;
use super::{Action, CourseStore, Fact, FailureKind, Result};
use crate::agent::status::strip_ansi;
use crate::decisions::{clean_block, clean_line};
use crate::delegate::deliver::publish::host::{self, PullState, Repository};
use crate::delegate::deliver::publish::{check_remote, publish_url};
use crate::delegate::run::{read_versioned, write_record};
use crate::promoter::repo::Repo;
use crate::pull_request::{Call, Program, PullRequestError, Runner};
use crate::slots::StartSlot;
use crate::worktree::{REMOTE, default_branch};

const VERSION: u32 = 1;
const RECORD: &str = "ci.json";
/// The wait between two looks at the checks.
const LOOK_WAIT: Duration = Duration::from_secs(30);
/// So many looks in a row without an answer end the attempt.
const UNREAD_MAX: u32 = 5;
/// The time that GitHub gets to start a workflow or a required check.
const QUIET_LIMIT: Duration = Duration::from_secs(180);
/// The most checks, workflow runs or rules that one call reads. A longer list
/// is unreadable: `bdm` must not judge a part of it.
const LIST_LIMIT: usize = 100;
/// The most logs in one report, and the part of each one, in characters.
const LOGS_MAX: usize = 3;
const LOG_CHARS: usize = 2000;
const TEXT_LIMIT: usize = 200;
/// The most checks that a message names.
const NAME_LIMIT: usize = 10;

const QUERY: &str = "query($owner:String!,$name:String!,$oid:GitObjectID!){\
    repository(owner:$owner,name:$name){object(oid:$oid){... on Commit{oid \
    statusCheckRollup{contexts(first:100){totalCount nodes{__typename \
    ... on CheckRun{databaseId name status conclusion title detailsUrl \
    checkSuite{id app{databaseId} workflowRun{event workflow{id name}}}} \
    ... on StatusContext{context state targetUrl description}}}} \
    checkSuites(first:100){totalCount nodes{id status conclusion createdAt \
    workflowRun{url event workflow{id name}} checkRuns(first:1){totalCount}}}}}}}";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckState {
    Passed,
    /// It did not apply, which tells nothing about the commit.
    Skipped,
    Pending,
    Failed,
    /// It ended without a judgment of the work, for example `cancelled`.
    Unclear,
}

/// One check of the commit, or a workflow run without a job of its own.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CiCheck {
    /// The complete name of GitHub. Only a text for a person shortens it.
    pub name: String,
    /// The GitHub App that made the check. A commit status has none.
    pub app: Option<i64>,
    pub workflow: Option<String>,
    pub state: CheckState,
    /// The word of GitHub, for example `timed_out`.
    pub status: String,
    pub required: bool,
    /// It is a workflow run, not a check, so it is never a required check.
    pub is_run: bool,
    pub link: Option<String>,
    pub detail: Option<String>,
    /// The id of the job, for its log.
    pub job: Option<u64>,
}

impl fmt::Display for CiCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", short(&self.name))?;
        if let Some(workflow) = &self.workflow {
            write!(f, " ({workflow})")?;
        }
        write!(f, ": {}", self.status)?;
        if self.required {
            f.write_str(", required")?;
        }
        for more in [&self.detail, &self.link].into_iter().flatten() {
            write!(f, "  {more}")?;
        }
        Ok(())
    }
}

/// A check that the target branch requires.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Requirement {
    pub context: String,
    /// Only a check of this GitHub App counts. `None`: each source counts.
    pub app: Option<i64>,
}

impl Requirement {
    /// GitHub writes `-1` or no id for a check without an app.
    fn new(context: String, app: Option<i64>) -> Self {
        let app = app.filter(|app| *app != -1);
        Self { context, app }
    }

    /// A check without a known app never counts for a requirement with one.
    fn accepts(&self, check: &CiCheck) -> bool {
        let is_app = self.app.is_none() || self.app == check.app;
        !check.is_run && is_app && self.context == check.name
    }
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&short(&self.context))?;
        match self.app {
            Some(app) => write!(f, " (app {app})"),
            None => Ok(()),
        }
    }
}

/// The checks of one commit at one moment.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Checks {
    /// What the target branch requires. Empty: each check counts.
    pub required: Vec<Requirement>,
    pub checks: Vec<CiCheck>,
}

/// What the checks tell about the commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Judgment {
    Passed,
    Pending(String),
    /// Nothing runs, and a necessary check is absent.
    Quiet(String),
    /// A check judged the work, and the work is not good.
    Defect,
    /// Only the operator can tell what it means.
    Unclear(String),
}

fn listed<'a>(checks: impl IntoIterator<Item = &'a CiCheck>) -> String {
    let names: Vec<String> = checks
        .into_iter()
        .map(|check| format!("{} ({})", short(&check.name), check.status))
        .collect();
    let more = names.len().saturating_sub(NAME_LIMIT);
    let mut text = names[..names.len() - more].join(", ");
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text
}

impl Checks {
    /// The checks that decide.
    fn deciding(&self) -> impl Iterator<Item = &CiCheck> {
        let all = self.required.is_empty();
        self.checks
            .iter()
            .filter(move |check| all || check.required)
    }

    fn failed(&self) -> impl Iterator<Item = &CiCheck> {
        self.deciding()
            .filter(|check| check.state == CheckState::Failed)
    }

    pub(super) fn judge(&self) -> Judgment {
        let of = |state| self.deciding().filter(move |check| check.state == state);
        let has = |state| of(state).next().is_some();
        let running = self.checks.iter();
        let mut running = running.filter(|check| check.state == CheckState::Pending);
        let is_absent = |own: &&Requirement| !self.checks.iter().any(|check| own.accepts(check));
        let absent = self.required.iter().filter(is_absent);
        let absent: Vec<String> = absent.map(ToString::to_string).collect();
        // The other checks can fail too, and one correction gets all of them.
        if has(CheckState::Pending) {
            let mut text = listed(of(CheckState::Pending));
            if has(CheckState::Failed) {
                text.push_str(&format!(". Failed: {}", listed(self.failed())));
            }
            return Judgment::Pending(text);
        }
        if has(CheckState::Failed) {
            return Judgment::Defect;
        }
        if has(CheckState::Unclear) {
            return Judgment::Unclear(format!(
                "CI ended without a judgment of the work: {}",
                listed(of(CheckState::Unclear))
            ));
        }
        if self.checks.is_empty() {
            return Judgment::Quiet("no workflow was triggered for the commit".into());
        }
        if !absent.is_empty() {
            let text = format!("the required checks did not start: {}", absent.join(", "));
            return match running.next() {
                Some(_) => Judgment::Pending(text),
                None => Judgment::Quiet(text),
            };
        }
        if !has(CheckState::Passed) {
            return Judgment::Quiet("CI skipped each check, so no check passed".into());
        }
        Judgment::Passed
    }
}

#[derive(Deserialize)]
struct Answer {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    repository: Option<RawRepository>,
}

#[derive(Deserialize)]
struct RawRepository {
    object: Option<RawCommit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCommit {
    #[serde(default)]
    oid: String,
    status_check_rollup: Option<Rollup>,
    check_suites: Option<List<RawSuite>>,
}

#[derive(Deserialize)]
struct Rollup {
    contexts: List<RawContext>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct List<T> {
    total_count: usize,
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum RawContext {
    #[serde(rename_all = "camelCase")]
    CheckRun {
        database_id: Option<u64>,
        name: String,
        status: String,
        conclusion: Option<String>,
        title: Option<String>,
        details_url: Option<String>,
        check_suite: Option<SuiteRef>,
    },
    #[serde(rename_all = "camelCase")]
    StatusContext {
        context: String,
        state: String,
        target_url: Option<String>,
        description: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SuiteRef {
    id: String,
    app: Option<App>,
    workflow_run: Option<RawRun>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct App {
    database_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSuite {
    id: String,
    status: String,
    conclusion: Option<String>,
    created_at: DateTime<Utc>,
    /// `None`: the suite is not of GitHub Actions. An app can have a suite
    /// that never starts, so only its checks count.
    workflow_run: Option<RawRun>,
    check_runs: Count,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: usize,
}

#[derive(Deserialize)]
struct RawRun {
    #[serde(default)]
    url: Option<String>,
    event: String,
    workflow: Workflow,
}

#[derive(Deserialize)]
struct Workflow {
    id: String,
    name: String,
}

fn short(text: &str) -> String {
    clean_line(text).chars().take(TEXT_LIMIT).collect()
}

fn some(text: Option<String>) -> Option<String> {
    text.map(|text| short(&text))
        .filter(|text| !text.is_empty())
}

/// The state and the word for a run or a suite.
fn state_of(status: &str, conclusion: Option<&str>) -> (CheckState, String) {
    let state = match (status, conclusion) {
        ("COMPLETED", Some("SUCCESS")) => CheckState::Passed,
        ("COMPLETED", Some("NEUTRAL" | "SKIPPED")) => CheckState::Skipped,
        ("COMPLETED", Some("FAILURE")) => CheckState::Failed,
        ("COMPLETED", _) => CheckState::Unclear,
        _ => CheckState::Pending,
    };
    let word = match status {
        "COMPLETED" => conclusion.unwrap_or("no conclusion"),
        _ => status,
    };
    (state, short(&word.to_ascii_lowercase()))
}

/// The suites that a newer run of the same workflow for the same event
/// replaced.
fn replaced(suites: &[RawSuite]) -> BTreeSet<&str> {
    let key = |suite: &RawSuite| {
        let run = suite.workflow_run.as_ref()?;
        Some((run.workflow.id.clone(), run.event.clone()))
    };
    let mut newest = BTreeMap::new();
    for suite in suites {
        if let Some(key) = key(suite) {
            let at = newest.entry(key).or_insert(suite.created_at);
            *at = suite.created_at.max(*at);
        }
    }
    let is_old = |suite: &&RawSuite| {
        let at = key(suite).and_then(|key| newest.get(&key));
        at.is_some_and(|at| suite.created_at < *at)
    };
    let old = suites.iter().filter(is_old);
    old.map(|suite| suite.id.as_str()).collect()
}

fn checks_of(commit: RawCommit) -> std::result::Result<Vec<CiCheck>, &'static str> {
    let contexts = commit.status_check_rollup.map(|rollup| rollup.contexts);
    let is_whole = |total: usize, read: usize| total == read && read <= LIST_LIMIT;
    if contexts
        .as_ref()
        .is_some_and(|list| !is_whole(list.total_count, list.nodes.len()))
        || commit
            .check_suites
            .as_ref()
            .is_some_and(|list| !is_whole(list.total_count, list.nodes.len()))
    {
        return Err("the commit has more checks than bdm reads");
    }
    let suites = commit.check_suites.map(|list| list.nodes);
    let suites = suites.unwrap_or_default();
    let old = replaced(&suites);
    let mut checks = Vec::new();
    for context in contexts.map(|list| list.nodes).unwrap_or_default() {
        checks.push(match context {
            RawContext::CheckRun {
                database_id,
                name,
                status,
                conclusion,
                title,
                details_url,
                check_suite,
            } => {
                let is_old = check_suite
                    .as_ref()
                    .is_some_and(|suite| old.contains(suite.id.as_str()));
                if is_old {
                    continue;
                }
                let (app, run) = match check_suite {
                    Some(suite) => (suite.app, suite.workflow_run),
                    None => (None, None),
                };
                let (state, status) = state_of(&status, conclusion.as_deref());
                CiCheck {
                    name,
                    app: app.and_then(|app| app.database_id),
                    state,
                    status,
                    required: false,
                    is_run: false,
                    link: details_url.as_deref().and_then(host::web_address),
                    detail: some(title),
                    job: database_id.filter(|_| run.is_some()),
                    workflow: run.map(|run| short(&run.workflow.name)),
                }
            }
            RawContext::StatusContext {
                context,
                state,
                target_url,
                description,
            } => CiCheck {
                name: context,
                app: None,
                workflow: None,
                state: match state.as_str() {
                    "SUCCESS" => CheckState::Passed,
                    "PENDING" | "EXPECTED" => CheckState::Pending,
                    "FAILURE" => CheckState::Failed,
                    _ => CheckState::Unclear,
                },
                status: short(&state.to_ascii_lowercase()),
                required: false,
                is_run: false,
                link: target_url.as_deref().and_then(host::web_address),
                detail: some(description),
                job: None,
            },
        });
    }
    // A later job of a run has no check before it starts. A run that did not
    // start has none at all.
    for suite in suites.iter().filter(|s| !old.contains(s.id.as_str())) {
        let Some(run) = &suite.workflow_run else {
            continue;
        };
        let (mut state, status) = state_of(&suite.status, suite.conclusion.as_deref());
        if state != CheckState::Pending && suite.check_runs.total_count > 0 {
            continue;
        }
        if matches!(state, CheckState::Failed | CheckState::Passed) {
            state = CheckState::Unclear;
        }
        let name = short(&run.workflow.name);
        checks.push(CiCheck {
            name: format!("workflow {name}"),
            app: None,
            workflow: None,
            state,
            status,
            required: false,
            is_run: true,
            link: run.url.as_deref().and_then(host::web_address),
            detail: Some(format!("event {}", short(&run.event))),
            job: None,
        });
    }
    Ok(checks)
}

fn encoded(branch: &str) -> String {
    let mut text = String::new();
    for byte in branch.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                text.push(char::from(byte));
            }
            _ => text.push_str(&format!("%{byte:02X}")),
        }
    }
    text
}

/// The checks that `target` requires, from its protection and from the rulesets.
async fn required<R: Runner>(
    runner: &R,
    dir: &Path,
    repository: &Repository,
    target: &str,
) -> std::result::Result<BTreeSet<Requirement>, PullRequestError> {
    #[derive(Deserialize)]
    struct Branch {
        #[serde(default)]
        protection: Option<Protection>,
    }
    #[derive(Deserialize)]
    struct Protection {
        #[serde(default)]
        required_status_checks: Option<Contexts>,
    }
    #[derive(Deserialize)]
    struct Contexts {
        /// The names of all required checks, without their apps.
        #[serde(default)]
        contexts: Vec<String>,
        #[serde(default)]
        checks: Vec<Required>,
    }
    #[derive(Deserialize)]
    struct Rule {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        parameters: Option<Parameters>,
    }
    #[derive(Deserialize)]
    struct Parameters {
        #[serde(default)]
        required_status_checks: Vec<Required>,
    }
    #[derive(Deserialize)]
    struct Required {
        context: String,
        /// The protection has `app_id`, and a ruleset has `integration_id`.
        #[serde(default, alias = "integration_id")]
        app_id: Option<i64>,
    }
    let requirement = |check: Required| Requirement::new(check.context, check.app_id);
    let hostname = format!("--hostname={}", repository.host);
    let base = format!("repos/{}/{}", repository.owner, repository.name);
    let name = encoded(target);
    let path = format!("{base}/branches/{name}");
    let call = Call::new(Program::Gh, dir, &["api", &hostname, &path]);
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let invalid =
        |call: &Call, err: serde_json::Error| call.unexpected(format!("invalid JSON: {err}"));
    let branch: Branch =
        serde_json::from_str(finished.stdout.trim()).map_err(|err| invalid(&call, err))?;
    let protection = branch.protection.and_then(|p| p.required_status_checks);
    let mut all = BTreeSet::new();
    if let Some(Contexts { contexts, checks }) = protection {
        all.extend(checks.into_iter().map(requirement));
        // A name here must not remove the app of the same check.
        let is_known = |name: &String| all.iter().any(|own| own.context == *name);
        let rest: Vec<String> = contexts.into_iter().filter(|n| !is_known(n)).collect();
        all.extend(rest.into_iter().map(|name| Requirement::new(name, None)));
    }

    let path = format!("{base}/rules/branches/{name}?per_page={LIST_LIMIT}");
    let call = Call::new(Program::Gh, dir, &["api", &hostname, &path]);
    let finished = runner.run(&call).await?;
    if !finished.success {
        // The branch exists, so this server or this plan has no rulesets.
        let has_none = ["HTTP 404", "Upgrade to GitHub"];
        if has_none.iter().any(|text| finished.stderr.contains(text)) {
            return Ok(all);
        }
        return Err(call.failed(&finished));
    }
    let rules: Vec<Rule> =
        serde_json::from_str(finished.stdout.trim()).map_err(|err| invalid(&call, err))?;
    if rules.len() >= LIST_LIMIT {
        return Err(call.unexpected("the branch has more rules than bdm reads"));
    }
    let rules = rules
        .into_iter()
        .filter(|rule| rule.kind == "required_status_checks");
    let checks = rules.filter_map(|rule| rule.parameters);
    let checks = checks.flat_map(|parameters| parameters.required_status_checks);
    all.extend(checks.map(requirement));
    Ok(all)
}

/// Reads the checks of `commit`, and those that `target` requires.
pub(super) async fn read<R: Runner>(
    runner: &R,
    dir: &Path,
    repository: &Repository,
    commit: &str,
    target: Option<&str>,
) -> std::result::Result<Checks, PullRequestError> {
    let required = match target {
        Some(target) => required(runner, dir, repository, target).await?,
        None => BTreeSet::new(),
    };
    let args = [
        "api",
        "graphql",
        &format!("--hostname={}", repository.host),
        "-f",
        &format!("owner={}", repository.owner),
        "-f",
        &format!("name={}", repository.name),
        "-f",
        &format!("oid={commit}"),
        "-f",
        &format!("query={QUERY}"),
    ];
    let call = Call::new(Program::Gh, dir, &args);
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let answer: Answer = serde_json::from_str(finished.stdout.trim())
        .map_err(|err| call.unexpected(format!("invalid JSON: {err}")))?;
    let found = answer.data.repository.and_then(|r| r.object);
    let found = found
        .filter(|found| found.oid == commit)
        .ok_or_else(|| call.unexpected("GitHub does not have the commit"))?;
    let mut checks = checks_of(found).map_err(|why| call.unexpected(why))?;
    for check in &mut checks {
        check.required = required.iter().any(|own| own.accepts(check));
    }
    Ok(Checks {
        required: required.into_iter().collect(),
        checks,
    })
}

/// The record of one attempt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CiEntry {
    /// The operation of the attempt in the record of the voyage.
    pub operation: Uuid,
    pub navpoint: String,
    pub attempt: u32,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub bead: String,
    pub commit: String,
    /// `<host>/<owner>/<name>`.
    pub repository: Option<String>,
    /// The branch whose required checks count.
    pub target: Option<String>,
    /// The pull request whose head is the commit.
    pub pull_request: Option<String>,
    /// The checks of the last look.
    pub found: Checks,
    pub outcome: Option<Outcome>,
}

/// All attempts of a voyage, the oldest first.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CiRecord {
    pub version: u32,
    pub entries: Vec<CiEntry>,
}

impl CourseStore {
    /// What the CI told about the commits of the voyage `id`.
    pub fn ci(&self, id: &str) -> Result<CiRecord> {
        let path = self.voyage_dir(id)?.join(RECORD);
        Ok(read_versioned(&path, VERSION)?.unwrap_or_default())
    }

    fn save_ci(&self, id: &str, entry: CiEntry) -> Result<()> {
        let mut record = self.ci(id)?;
        record.version = VERSION;
        let mut old = record.entries.iter_mut();
        match old.find(|old| old.operation == entry.operation) {
            Some(old) => *old = entry,
            None => record.entries.push(entry),
        }
        Ok(write_record(&self.voyage_dir(id)?.join(RECORD), &record)?)
    }
}

/// The summary of the recorded pass for `claim`, or why there is none. It makes
/// no remote call. The publisher reads the checks again before its write.
pub(super) async fn recorded(
    store: &CourseStore,
    claim: &Claim<'_>,
) -> std::result::Result<String, String> {
    let fact = Fact::Ci;
    let value = claim.voyage.progress.facts.get(&fact);
    let value = value.ok_or_else(|| format!("{fact}: the voyage has none"))?;
    let (id, operation) = reference_of(value)
        .ok_or_else(|| format!("{fact}: it is not a reference to evidence of bdm"))?;
    let read = store.run(move |store| Ok((store.status(&id)?, store.ci(&id)?)));
    let (source, record) = read.await.map_err(|error| format!("{fact}: {error}"))?;
    let mut entries = record.entries.into_iter();
    let entry = entries
        .find(|entry| entry.operation == operation)
        .ok_or_else(|| format!("{fact}: it has no record"))?;
    let mut attempts = source.progress.attempts.iter().rev();
    let last = attempts.find(|attempt| attempt.navpoint == entry.navpoint);
    let is_passed = last.is_some_and(|attempt| {
        attempt.operation == operation && matches!(attempt.outcome, Some(Outcome::Passed(_)))
    });
    // The stored outcome is not the judge.
    if source.progress.simulation || !is_passed || entry.found.judge() != Judgment::Passed {
        return Err(format!("{fact}: its last attempt did not pass"));
    }
    if entry.commit != claim.commit || entry.bead != claim.bead {
        return Err(format!("{fact}: it is for another bead or commit"));
    }
    let passed = entry.found.deciding();
    Ok(listed(
        passed.filter(|check| check.state == CheckState::Passed),
    ))
}

/// Where the commit is on the remote.
struct Place {
    repository: Repository,
    target: Option<String>,
    pull_request: Option<String>,
}

/// The adapter of Check CI.
pub struct Watcher<'a, R> {
    store: CourseStore,
    /// The project root.
    root: PathBuf,
    runner: &'a R,
    secrets: Secrets,
    wait: Duration,
    quiet_limit: Duration,
    /// The looks in a row without an answer.
    unread: u32,
    /// Since when nothing runs, although a check is absent.
    quiet: Option<Instant>,
    /// The checks of the last look, when all of them passed.
    green: Option<BTreeSet<(String, Option<i64>)>>,
}

impl<'a, R: Runner> Watcher<'a, R> {
    /// The secrets do not go into a record or a prompt.
    pub fn new(store: CourseStore, root: PathBuf, runner: &'a R, secrets: Secrets) -> Self {
        Self {
            store,
            root,
            runner,
            secrets,
            wait: LOOK_WAIT,
            quiet_limit: QUIET_LIMIT,
            unread: 0,
            quiet: None,
            green: None,
        }
    }

    #[cfg(test)]
    pub(super) fn without_waits(mut self) -> Self {
        (self.wait, self.quiet_limit) = (Duration::ZERO, Duration::from_millis(1500));
        self
    }

    /// Finds the commit on the remote. The branch and the pull request of the
    /// voyage must be at it, so an old result never counts for new work.
    async fn place(&self, voyage: &Voyage, entry: &CiEntry) -> Step<Place> {
        let hold = |why: String| Err(Stop::Hold(why));
        let (branch, commit) = (default_branch(&entry.bead), &entry.commit);
        let repo = Repo {
            runner: self.runner,
            root: &self.root,
        };
        let id = voyage.start.id.clone();
        let permission = self.store.run(move |store| store.permission(&id)).await;
        let permission = permission
            .map_err(|error| Stop::Hold(format!("cannot read the permission: {error}")))?;
        let (url, repository) = match &permission {
            Some(permission) => {
                let authority = &permission.authority;
                let repository = check_remote(&repo, authority, &branch).await?;
                (authority.url.clone(), repository)
            }
            None => {
                let url = publish_url(&repo, REMOTE).await?;
                let repository = Repository::of(&url).map_err(|why| Stop::Hold(why.into()))?;
                (url, repository)
            }
        };
        let head = repo.remote_head(&url, &branch).await?;
        if head.as_ref() != Some(commit) {
            return hold(format!(
                "the remote branch {branch} is at {}, not at the pushed commit {commit}",
                head.as_deref().unwrap_or("no commit")
            ));
        }
        let facts = &voyage.progress.facts;
        let own = [Fact::PullRequest, Fact::DraftPullRequest];
        let own = own.iter().find_map(|fact| facts.get(fact));
        let pulls = host::pulls(self.runner, &self.root, &repository, &branch).await?;
        let mut open = pulls.iter().filter(|pull| pull.state == PullState::Open);
        let pull = match own {
            Some(own) => match open.find(|pull| pull.pull.url == *own) {
                Some(pull) => Some(pull),
                None => return hold(format!("the pull request {own} is not open any more")),
            },
            None => open.next().filter(|_| open.next().is_none()),
        };
        let target = facts.get(&Fact::Target);
        if let Some(pull) = pull {
            let (url, base) = (&pull.pull.url, &pull.base);
            if own.is_some() && target.is_some_and(|target| target != base) {
                return hold(format!("the pull request {url} goes to {base} now"));
            }
            if pull.head.as_ref() != Some(commit) {
                return Err(Stop::Wait(format!(
                    "the pull request {url} to show the commit {commit}"
                )));
            }
        }
        Ok(Place {
            repository,
            target: target.or(pull.map(|pull| &pull.base)).cloned(),
            pull_request: pull.map(|pull| pull.pull.url.clone()),
        })
    }

    async fn look(&self, voyage: &Voyage, entry: &mut CiEntry) -> Step<Judgment> {
        let place = self.place(voyage, entry).await?;
        entry.repository = Some(place.repository.full());
        entry.target = place.target;
        entry.pull_request = place.pull_request;
        let (repository, target) = (&place.repository, entry.target.as_deref());
        let found = read(self.runner, &self.root, repository, &entry.commit, target);
        entry.found = found.await?;
        let judgment = entry.found.judge();
        if judgment == Judgment::Passed {
            // The branch can move during the look.
            self.place(voyage, entry).await?;
        }
        Ok(judgment)
    }

    async fn judged(&mut self, entry: &CiEntry, judgment: Judgment) -> Outcome {
        let commit = &entry.commit;
        let quiet = self.quiet.take();
        let green = self.green.take();
        match judgment {
            Judgment::Passed => {
                let checks = entry.found.checks.iter();
                let names = checks.map(|check| (check.name.clone(), check.app));
                let names: BTreeSet<_> = names.collect();
                // Without required names, nothing tells that a check is absent.
                if entry.found.required.is_empty() && green.as_ref() != Some(&names) {
                    let text = format!(
                        "a second look at the CI of {commit}: {} passed, and the project names no \
                         required check",
                        listed(entry.found.deciding())
                    );
                    self.green = Some(names);
                    return Outcome::Waiting(text);
                }
                Outcome::Passed(Default::default())
            }
            Judgment::Pending(why) => Outcome::Waiting(format!("the CI of {commit}: {why}")),
            Judgment::Quiet(why) => {
                let since = quiet.unwrap_or_else(Instant::now);
                self.quiet = Some(since);
                if since.elapsed() < self.quiet_limit {
                    return Outcome::Waiting(format!("the CI of {commit}: {why}"));
                }
                let hint = match entry.pull_request {
                    Some(_) => {
                        "Compare the triggers of the workflows with the target. GitHub also \
                         starts no workflow for a pull request with a conflict"
                    }
                    None => {
                        "The workflows can need a pull request. The course \"Draft PR before CI\" \
                         opens a draft first"
                    }
                };
                Outcome::Held(format!("{why} ({commit}). {hint}"))
            }
            Judgment::Unclear(why) => Outcome::Held(format!("{why} ({commit})")),
            Judgment::Defect => {
                let text = self.failure(entry).await;
                Outcome::Failed(FailureKind::Defect, text)
            }
        }
    }

    /// The failed checks with the ends of their logs. A log that `bdm` cannot
    /// read changes nothing about the failure.
    async fn failure(&self, entry: &CiEntry) -> String {
        let mut text = format!("the CI failed for the commit {}:", entry.commit);
        for check in entry.found.failed() {
            text.push_str(&format!("\n- {check}"));
        }
        let jobs = entry.found.failed();
        let jobs = jobs.filter_map(|check| Some((short(&check.name), check.job?)));
        for (name, job) in jobs.take(LOGS_MAX) {
            let log = match self.log(entry, job).await {
                Ok(log) => format!("The end of its log:\n{log}"),
                Err(error) => format!("bdm cannot read its log: {}", short(&error.to_string())),
            };
            text.push_str(&format!("\n\n{name}. {log}"));
        }
        self.secrets.hide(&clean_block(&text))
    }

    async fn log(
        &self,
        entry: &CiEntry,
        job: u64,
    ) -> std::result::Result<String, PullRequestError> {
        let repository = entry.repository.as_deref().unwrap_or_default();
        let args = [
            "run",
            "view",
            &format!("--job={job}"),
            "--log-failed",
            &format!("--repo={repository}"),
        ];
        let call = Call::new(Program::Gh, &self.root, &args);
        let finished = self.runner.run(&call).await?;
        if !finished.success {
            return Err(call.failed(&finished));
        }
        let lines = finished.stdout.lines().map(log_text).collect::<Vec<_>>();
        let log = clean_block(&strip_ansi(&lines.join("\n")));
        let skipped = log.chars().count().saturating_sub(LOG_CHARS);
        Ok(log.chars().skip(skipped).collect())
    }

    async fn load(&self, voyage: &Voyage) -> std::result::Result<CiEntry, String> {
        let progress = &voyage.progress;
        let operation = progress.outstanding.ok_or("no operation")?;
        let id = voyage.start.id.clone();
        let record = self.store.run(move |store| store.ci(&id)).await;
        let record = record.map_err(|error| error.to_string())?;
        let mut entries = record.entries.into_iter();
        if let Some(entry) = entries.find(|entry| entry.operation == operation) {
            return Ok(entry);
        }
        let fact = |fact: Fact| {
            let value = progress.facts.get(&fact).cloned();
            value.ok_or_else(|| format!("the voyage does not have {fact}"))
        };
        Ok(CiEntry {
            operation,
            navpoint: progress.current.clone(),
            attempt: progress.attempt,
            started_at: Utc::now(),
            ended_at: None,
            bead: fact(Fact::Bead)?,
            commit: fact(Fact::PushedCommit)?,
            repository: None,
            target: None,
            pull_request: None,
            found: Checks::default(),
            outcome: None,
        })
    }

    async fn run(&mut self, voyage: &Voyage) -> Report {
        let mut entry = match self.load(voyage).await {
            Ok(entry) => entry,
            Err(why) => return report(voyage, None, trouble(why)),
        };
        if let Some(outcome) = entry.outcome.clone() {
            return report(voyage, Some(&entry), outcome);
        }
        let look = self.look(voyage, &mut entry).await;
        if !matches!(look, Err(Stop::Trouble(_))) {
            self.unread = 0;
        }
        let mut outcome = match look {
            Ok(judgment) => self.judged(&entry, judgment).await,
            Err(Stop::Trouble(why)) => {
                self.unread += 1;
                self.green = None;
                let why = format!("bdm cannot read the CI: {why}");
                Outcome::from(if self.unread < UNREAD_MAX {
                    let look = format!("{} of {UNREAD_MAX}", self.unread);
                    Stop::Wait(format!("an answer of the remote, look {look}. {why}"))
                } else {
                    Stop::Trouble(why)
                })
            }
            Err(stop) => {
                self.green = None;
                stop.into()
            }
        };
        if let Outcome::Passed(values) = &mut outcome {
            values.insert(Fact::Ci, reference(voyage, &entry));
        }
        // One action alone stops with its report and asks nothing.
        if let Outcome::Held(why) = &outcome
            && voyage.course().is_standalone()
        {
            outcome = trouble(why.clone());
        }
        if !outcome.is_wait() {
            entry.ended_at = Some(Utc::now());
            entry.outcome = Some(outcome.clone());
        }
        let (id, saved) = (voyage.start.id.clone(), entry.clone());
        let saved = self.store.run(move |store| store.save_ci(&id, saved)).await;
        if let Err(error) = saved {
            outcome = trouble(format!("cannot write the CI record: {error}"));
        }
        report(voyage, Some(&entry), outcome)
    }
}

/// A line of `gh run view --log-failed` without the job, the step and the time.
fn log_text(line: &str) -> &str {
    let text = line.splitn(3, '\t').last().unwrap_or(line);
    let text = text.trim_start_matches('\u{feff}');
    match text.split_once(' ') {
        Some((time, rest)) if DateTime::parse_from_rfc3339(time).is_ok() => rest,
        _ => text,
    }
}

fn trouble(why: String) -> Outcome {
    Outcome::Failed(FailureKind::Trouble, why)
}

fn reference(voyage: &Voyage, entry: &CiEntry) -> String {
    format!("{}/{}", voyage.start.id, entry.operation)
}

/// A final report has the reference first, then the revision and the checks.
fn report(voyage: &Voyage, entry: Option<&CiEntry>, outcome: Outcome) -> Report {
    let mut evidence = Vec::new();
    if let Some(entry) = entry.filter(|_| !outcome.is_wait()) {
        evidence.push(reference(voyage, entry));
        evidence.push(entry.revision());
        evidence.extend(entry.found.checks.iter().map(ToString::to_string));
    }
    Report {
        outcome,
        evidence,
        session: None,
    }
}

impl CiEntry {
    /// The commit and where it is.
    pub fn revision(&self) -> String {
        let place = self.pull_request.as_ref().or(self.repository.as_ref());
        let place = place.map_or("an unknown repository", String::as_str);
        format!("commit {} in {place}", self.commit)
    }
}

impl<R: Runner> Actions for Watcher<'_, R> {
    async fn launch(
        &mut self,
        voyage: &Voyage,
        _action: &Action,
        _slot: Option<StartSlot>,
    ) -> Report {
        (self.unread, self.quiet, self.green) = (0, None, None);
        self.run(voyage).await
    }

    async fn poll(&mut self, voyage: &Voyage, _action: &Action) -> Report {
        tokio::time::sleep(self.wait).await;
        self.run(voyage).await
    }

    /// It only reads, so an operation without a result starts again.
    async fn observe(&mut self, voyage: &Voyage, _action: &Action) -> Observed {
        let mut observed = Observed {
            session: Found::No,
            effect: Found::No,
            result: None,
        };
        match self.load(voyage).await {
            Ok(entry) => {
                let outcome = entry.outcome.clone();
                observed.result = outcome.map(|outcome| report(voyage, Some(&entry), outcome));
            }
            Err(why) => observed.effect = Found::Unknown(why),
        }
        observed
    }

    /// The CI has no revision of its own. [`super::dispatch`] asks the adapter
    /// that knows the bead and the branch.
    async fn revision(&mut self, _voyage: &Voyage) -> std::result::Result<Revision, String> {
        Ok(Revision::default())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn suite(id: &str, minute: u32, status: &str, conclusion: Option<&str>, runs: usize) -> Value {
        json!({
            "id": id, "status": status, "conclusion": conclusion,
            "createdAt": format!("2026-12-31T10:{minute:02}:00Z"),
            "workflowRun": {"url": "https://x.test/run", "event": "push",
                "workflow": {"id": "W", "name": "CI"}},
            "checkRuns": {"totalCount": runs},
        })
    }

    fn job(suite: &str, conclusion: &str) -> Value {
        json!({
            "__typename": "CheckRun", "databaseId": 1, "name": "test", "status": "COMPLETED",
            "conclusion": conclusion, "title": null, "detailsUrl": "javascript:x",
            "checkSuite": {"id": suite, "workflowRun": {"event": "push",
                "workflow": {"id": "W", "name": "CI"}}},
        })
    }

    fn status(state: &str) -> Value {
        json!({"__typename": "StatusContext", "context": "lint", "state": state,
            "targetUrl": null, "description": "Lint"})
    }

    fn read_all(contexts: &[Value], suites: &[Value]) -> std::result::Result<Checks, &'static str> {
        let commit = json!({
            "oid": "a1",
            "statusCheckRollup": {"contexts": {"totalCount": contexts.len(), "nodes": contexts}},
            "checkSuites": {"totalCount": suites.len(), "nodes": suites},
        });
        Ok(Checks {
            required: Vec::new(),
            checks: checks_of(serde_json::from_value(commit).unwrap())?,
        })
    }

    fn judge(contexts: &[Value], suites: &[Value]) -> Judgment {
        read_all(contexts, suites).unwrap().judge()
    }

    #[test]
    fn a_newer_run_of_a_workflow_replaces_the_older_one() {
        let done = Some("SUCCESS");
        let both = [
            suite("old", 1, "COMPLETED", Some("CANCELLED"), 1),
            suite("new", 2, "COMPLETED", done, 1),
        ];
        let jobs = [job("old", "CANCELLED"), job("new", "SUCCESS")];
        assert_eq!(judge(&jobs, &both), Judgment::Passed);
        // The older green result does not hide the newer one.
        let jobs = [job("old", "SUCCESS"), job("new", "FAILURE")];
        assert_eq!(judge(&jobs, &both), Judgment::Defect);
        // Two jobs of one run with the same name both count.
        let jobs = [job("new", "SUCCESS"), job("new", "FAILURE")];
        assert_eq!(judge(&jobs, &both[1..]), Judgment::Defect);
        let found = read_all(&jobs, &both[1..]).unwrap();
        assert_eq!(found.checks[0].link, None);
    }

    #[test]
    fn a_workflow_that_did_not_end_is_pending_without_a_job() {
        let running = [suite("one", 1, "IN_PROGRESS", None, 1)];
        // A later job of the run has no check yet.
        let pending = judge(&[job("one", "SUCCESS")], &running);
        assert!(matches!(pending, Judgment::Pending(why) if why.contains("workflow CI")));
        // GitHub could not start the workflow.
        let broken = [suite("one", 1, "COMPLETED", Some("STARTUP_FAILURE"), 0)];
        assert!(matches!(judge(&[], &broken), Judgment::Unclear(_)));
        let broken = [suite("one", 1, "COMPLETED", Some("FAILURE"), 0)];
        assert!(matches!(judge(&[], &broken), Judgment::Unclear(_)));
        // An app that never reports does not hold the commit.
        let mut app = suite("app", 1, "QUEUED", None, 0);
        app["workflowRun"] = Value::Null;
        assert_eq!(
            judge(&[status("SUCCESS")], &[app.clone()]),
            Judgment::Passed
        );
        assert!(matches!(judge(&[], &[app]), Judgment::Quiet(_)));
    }

    #[test]
    fn a_commit_status_counts_and_a_part_of_the_list_does_not() {
        let states = ["PENDING", "FAILURE", "ERROR"].map(|state| judge(&[status(state)], &[]));
        assert!(matches!(
            states,
            [Judgment::Pending(_), Judgment::Defect, Judgment::Unclear(_)]
        ));
        let part = json!({"oid": "a1", "checkSuites": null,
            "statusCheckRollup": {"contexts": {"totalCount": 101, "nodes": [status("SUCCESS")]}}});
        assert!(checks_of(serde_json::from_value(part).unwrap()).is_err());
    }

    #[test]
    fn a_workflow_run_is_not_a_required_check() {
        let skipped = [suite("one", 1, "COMPLETED", Some("SKIPPED"), 0)];
        let mut found = read_all(&[status("SUCCESS")], &skipped).unwrap();
        found.required = ["lint", "workflow CI"]
            .map(|name| Requirement::new(name.to_owned(), None))
            .into();
        for check in &mut found.checks {
            check.required = found.required.iter().any(|own| own.accepts(check));
        }
        assert!(matches!(found.judge(), Judgment::Quiet(why) if why.contains("workflow CI")));
    }

    #[test]
    fn a_branch_name_is_one_part_of_the_address() {
        assert_eq!(encoded("release/1.x?y"), "release%2F1.x%3Fy");
    }
}
