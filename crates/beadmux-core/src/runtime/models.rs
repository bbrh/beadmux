//! The list of the models that an agent can use (`[models]`, ARCHITECTURE
//! 8.1), for the start window.
//!
//! The command runs in the data directory of `bdm` and not in the project.
//! Thus the files of a repository, for example its `opencode.json`, cannot
//! change the list, and no plugin of the repository runs before a start.

use std::io;
use std::path::Path;
use std::time::Duration;

use super::Runtime;
use super::agent_cli::agent_output;
use crate::agent::def::{AgentRegistry, ModelsDef};
use crate::agent::models::ModelEntry;
use crate::config::Config;
use crate::paths::Paths;

/// The time limit of one model list command.
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);

/// Why there is no model list. The text never has the output of the command,
/// because the output can have the data of the account.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelListError {
    /// No definition, or a definition without a `[models]` table.
    #[error("the agent {0:?} has no model list")]
    NotSupported(String),
    /// The command did not start, for example because the CLI is missing.
    #[error("cannot run {command}: {reason}")]
    Run {
        /// The agent program.
        command: String,
        /// What is wrong.
        reason: String,
    },
    /// The command did not end in the time limit.
    #[error("no result in {}s", .0.as_secs())]
    Timeout(Duration),
    /// The command failed with this exit code. `None`: a signal stopped it.
    #[error("{}", exit_text(*.0))]
    Failed(Option<i32>),
    /// The output has no model that `bdm` can read.
    #[error("unknown output")]
    UnknownOutput,
}

fn exit_text(code: Option<i32>) -> String {
    match code {
        Some(code) => format!("exit status {code}"),
        None => "stopped by a signal".to_owned(),
    }
}

impl Runtime {
    /// Asks the CLI of the agent `agent` for its models. The call takes a
    /// second or more, and it does not use the state lock.
    pub async fn list_models(
        &self,
        agent: &str,
    ) -> std::result::Result<Vec<ModelEntry>, ModelListError> {
        let inner = &self.inner;
        agent_models(&inner.agents, &inner.config, &inner.paths, agent).await
    }
}

/// [`Runtime::list_models`] without a runtime, so also without tmux.
pub async fn agent_models(
    agents: &AgentRegistry,
    config: &Config,
    paths: &Paths,
    agent: &str,
) -> std::result::Result<Vec<ModelEntry>, ModelListError> {
    let def = agents.get(agent);
    let Some((def, models)) = def.and_then(|def| Some((def, def.models.as_ref()?))) else {
        return Err(ModelListError::NotSupported(agent.to_owned()));
    };
    let config = config.agent_config(agent);
    let command = config.command.as_ref().unwrap_or(&def.command);
    let listed = list_models(command, models, paths.data_dir(), MODELS_TIMEOUT).await;
    match &listed {
        Ok(models) => tracing::debug!(agent, count = models.len(), "model list"),
        Err(err) => tracing::warn!(agent, %err, "no model list"),
    }
    listed
}

/// Runs the model list command of `def` in `dir`.
async fn list_models(
    command: &str,
    def: &ModelsDef,
    dir: &Path,
    limit: Duration,
) -> std::result::Result<Vec<ModelEntry>, ModelListError> {
    let failed = |err: io::Error| match err.kind() {
        io::ErrorKind::TimedOut => ModelListError::Timeout(limit),
        _ => ModelListError::Run {
            command: command.to_owned(),
            reason: err.to_string(),
        },
    };
    // The directory is missing before the first session.
    tokio::fs::create_dir_all(dir).await.map_err(failed)?;
    let output = agent_output(command, &def.args, dir, def.stdin.as_deref(), limit)
        .await
        .map_err(failed)?;
    if !output.status.success() {
        return Err(ModelListError::Failed(output.status.code()));
    }
    let models = def.format.parse(&String::from_utf8_lossy(&output.stdout));
    if models.is_empty() {
        return Err(ModelListError::UnknownOutput);
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Instant;

    use super::*;
    use crate::agent::models::ModelFormat;

    /// Runs a fake agent CLI with the shell script `script`.
    async fn list(
        script: &str,
        stdin: Option<&str>,
        limit: Duration,
    ) -> std::result::Result<Vec<String>, String> {
        let dir = tempfile::tempdir().unwrap();
        let command = dir.path().join("agent");
        std::fs::write(&command, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
        let command = command.to_str().unwrap();
        let def = ModelsDef {
            args: vec!["debug".to_owned(), "models".to_owned()],
            stdin: stdin.map(str::to_owned),
            format: ModelFormat::Lines,
        };
        // The directory does not exist before the first session.
        let data = dir.path().join("data");
        match list_models(command, &def, &data, limit).await {
            Ok(models) => Ok(models.into_iter().map(|model| model.value).collect()),
            Err(err) => Err(err.to_string()),
        }
    }

    const LIMIT: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn the_command_gets_its_arguments_and_its_input_in_the_data_directory() {
        let script = "echo \"$1/$2\"; basename \"$PWD\"; cat";
        let expected = |input: &[&str]| -> Vec<String> {
            let first = ["debug/models", "data"];
            first.iter().chain(input).map(|s| (*s).to_owned()).collect()
        };
        assert_eq!(list(script, None, LIMIT).await, Ok(expected(&[])));
        assert_eq!(
            list(script, Some("from-stdin\n"), LIMIT).await,
            Ok(expected(&["from-stdin"]))
        );
        // A command that does not read its input is not an error.
        assert_eq!(
            list("echo a/one", Some("text\n"), LIMIT).await,
            Ok(vec!["a/one".to_owned()])
        );
    }

    #[tokio::test]
    async fn an_error_does_not_show_the_output_of_the_command() {
        let script = "echo dev@example.com; echo dev@example.com >&2; exit 3";
        assert_eq!(
            list(script, None, LIMIT).await,
            Err("exit status 3".to_owned())
        );
        let script = "echo 'account dev@example.com'";
        assert_eq!(
            list(script, None, LIMIT).await,
            Err("unknown output".to_owned())
        );
    }

    #[tokio::test]
    async fn a_missing_cli_and_the_time_limit_give_an_error() {
        let start = Instant::now();
        assert_eq!(
            list("exec sleep 60", None, Duration::from_secs(1)).await,
            Err("no result in 1s".to_owned())
        );
        assert!(start.elapsed() < Duration::from_secs(30));

        let dir = tempfile::tempdir().unwrap();
        let def = ModelsDef {
            args: vec!["models".to_owned()],
            stdin: None,
            format: ModelFormat::Lines,
        };
        let missing = list_models("/nonexistent/agent", &def, dir.path(), LIMIT).await;
        assert!(
            matches!(&missing, Err(ModelListError::Run { command, .. })
                if command == "/nonexistent/agent"),
            "{missing:?}"
        );
    }
}
