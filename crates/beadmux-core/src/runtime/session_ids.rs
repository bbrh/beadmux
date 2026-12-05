//! The search for the agent session id of an agent that selects its own id
//! (`session_list_args`, ARCHITECTURE 8.1), for example OpenCode.
//!
//! The search loop runs `<command> <session_list_args>` in the working
//! directory of each live session that has no agent session id. The first
//! search comes 2 seconds after the loop sees the session. After each
//! search without a result, the wait doubles, up to 30 seconds. The loop
//! puts a found id into the record and into the tmux option
//! `@bdm_agent_session`, then stops the search for the session. The oldest
//! session searches first, so two sessions in one directory get their agent
//! sessions in the order of their starts.
//!
//! A resume of a session without an agent session id searches one more
//! time, with the end of the run as the upper limit. This covers a session
//! that exited before the loop found its id, and a session that no TUI
//! monitored.
//!
//! The search runs without the state lock, because the agent can take a
//! second or more to list its sessions.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::process::Command;
use tokio::time::{Instant, MissedTickBehavior};

use super::{OPTION_AGENT_SESSION, Runtime};
use crate::Result;
use crate::agent::session_list::{SessionQuery, parse_session_list, select_session};
use crate::fsutil::blocking;
use crate::paths::canonical_path;
use crate::session::model::AgentSession;

/// The wait before the first search for a session.
const FIRST_DELAY: Duration = Duration::from_secs(2);
/// The longest wait between two searches for one session.
const MAX_DELAY: Duration = Duration::from_secs(30);
/// The time between two passes of the loop.
const LOOP_INTERVAL: Duration = Duration::from_secs(1);
/// The time limit of one session list command.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// A session of the loop: its name and the time of its first start, so a
/// new session with the same name starts a new search.
type SearchKey = (String, DateTime<Utc>);

/// The next search for one session.
struct Due {
    at: Instant,
    delay: Duration,
}

impl Runtime {
    /// The search loop. It runs until the task is aborted.
    pub(super) async fn session_id_loop(self) {
        let mut due = HashMap::new();
        let mut timer = tokio::time::interval(LOOP_INTERVAL);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            timer.tick().await;
            self.search_session_ids(&mut due).await;
        }
    }

    /// Runs the searches that are due.
    async fn search_session_ids(&self, due: &mut HashMap<SearchKey, Due>) {
        let mut targets: Vec<AgentSession> = self
            .current()
            .iter()
            .filter(|view| view.is_live() && self.needs_session_id(&view.session))
            .map(|view| view.session.clone())
            .collect();
        due.retain(|(name, created_at), _| {
            targets
                .iter()
                .any(|t| &t.name == name && t.created_at == *created_at)
        });
        targets.sort_by_key(|session| session.created_at);
        let now = Instant::now();
        for session in targets {
            let key = (session.name.clone(), session.created_at);
            let next = due.entry(key.clone()).or_insert(Due {
                at: now + FIRST_DELAY,
                delay: FIRST_DELAY,
            });
            if next.at > now {
                continue;
            }
            next.delay = (next.delay * 2).min(MAX_DELAY);
            next.at = now + next.delay;
            let id = match self.find_session_id(&session, None).await {
                Ok(Some(id)) => id,
                Ok(None) => continue,
                Err(reason) => {
                    tracing::debug!(session = %session.name, %reason, "no agent session id");
                    continue;
                }
            };
            match self.save_session_id(&session, &id).await {
                Ok(true) => {
                    due.remove(&key);
                    // A second `bdm` process reads the option when it adopts
                    // the session.
                    let set = self
                        .inner
                        .tmux
                        .set_option(&session.name, OPTION_AGENT_SESSION, &id)
                        .await;
                    if let Err(err) = set {
                        tracing::debug!(session = %session.name, %err, "cannot set the option");
                    }
                    if let Err(err) = self.refresh().await {
                        tracing::warn!(%err, "monitor tick failed");
                    }
                }
                Ok(false) => {}
                Err(err) => tracing::warn!(session = %session.name, %err, "cannot save the id"),
            }
        }
    }

    /// True when the agent of the session selects its own session id, and
    /// the record does not have it yet.
    pub(super) fn needs_session_id(&self, session: &AgentSession) -> bool {
        session.agent_session_id.is_none()
            && self
                .inner
                .agents
                .get(&session.agent)
                .is_some_and(|def| def.launch.finds_session_id())
    }

    /// Lists the sessions of the agent and selects the session of `session`
    /// (see [`select_session`]). `before` is the end of the run, when it
    /// ended. The error is a text for the log or for the user.
    pub(super) async fn find_session_id(
        &self,
        session: &AgentSession,
        before: Option<DateTime<Utc>>,
    ) -> std::result::Result<Option<String>, String> {
        let inner = &self.inner;
        let def = inner
            .agents
            .get(&session.agent)
            .ok_or_else(|| format!("unknown agent {:?}", session.agent))?;
        let command = inner
            .config
            .agent_config(&session.agent)
            .command
            .unwrap_or_else(|| def.command.clone());
        let stdout =
            run_session_list(&command, &def.launch.session_list_args, &session.workdir).await?;
        let listed = parse_session_list(&stdout)
            .map_err(|err| format!("the session list is not valid JSON: {err}"))?;
        let records = inner.store.load_async().await.map_err(|e| e.to_string())?;
        let claimed: HashSet<String> = records
            .into_iter()
            .filter_map(|record| record.agent_session_id)
            .collect();
        let (workdir, after) = (session.workdir.clone(), session.run_started_at());
        blocking(move || {
            let workdir = canonical_path(&workdir);
            let query = SessionQuery {
                workdir: &workdir,
                after,
                before,
                claimed: &claimed,
            };
            Ok(select_session(&listed, &query, canonical_path).map(|s| s.id.clone()))
        })
        .await
        .map_err(|err| err.to_string())
    }

    /// Puts the id into the record of the session. Returns false when the
    /// record is gone, has an id already, or another record has this id.
    pub(super) async fn save_session_id(&self, session: &AgentSession, id: &str) -> Result<bool> {
        let (name, created_at, id) = (session.name.clone(), session.created_at, id.to_owned());
        let saved = self
            .inner
            .store
            .update_async(move |records| {
                if records
                    .iter()
                    .any(|r| r.agent_session_id.as_deref() == Some(id.as_str()))
                {
                    return None;
                }
                let record = records
                    .iter_mut()
                    .find(|r| r.name == name && r.created_at == created_at)?;
                if record.agent_session_id.is_some() {
                    return None;
                }
                record.agent_session_id = Some(id.clone());
                Some(id)
            })
            .await?;
        if let Some(id) = &saved {
            tracing::info!(session = %session.name, id, "agent session id found");
        }
        Ok(saved.is_some())
    }
}

/// Runs `<command> <args>` in `dir` and returns its stdout.
async fn run_session_list(
    command: &str,
    args: &[String],
    dir: &Path,
) -> std::result::Result<String, String> {
    let shown = || format!("{command} {}", args.join(" "));
    let mut child = Command::new(command);
    child
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(LIST_TIMEOUT, child.output()).await {
        Err(_) => {
            let secs = LIST_TIMEOUT.as_secs();
            return Err(format!("{}: no result in {secs}s", shown()));
        }
        Ok(Err(err)) => return Err(format!("{}: {err}", shown())),
        Ok(Ok(output)) => output,
    };
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty());
    let message = match last {
        Some(line) => line.to_owned(),
        None => format!("exit status {:?}", output.status.code()),
    };
    Err(format!("{}: {message}", shown()))
}
