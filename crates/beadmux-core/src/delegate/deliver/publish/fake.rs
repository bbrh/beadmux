//! A fake `gh`, and git with a local remote behind a fake `ssh` program. Nothing
//! here uses the network.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::pull_request::{Call, Finished, Program, PullRequestError, Runner};

pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

pub fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{text}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A pull request of the fake GitHub.
#[derive(Debug, Clone, PartialEq)]
pub struct FakePull {
    pub number: u64,
    pub state: &'static str,
    pub base: String,
    pub head: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// The event that starts the workflow of the fake GitHub.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Trigger {
    /// A push of any branch.
    #[default]
    Push,
    PullRequest,
    Never,
}

/// The names and the states of the jobs at one look: `QUEUED`, `IN_PROGRESS`
/// or a conclusion.
pub type Look = Vec<(&'static str, &'static str)>;

/// The workflow `CI`. Each commit that starts it takes the next script.
#[derive(Default)]
pub struct Workflow {
    pub trigger: Trigger,
    /// The looks for each commit. The last look stays. Without a script, the
    /// two jobs pass.
    pub scripts: VecDeque<Vec<Look>>,
    /// The commits with a run, and their other looks.
    pub runs: Vec<(String, VecDeque<Look>)>,
    /// The commits of the looks, in their order.
    pub looks: Vec<String>,
    pub required: Vec<&'static str>,
    /// The `required_status_checks` of the protection, in place of `required`.
    pub protection: Option<serde_json::Value>,
    /// The required checks of the ruleset, in place of `required`.
    pub ruleset: Option<serde_json::Value>,
    /// The `checkSuite.app` of each job. The others are of GitHub Actions.
    pub apps: Vec<serde_json::Value>,
}

impl Workflow {
    fn look(&mut self, commit: &str) -> Look {
        self.looks.push(commit.to_owned());
        if !self.runs.iter().any(|(own, _)| own == commit) {
            let passed = vec![vec![
                ("ubuntu-latest", "SUCCESS"),
                ("macos-latest", "SUCCESS"),
            ]];
            let script = self.scripts.pop_front().unwrap_or(passed);
            self.runs.push((commit.to_owned(), script.into()));
        }
        let run = self.runs.iter_mut().find(|(own, _)| own == commit);
        let looks = &mut run.unwrap().1;
        match looks.len() {
            0 | 1 => looks.front().cloned().unwrap_or_default(),
            _ => looks.pop_front().unwrap(),
        }
    }
}

/// The answer of GitHub for the checks of `commit`. Without a job there is no
/// workflow run.
pub fn answer(commit: &str, look: &Look, apps: &[serde_json::Value]) -> serde_json::Value {
    let is_open = |state: &str| matches!(state, "QUEUED" | "IN_PROGRESS");
    let words = |state: &'static str| match is_open(state) {
        true => (state, None),
        false => ("COMPLETED", Some(state)),
    };
    let run = serde_json::json!({
        "url": "https://github.test/acme/app/actions/runs/7", "event": "push",
        "workflow": {"id": "W1", "name": "CI"},
    });
    let jobs = look.iter().enumerate().map(|(at, (name, state))| {
        let (status, conclusion) = words(state);
        let actions = serde_json::json!({"databaseId": 15368});
        let app = apps.get(at).unwrap_or(&actions);
        serde_json::json!({
            "__typename": "CheckRun", "databaseId": at + 1, "name": name, "status": status,
            "conclusion": conclusion, "title": null,
            "detailsUrl": format!("https://github.test/acme/app/actions/runs/7/job/{}", at + 1),
            "checkSuite": {"id": "S1", "app": app, "workflowRun": run},
        })
    });
    let jobs: Vec<_> = jobs.collect();
    let is_running = look.iter().any(|(_, state)| is_open(state));
    let suites = match look.is_empty() {
        true => Vec::new(),
        false => vec![serde_json::json!({
            "id": "S1", "createdAt": "2026-12-31T10:00:00Z", "workflowRun": run,
            "status": if is_running { "IN_PROGRESS" } else { "COMPLETED" },
            "conclusion": if is_running { None } else { Some("SUCCESS") },
            "checkRuns": {"totalCount": jobs.len()},
        })],
    };
    let rollup = (!jobs.is_empty())
        .then(|| serde_json::json!({"contexts": {"totalCount": jobs.len(), "nodes": jobs}}));
    serde_json::json!({"data": {"repository": {"object": {
        "oid": commit, "statusCheckRollup": rollup,
        "checkSuites": {"totalCount": suites.len(), "nodes": suites},
    }}}})
}

#[derive(Default)]
pub struct GitHub {
    pub workflow: Workflow,
    /// So many next calls find no network.
    pub outage: usize,
    /// Runs one time, at the next look at the checks.
    pub at_checks: Option<Box<dyn FnOnce() + Send>>,
    pub pulls: Vec<FakePull>,
    pub calls: Vec<String>,
    /// The next call with this word fails and does nothing.
    pub fail: Option<&'static str>,
    /// The next `pr create` does its work, but `bdm` gets no result.
    pub lose_create: bool,
    /// Runs one time, at the next `pr list`.
    pub at_list: Option<Box<dyn FnOnce() + Send>>,
}

/// Runs the real git with the fake `ssh`, and answers `gh` itself. The
/// variable `GIT_SSH_COMMAND` wins over the configuration, so a variable of
/// the caller cannot give the tests a real connection.
pub struct Fake {
    ssh: PathBuf,
    /// The bare remote. It gives the head of a pull request.
    remote: PathBuf,
    pub github: Mutex<GitHub>,
}

impl Fake {
    pub fn new(ssh: PathBuf, remote: PathBuf) -> Self {
        Self {
            ssh,
            remote,
            github: Mutex::default(),
        }
    }

    fn head(&self, branch: &str) -> String {
        git(
            &self.remote,
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    }

    fn gh(&self, call: &Call) -> std::result::Result<Finished, PullRequestError> {
        let line = call.shown();
        let mut github = self.github.lock().unwrap();
        github.calls.push(line.clone());
        let args: Vec<&str> = call.args.iter().map(|a| a.to_str().unwrap()).collect();
        let value = |name: &str| {
            let found = args.iter().find_map(|arg| arg.strip_prefix(name));
            found.unwrap_or_else(|| panic!("no {name} in {line}"))
        };
        let ok = |stdout: String| {
            Ok(Finished {
                success: true,
                code: Some(0),
                stdout,
                stderr: String::new(),
            })
        };
        if github.outage > 0 {
            github.outage -= 1;
            return Ok(Finished {
                code: Some(1),
                stderr: "error connecting to api.github.test".to_owned(),
                ..Finished::default()
            });
        }
        if github.fail.is_some_and(|word| line.contains(word)) {
            github.fail = None;
            return Ok(Finished {
                code: Some(1),
                stderr: "HTTP 502".to_owned(),
                ..Finished::default()
            });
        }
        let url = |number| format!("https://github.test/acme/app/pull/{number}");
        match (args[0], args[1]) {
            ("pr", "list") => {
                assert_eq!(value("--repo="), "github.test/acme/app");
                if let Some(run) = github.at_list.take() {
                    run();
                }
                let pulls: Vec<_> = github
                    .pulls
                    .iter()
                    .rev()
                    .filter(|pull| pull.head == value("--head="))
                    .map(|pull| {
                        serde_json::json!({
                            "number": pull.number, "url": url(pull.number),
                            "state": pull.state, "headRefName": pull.head,
                            "baseRefName": pull.base, "isCrossRepository": false,
                            "headRefOid": self.head(&pull.head), "isDraft": pull.draft,
                            "title": pull.title, "body": pull.body,
                        })
                    })
                    .collect();
                ok(serde_json::to_string(&pulls).unwrap())
            }
            ("pr", "create") => {
                assert_eq!(value("--repo="), "github.test/acme/app");
                let number = github.pulls.len() as u64 + 1;
                github.pulls.push(FakePull {
                    number,
                    state: "OPEN",
                    base: value("--base=").to_owned(),
                    head: value("--head=").to_owned(),
                    title: value("--title=").to_owned(),
                    body: std::fs::read_to_string(value("--body-file=")).unwrap(),
                    draft: args.contains(&"--draft"),
                });
                if std::mem::take(&mut github.lose_create) {
                    return Err(PullRequestError::Timeout {
                        command: line,
                        secs: 60,
                    });
                }
                ok(format!("{}\n", url(number)))
            }
            ("api", "--method=PATCH") => {
                assert_eq!(value("--hostname="), "github.test");
                let number: u64 = value("repos/acme/app/pulls/").parse().unwrap();
                let text = std::fs::read_to_string(value("--input=")).unwrap();
                let new: serde_json::Value = serde_json::from_str(&text).unwrap();
                let pull = github.pulls.iter_mut().find(|p| p.number == number);
                let pull = pull.unwrap();
                pull.title = new["title"].as_str().unwrap().to_owned();
                pull.body = new["body"].as_str().unwrap().to_owned();
                ok(String::new())
            }
            ("api", "graphql") => {
                assert_eq!(value("--hostname="), "github.test");
                assert_eq!((value("owner="), value("name=")), ("acme", "app"));
                if let Some(run) = github.at_checks.take() {
                    run();
                }
                let commit = value("oid=");
                let is_head = |branch: &str| self.head(branch) == commit;
                let has_run = match github.workflow.trigger {
                    Trigger::Never => false,
                    Trigger::Push => true,
                    Trigger::PullRequest => {
                        let known = github.workflow.runs.iter().any(|(own, _)| own == commit);
                        let mut open = github.pulls.iter().filter(|pull| pull.state == "OPEN");
                        known || open.any(|pull| is_head(&pull.head))
                    }
                };
                let look = match has_run {
                    true => github.workflow.look(commit),
                    false => Look::new(),
                };
                assert!(value("query=").contains("checkSuite{id app{databaseId}"));
                ok(answer(commit, &look, &github.workflow.apps).to_string())
            }
            ("api", _) => {
                assert_eq!(value("--hostname="), "github.test");
                let path = value("repos/acme/app/");
                let names = &github.workflow.required;
                let answer = if path.starts_with("branches/") {
                    // One part of the names is in the protection, the other in a ruleset.
                    let contexts = &names[..names.len().min(1)];
                    let protected = serde_json::json!({"contexts": contexts});
                    let protected = github.workflow.protection.clone().unwrap_or(protected);
                    serde_json::json!({"protection": {
                        "required_status_checks": protected,
                    }})
                } else {
                    assert!(path.starts_with("rules/branches/"), "{path}");
                    let rest = names.iter().skip(1);
                    let checks: Vec<_> = rest.map(|n| serde_json::json!({"context": n})).collect();
                    let checks = github.workflow.ruleset.clone().unwrap_or(checks.into());
                    serde_json::json!([
                        {"type": "deletion"},
                        {"type": "required_status_checks",
                         "parameters": {"required_status_checks": checks}},
                    ])
                };
                ok(answer.to_string())
            }
            ("run", "view") => {
                assert_eq!(value("--repo="), "github.test/acme/app");
                let job = value("--job=");
                ok(format!(
                    "job\tcargo test\t2026-12-31T10:00:00.1234567Z \u{1b}[31mtest rows_{job} ... \
                     FAILED\u{1b}[0m\n"
                ))
            }
            ("pr", "ready") => {
                assert_eq!(value("--repo="), "github.test/acme/app");
                let number: u64 = args[2].parse().unwrap();
                let pull = github.pulls.iter_mut().find(|p| p.number == number);
                pull.unwrap().draft = false;
                ok(String::new())
            }
            _ => panic!("unexpected call: {line}"),
        }
    }
}

impl Runner for Fake {
    async fn run(&self, call: &Call) -> std::result::Result<Finished, PullRequestError> {
        match call.program {
            Program::Gh => self.gh(call),
            _ => {
                let output = std::process::Command::new("git")
                    .args(&call.args)
                    .current_dir(&call.dir)
                    .env("GIT_SSH_COMMAND", &self.ssh)
                    .env("GIT_SSH_VARIANT", "ssh")
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .env_remove("GIT_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .output()
                    .unwrap();
                Ok(Finished {
                    success: output.status.success(),
                    code: output.status.code(),
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                })
            }
        }
    }
}
