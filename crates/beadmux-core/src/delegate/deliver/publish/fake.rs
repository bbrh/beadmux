//! A fake `gh`, and git with a local remote behind a fake `ssh` program. Nothing
//! here uses the network.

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

#[derive(Default)]
pub struct GitHub {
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
