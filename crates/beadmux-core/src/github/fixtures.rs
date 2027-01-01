//! Answers of GitHub that the tests of each consumer use. Thus the tests show
//! the different decisions about the same facts.

use std::path::Path;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::config::PrScope;
use crate::pr_list::{self, Checks};
use crate::pull_request::{Call, Finished, PullRequestError, Runner};

pub const BRANCH: &str = "bead/a";
pub const TARGET: &str = "main";
pub const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub const OTHER_COMMIT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
pub const MERGE: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// A `gh` that gives the same answer to each call.
pub struct Answer {
    pub text: String,
    pub calls: Mutex<Vec<String>>,
}

impl Answer {
    pub fn new(json: &Value) -> Self {
        Self {
            text: json.to_string(),
            calls: Mutex::default(),
        }
    }
}

impl Runner for Answer {
    async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
        self.calls.lock().unwrap().push(call.shown());
        Ok(Finished {
            success: true,
            code: Some(0),
            stdout: self.text.clone(),
            stderr: String::new(),
        })
    }
}

/// The checks of one commit.
pub struct CheckFixture {
    pub name: &'static str,
    pub nodes: Vec<Value>,
    /// The number of checks that GitHub has.
    pub total: usize,
}

impl CheckFixture {
    /// The answer of GraphQL for the commit `oid`.
    pub fn answer(&self, oid: &str) -> Value {
        let rollup = json!({"contexts": {"totalCount": self.total, "nodes": self.nodes}});
        let rollup = if self.total == 0 { Value::Null } else { rollup };
        json!({"data": {"repository": {"object": {
            "oid": oid, "statusCheckRollup": rollup, "checkSuites": null,
        }}}})
    }
}

fn run(name: &str, status: &str, conclusion: Option<&str>) -> Value {
    json!({"__typename": "CheckRun", "name": name, "status": status, "conclusion": conclusion})
}

/// Each consumer must name each of these fixtures in its test.
pub fn checks() -> Vec<CheckFixture> {
    let done = |name, conclusion| run(name, "COMPLETED", Some(conclusion));
    let passed = || done("test", "SUCCESS");
    let status = |state| json!({"__typename": "StatusContext", "context": "lint", "state": state});
    let all = [
        ("success", vec![passed(), status("SUCCESS")]),
        (
            "success and skipped",
            vec![passed(), done("docs", "SKIPPED")],
        ),
        ("failure", vec![passed(), done("lint", "FAILURE")]),
        ("queued", vec![passed(), run("lint", "QUEUED", None)]),
        ("expected", vec![passed(), status("EXPECTED")]),
        (
            "failure and queued",
            vec![done("test", "FAILURE"), run("lint", "QUEUED", None)],
        ),
        (
            "skipped only",
            vec![done("test", "SKIPPED"), done("lint", "NEUTRAL")],
        ),
        ("stale", vec![passed(), done("lint", "STALE")]),
        ("cancelled", vec![passed(), done("lint", "CANCELLED")]),
        ("error", vec![passed(), status("ERROR")]),
        ("absent", Vec::new()),
        (
            "malformed",
            vec![passed(), json!({"__typename": "CheckRun", "name": "lint"})],
        ),
        ("partial", vec![passed()]),
    ];
    let fixture = |(name, nodes): (&'static str, Vec<Value>)| CheckFixture {
        name,
        total: if name == "partial" { 101 } else { nodes.len() },
        nodes,
    };
    all.into_iter().map(fixture).collect()
}

/// One pull request in the JSON of `gh pr`, with the fields of all queries.
pub struct PullFixture {
    pub name: &'static str,
    pub json: Value,
}

pub fn pull(name: &str) -> Value {
    let mut pull = json!({
        "number": 7, "url": "https://github.test/acme/app/pull/7", "title": "A", "body": "B",
        "state": "OPEN", "headRefName": BRANCH, "headRefOid": COMMIT, "baseRefName": TARGET,
        "isCrossRepository": false, "isDraft": false, "mergeCommit": null,
        "author": {"login": "me"}, "reviewDecision": "APPROVED", "statusCheckRollup": [],
        "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-04T08:15:00Z",
    });
    let mut set = |key: &str, value: Value| pull[key] = value;
    match name {
        "open" => {}
        "closed" => set("state", "CLOSED".into()),
        "merged" => {
            set("state", "MERGED".into());
            set("mergeCommit", json!({ "oid": MERGE }));
        }
        "draft" => set("isDraft", true.into()),
        "fork" => set("isCrossRepository", true.into()),
        "wrong commit" => set("headRefOid", OTHER_COMMIT.into()),
        other => panic!("no fixture {other}"),
    }
    pull
}

pub fn pulls() -> Vec<PullFixture> {
    ["open", "closed", "merged", "draft", "fork", "wrong commit"]
        .map(|name| PullFixture {
            name,
            json: pull(name),
        })
        .into()
}

/// What the list of the pull requests shows for these checks.
pub async fn shown(nodes: &[Value]) -> Option<Checks> {
    let mut pull = pull("open");
    pull["statusCheckRollup"] = nodes.into();
    let gh = Answer::new(&json!([pull]));
    let list = pr_list::list(&gh, Path::new("/repo"), PrScope::All).await;
    list.unwrap().remove(0).checks
}
