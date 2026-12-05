//! The plan file of `bdm agent-exec` (ARCHITECTURE 8.13).
//!
//! The tmux server has the environment of the process that started it, so
//! the API keys and tokens of the shell of the operator reach each agent. A
//! sandboxed bead agent session therefore does not run the agent directly.
//! The tmux pane runs `bdm agent-exec --plan <file>`. The command removes
//! all environment variables except [`BASE_ENV`], the `LC_*` variables, the
//! names of the setting `agent.sandbox_env` and the names of `sandbox.env` of
//! the agent definition, adds the variables of the launch plan, and runs the
//! argv of the plan with `exec`, without a shell.
//!
//! `bdm` writes the plan file next to the settings file of the session. The
//! bead text is only in this file and in the argv elements, never in a
//! shell string.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::is_env_name;
use crate::error::{CoreError, Result};
use crate::fsutil::atomic_write;

/// The environment variables that a sandboxed agent always gets from the
/// environment of `bdm agent-exec`, next to the `LC_*` variables.
pub const BASE_ENV: [&str; 10] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "COLORTERM",
    "LANG",
    "TMPDIR",
    "TZ",
];

/// The largest plan file that `bdm agent-exec` reads.
const MAX_PLAN_BYTES: u64 = 4 << 20;

/// What `bdm agent-exec` runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecPlan {
    /// The agent program and its arguments.
    pub argv: Vec<String>,
    /// The variables of the launch plan, for example `BDM_SESSION`.
    pub env: Vec<(String, String)>,
    /// The extra names that come from the environment of `bdm agent-exec`
    /// (setting `agent.sandbox_env`, and `sandbox.env` of the agent
    /// definition).
    pub pass: Vec<String>,
}

impl ExecPlan {
    /// Reads and checks a plan file.
    pub fn read(path: &Path) -> Result<Self> {
        use std::io::Read as _;
        let invalid = |reason: String| CoreError::InvalidExecPlan {
            path: path.to_path_buf(),
            reason,
        };
        let file = std::fs::File::open(path).map_err(|err| invalid(err.to_string()))?;
        let mut bytes = Vec::new();
        file.take(MAX_PLAN_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| invalid(err.to_string()))?;
        if bytes.len() as u64 > MAX_PLAN_BYTES {
            return Err(invalid(format!(
                "the file is larger than {MAX_PLAN_BYTES} bytes"
            )));
        }
        let plan: Self = serde_json::from_slice(&bytes).map_err(|err| invalid(err.to_string()))?;
        plan.check().map_err(invalid)?;
        Ok(plan)
    }

    /// Writes the plan file atomically. It creates the parent directories.
    pub fn write(&self, path: &Path) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|source| CoreError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        bytes.push(b'\n');
        atomic_write(path, &bytes)
    }

    fn check(&self) -> std::result::Result<(), String> {
        match self.argv.first() {
            None => return Err("argv is empty".to_owned()),
            Some(program) if program.is_empty() => return Err("the program is empty".to_owned()),
            Some(_) => {}
        }
        let names = self.env.iter().map(|(name, _)| name).chain(&self.pass);
        if let Some(bad) = names.into_iter().find(|name| !is_env_name(name)) {
            return Err(format!("{bad:?} is not an environment variable name"));
        }
        Ok(())
    }

    /// The environment of the agent: the variables of `current` that
    /// [`passes`] keeps, then the variables of the plan, which win.
    pub fn environment<I>(&self, current: I) -> Vec<(OsString, OsString)>
    where
        I: IntoIterator<Item = (OsString, OsString)>,
    {
        let mut out: Vec<(OsString, OsString)> = current
            .into_iter()
            .filter(|(name, _)| passes(name, &self.pass))
            .filter(|(name, _)| !self.env.iter().any(|(own, _)| OsStr::new(own) == name))
            .collect();
        out.extend(
            self.env
                .iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        );
        out
    }
}

/// True when a sandboxed agent gets the variable `name` from the
/// environment of `bdm agent-exec`: a name of [`BASE_ENV`], an `LC_*` name
/// or a name of `pass`.
pub fn passes(name: &OsStr, pass: &[String]) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    BASE_ENV.contains(&name)
        || name.strip_prefix("LC_").is_some_and(is_env_name)
        || pass.iter().any(|extra| extra == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> ExecPlan {
        ExecPlan {
            argv: vec!["claude".to_owned(), "a b; $(x)".to_owned()],
            env: vec![
                ("BDM_SESSION".to_owned(), "bdm-x_1".to_owned()),
                ("BEADS_DIR".to_owned(), "/repo/.beads".to_owned()),
            ],
            pass: vec!["ANTHROPIC_API_KEY".to_owned()],
        }
    }

    fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn the_environment_keeps_only_the_allowlist_and_the_plan() {
        let current = os(&[
            ("PATH", "/bin"),
            ("HOME", "/home/u"),
            ("LC_ALL", "C"),
            ("LC_", "x"),
            ("GITHUB_TOKEN", "secret"),
            ("AWS_SECRET_ACCESS_KEY", "secret"),
            ("ANTHROPIC_API_KEY", "key"),
            ("BEADS_DIR", "/other/.beads"),
            ("TMUX", "/tmp/tmux-501/bdm,1,0"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
        ]);
        let env = plan().environment(current);
        assert_eq!(
            env,
            os(&[
                ("PATH", "/bin"),
                ("HOME", "/home/u"),
                ("LC_ALL", "C"),
                ("ANTHROPIC_API_KEY", "key"),
                ("BDM_SESSION", "bdm-x_1"),
                ("BEADS_DIR", "/repo/.beads"),
            ])
        );
    }

    #[test]
    fn a_plan_file_round_trips_and_bad_plans_fail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions/x/plan.json");
        plan().write(&path).unwrap();
        assert_eq!(ExecPlan::read(&path).unwrap(), plan());

        let bad = [
            r#"{"argv": [], "env": [], "pass": []}"#,
            r#"{"argv": [""], "env": [], "pass": []}"#,
            r#"{"argv": ["a"], "env": [["A=B", "c"]], "pass": []}"#,
            r#"{"argv": ["a"], "env": [], "pass": ["1X"]}"#,
            r#"{"argv": ["a"], "env": [], "pass": [], "more": 1}"#,
            "not json",
        ];
        for text in bad {
            std::fs::write(&path, text).unwrap();
            assert!(
                matches!(
                    ExecPlan::read(&path),
                    Err(CoreError::InvalidExecPlan { .. })
                ),
                "{text}"
            );
        }
        assert!(ExecPlan::read(&dir.path().join("missing.json")).is_err());
    }
}
