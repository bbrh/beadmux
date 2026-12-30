//! Hook records and the `bdm hook` entry point (ARCHITECTURE 8.5).
//!
//! The agent starts `bdm hook` for each hook event. The command line carries
//! the status (see [`HookArgs`]), and the hook input JSON comes on stdin.
//! [`run_hook`] writes `<data>/hooks/<session>.json` atomically. It does not
//! load the configuration, connect to tmux or run `bd`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::agent::def::AgentDef;
use crate::error::{CoreError, Result};
use crate::fsutil::{atomic_write, is_temp_name, read_optional, remove_optional};
use crate::paths::Paths;
use crate::session::model::{AgentStatus, is_valid_session_name};
use crate::worktree::resolve_path;

/// The environment variable that holds the tmux session name of the agent.
pub const SESSION_ENV: &str = "BDM_SESSION";

/// The agent status that a hook gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookStatus {
    /// The agent works on a turn.
    Running,
    /// The agent waits for the operator.
    Waiting,
    /// The agent finished its turn.
    Idle,
    /// The agent session ended.
    Exited,
}

impl HookStatus {
    /// The lowercase name, as in the hook record and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Exited => "exited",
        }
    }

    /// The agent status for this hook status.
    pub fn to_agent_status(self) -> AgentStatus {
        match self {
            Self::Running => AgentStatus::Running,
            Self::Waiting => AgentStatus::Waiting,
            Self::Idle => AgentStatus::Idle,
            Self::Exited => AgentStatus::Exited { code: None },
        }
    }
}

impl FromStr for HookStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "running" => Ok(Self::Running),
            "waiting" => Ok(Self::Waiting),
            "idle" => Ok(Self::Idle),
            "exited" => Ok(Self::Exited),
            other => Err(format!("unknown hook status {other:?}")),
        }
    }
}

/// The last hook event of one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRecord {
    /// The status that the hook gave.
    pub status: HookStatus,
    /// The hook event name, for example `Notification`.
    pub event: String,
    /// The time of the write.
    pub at: DateTime<Utc>,
    /// The `session_id` from the hook input, when the input had one.
    #[serde(default)]
    pub agent_session_id: Option<String>,
    /// The turn ended, but work in the background or a scheduled prompt can
    /// wake the agent (`background_tasks` and `session_crons` of a `Stop`
    /// event). The agent is not finished ([`crate::slots`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
}

impl HookRecord {
    /// Writes the record atomically (a temporary file in the same directory,
    /// then a rename).
    pub fn write(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec(self).map_err(|source| CoreError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        atomic_write(path, &bytes)
    }

    /// Reads a record. A missing file gives `None`.
    pub fn read(path: &Path) -> Result<Option<Self>> {
        let Some(bytes) = read_optional(path)? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|source| CoreError::Json {
                path: path.to_path_buf(),
                source,
            })
    }

    /// Deletes a record. A missing file is not an error.
    pub fn delete(path: &Path) -> Result<()> {
        remove_optional(path)
    }
}

/// Reads the hook record of a session. A missing file gives `None`.
pub fn read_hook_record(paths: &Paths, session: &str) -> Result<Option<HookRecord>> {
    HookRecord::read(&paths.hook_record_file(session))
}

/// Deletes the hook record of a session. A missing file is not an error.
pub fn delete_hook_record(paths: &Paths, session: &str) -> Result<()> {
    HookRecord::delete(&paths.hook_record_file(session))
}

/// Returns the session name of a hook record path, for file watchers.
/// Temporary files and other files give `None`.
pub fn session_of_record_path(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if is_temp_name(name) {
        return None;
    }
    let session = name.strip_suffix(".json")?;
    is_valid_session_name(session).then(|| session.to_string())
}

/// The command line of `bdm hook`:
///
/// ```text
/// bdm hook [--event <name>] [--status running|waiting|idle|exited] [--waiting-tool <tool>]...
/// ```
///
/// With `--status`, the hook writes that status, or `waiting` when the
/// `tool_name` of the input is one of the `--waiting-tool` values. Without
/// `--status`, the built-in Claude Code mapping applies.
///
/// In a locked project session, the hooks for the tool calls also have
/// `[--edit-tool <tool>]... --locked-root <path> [--writable <path>]...`
/// ([`hook_answer`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookArgs {
    /// The hook event name. Without it, `hook_event_name` from stdin applies.
    pub event: Option<String>,
    /// The status to write.
    pub status: Option<HookStatus>,
    /// Tools that give `waiting` instead of `status`.
    pub waiting_tools: Vec<String>,
    /// The tools that change a file.
    pub edit_tools: Vec<String>,
    /// The read-only project root of a locked project session.
    pub locked_root: Option<String>,
    /// The paths below `locked_root` that stay writable.
    pub writable: Vec<String>,
}

impl HookArgs {
    /// The arguments after `hook`, in the form that [`HookArgs::parse`] reads.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(event) = &self.event {
            args.extend(["--event".to_string(), event.clone()]);
        }
        if let Some(status) = self.status {
            args.extend(["--status".to_string(), status.as_str().to_string()]);
        }
        for tool in &self.waiting_tools {
            args.extend(["--waiting-tool".to_string(), tool.clone()]);
        }
        for tool in &self.edit_tools {
            args.extend(["--edit-tool".to_string(), tool.clone()]);
        }
        if let Some(root) = &self.locked_root {
            args.extend(["--locked-root".to_string(), root.clone()]);
        }
        for path in &self.writable {
            args.extend(["--writable".to_string(), path.clone()]);
        }
        args
    }

    /// Reads the arguments after `hook`. The parser is tolerant: it ignores
    /// unknown arguments and bad values, because a hook must never fail.
    pub fn parse<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut out = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let arg = arg.as_ref();
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
                _ => (arg, None),
            };
            if !matches!(
                flag,
                "--event"
                    | "--status"
                    | "--waiting-tool"
                    | "--edit-tool"
                    | "--locked-root"
                    | "--writable"
            ) {
                continue;
            }
            let Some(value) = inline.or_else(|| args.next().map(|v| v.as_ref().to_string())) else {
                break;
            };
            match flag {
                "--event" => out.event = Some(value),
                "--status" => out.status = value.parse().ok(),
                "--edit-tool" => out.edit_tools.push(value),
                "--locked-root" => out.locked_root = Some(value),
                "--writable" => out.writable.push(value),
                _ => out.waiting_tools.push(value),
            }
        }
        out
    }
}

/// The fields of the hook input JSON that `bdm hook` uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookInput {
    /// `hook_event_name`.
    pub hook_event_name: Option<String>,
    /// `session_id`: the agent session id.
    pub session_id: Option<String>,
    /// `tool_name`, for tool events.
    pub tool_name: Option<String>,
    /// `notification_type`, for `Notification` events.
    pub notification_type: Option<String>,
    /// `background_tasks` or `session_crons` has an entry. `None`: the event
    /// has neither field.
    pub background: Option<bool>,
}

impl HookInput {
    /// Parses the hook input. Bad JSON or a field of the wrong type gives
    /// empty fields, not an error.
    pub fn parse(bytes: &[u8]) -> Self {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            hook_event_name: Option<serde_json::Value>,
            #[serde(default)]
            session_id: Option<serde_json::Value>,
            #[serde(default)]
            tool_name: Option<serde_json::Value>,
            #[serde(default)]
            notification_type: Option<serde_json::Value>,
            #[serde(default)]
            background_tasks: Option<serde_json::Value>,
            #[serde(default)]
            session_crons: Option<serde_json::Value>,
        }
        let has_entry = |v: &serde_json::Value| v.as_array().is_some_and(|list| !list.is_empty());
        let text = |v: Option<serde_json::Value>| match v {
            Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s),
            _ => None,
        };
        match serde_json::from_slice::<Raw>(bytes) {
            Ok(raw) => Self {
                hook_event_name: text(raw.hook_event_name),
                session_id: text(raw.session_id),
                tool_name: text(raw.tool_name),
                notification_type: text(raw.notification_type),
                background: [raw.background_tasks, raw.session_crons]
                    .iter()
                    .flatten()
                    .map(has_entry)
                    .reduce(|a, b| a || b),
            },
            Err(_) => Self::default(),
        }
    }
}

/// The result of [`run_hook`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// The hook wrote a record.
    Written {
        /// The record file.
        path: PathBuf,
        /// The record.
        record: HookRecord,
    },
    /// The hook did nothing.
    Skipped(SkipReason),
}

/// Why [`run_hook`] did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkipReason {
    /// `BDM_SESSION` is not set: the agent does not run under `bdm`.
    NoSession,
    /// `BDM_SESSION` is not a valid session name.
    InvalidSession,
    /// No status applies to the event.
    NoStatus,
}

/// The entry point of `bdm hook`. `env` is the environment lookup. The
/// binary must exit with code 0 for all results, also for an error.
pub fn run_hook(
    args: &HookArgs,
    stdin: &[u8],
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Result<HookOutcome> {
    run_hook_at(args, stdin, env, Utc::now())
}

/// The answer of a hook to the agent, in the output format of Claude Code.
/// Only a hook of a locked project session (ARCHITECTURE 8.29) has one:
///
/// - Before a call of an edit tool for a read-only path: a refusal.
/// - After a tool call that failed because of a read-only path: a note.
///
/// The outer sandbox makes the limit. The answer only tells the agent what
/// to do.
pub fn hook_answer(args: &HookArgs, stdin: &[u8]) -> Option<String> {
    let root = args.locked_root.as_deref()?;
    let input: serde_json::Value = serde_json::from_slice(stdin).ok()?;
    let field = |key: &str| input[key].as_str();
    let event = args.event.as_deref().or_else(|| field("hook_event_name"))?;
    let advice = "For work that changes files, create or select a bead and run \
                  `bdm start <bead id>`. For a direct change in the project root, ask the \
                  operator to unlock this session (key U in bdm). A helper session gives the \
                  necessary change in its result.";
    let output = match event {
        "PreToolUse" => {
            let tool = field("tool_name")?;
            if !args.edit_tools.iter().any(|name| name == tool) {
                return None;
            }
            let given = ["file_path", "notebook_path"]
                .iter()
                .find_map(|key| input["tool_input"][key].as_str())?;
            let path = resolve_path(&Path::new(field("cwd").unwrap_or(root)).join(given));
            if !path.starts_with(root) || args.writable.iter().any(|dir| path.starts_with(dir)) {
                return None;
            }
            serde_json::json!({
                "hookEventName": event,
                "permissionDecision": "deny",
                "permissionDecisionReason": format!(
                    "This project session is locked: {} is read-only. {advice}",
                    path.display()
                ),
            })
        }
        "PostToolUseFailure" => {
            let error = field("error")?.to_lowercase();
            if !["read-only file system", "operation not permitted"]
                .iter()
                .any(|text| error.contains(text))
            {
                return None;
            }
            serde_json::json!({
                "hookEventName": event,
                "additionalContext": format!(
                    "This project session is locked: the files in {root} are read-only, except \
                     in .beads, .git and .bdm. If the command wrote there, do not try another \
                     way. {advice}"
                ),
            })
        }
        _ => return None,
    };
    Some(serde_json::json!({ "hookSpecificOutput": output }).to_string())
}

fn run_hook_at(
    args: &HookArgs,
    stdin: &[u8],
    env: &dyn Fn(&str) -> Option<OsString>,
    now: DateTime<Utc>,
) -> Result<HookOutcome> {
    let Some(session) = env(SESSION_ENV)
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
    else {
        return Ok(HookOutcome::Skipped(SkipReason::NoSession));
    };
    if !is_valid_session_name(&session) {
        return Ok(HookOutcome::Skipped(SkipReason::InvalidSession));
    }
    let input = HookInput::parse(stdin);
    let event = args
        .event
        .clone()
        .or_else(|| input.hook_event_name.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let status = match args.status {
        Some(status) => Some(match input.tool_name.as_deref() {
            Some(tool) if args.waiting_tools.iter().any(|t| t == tool) => HookStatus::Waiting,
            _ => status,
        }),
        None => AgentDef::builtin("claude")?.and_then(|def| def.hook_status_for(&event, &input)),
    };
    let Some(status) = status else {
        return Ok(HookOutcome::Skipped(SkipReason::NoStatus));
    };
    let paths = Paths::from_lookup(env)?;
    let path = paths.hook_record_file(&session);
    // The `idle_prompt` notification comes 60 seconds after `Stop` and does
    // not tell if work is open, so it keeps the value of `Stop`.
    let background = status == HookStatus::Idle
        && input.background.unwrap_or_else(|| {
            let old = HookRecord::read(&path).ok().flatten();
            event == "Notification"
                && old.is_some_and(|old| old.status == HookStatus::Idle && old.background)
        });
    let record = HookRecord {
        status,
        event,
        at: now,
        agent_session_id: input.session_id,
        background,
    };
    record.write(&path)?;
    Ok(HookOutcome::Written { path, record })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{CONFIG_DIR_ENV, DATA_DIR_ENV};
    use chrono::TimeZone;
    use std::collections::HashMap;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/hooks");

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(FIXTURES).join(name)).unwrap()
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 10, 51, 0).unwrap()
    }

    struct Env {
        dir: tempfile::TempDir,
        vars: HashMap<String, OsString>,
    }

    impl Env {
        fn new(session: Option<&str>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut vars = HashMap::new();
            vars.insert(CONFIG_DIR_ENV.to_string(), dir.path().join("c").into());
            vars.insert(DATA_DIR_ENV.to_string(), dir.path().join("d").into());
            if let Some(session) = session {
                vars.insert(SESSION_ENV.to_string(), session.into());
            }
            Self { dir, vars }
        }

        fn run(&self, args: &HookArgs, stdin: &[u8]) -> HookOutcome {
            let lookup = |key: &str| self.vars.get(key).cloned();
            run_hook_at(args, stdin, &lookup, now()).unwrap()
        }

        fn record_path(&self, session: &str) -> PathBuf {
            self.dir
                .path()
                .join("d/hooks")
                .join(format!("{session}.json"))
        }
    }

    fn args(event: &str, status: HookStatus, waiting: &[&str]) -> HookArgs {
        HookArgs {
            event: Some(event.to_string()),
            status: Some(status),
            waiting_tools: waiting.iter().map(|t| t.to_string()).collect(),
            ..HookArgs::default()
        }
    }

    #[test]
    fn hook_input_fixtures_parse() {
        let input = HookInput::parse(&fixture("pre_tool_use_bash.json"));
        assert_eq!(input.hook_event_name.as_deref(), Some("PreToolUse"));
        assert_eq!(input.tool_name.as_deref(), Some("Bash"));
        assert_eq!(
            input.session_id.as_deref(),
            Some("5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10")
        );
        let input = HookInput::parse(&fixture("notification_permission.json"));
        assert_eq!(
            input.notification_type.as_deref(),
            Some("permission_prompt")
        );
        let input = HookInput::parse(&fixture("bad_types.json"));
        assert_eq!(input.session_id, None);
        assert_eq!(input.hook_event_name.as_deref(), Some("Stop"));
        assert_eq!(HookInput::parse(b"not json"), HookInput::default());
    }

    #[test]
    fn builtin_mapping_of_hook_input_fixtures() {
        let def = AgentDef::builtin("claude").unwrap().unwrap();
        let cases = [
            ("user_prompt_submit.json", HookStatus::Running),
            ("pre_tool_use_bash.json", HookStatus::Running),
            ("pre_tool_use_ask_user_question.json", HookStatus::Waiting),
            ("notification_permission.json", HookStatus::Waiting),
            ("notification_idle.json", HookStatus::Idle),
            ("stop.json", HookStatus::Idle),
        ];
        for (name, expected) in cases {
            let input = HookInput::parse(&fixture(name));
            let event = input.hook_event_name.clone().unwrap();
            assert_eq!(
                def.hook_status_for(&event, &input),
                Some(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn missing_session_does_nothing() {
        let env = Env::new(None);
        let out = env.run(&args("Stop", HookStatus::Idle, &[]), b"{}");
        assert_eq!(out, HookOutcome::Skipped(SkipReason::NoSession));
        assert!(!env.dir.path().join("d/hooks").exists());
        let env = Env::new(Some("../escape"));
        let out = env.run(&args("Stop", HookStatus::Idle, &[]), b"{}");
        assert_eq!(out, HookOutcome::Skipped(SkipReason::InvalidSession));
    }

    #[test]
    fn writes_the_status_from_the_args() {
        let env = Env::new(Some("bdm-x_1"));
        let out = env.run(
            &args("Notification", HookStatus::Waiting, &[]),
            &fixture("notification_permission.json"),
        );
        let HookOutcome::Written { path, record } = out else {
            panic!("no write");
        };
        assert_eq!(path, env.record_path("bdm-x_1"));
        assert_eq!(record.status, HookStatus::Waiting);
        assert_eq!(record.event, "Notification");
        assert_eq!(record.at, now());
        let stored = HookRecord::read(&path).unwrap().unwrap();
        assert_eq!(stored, record);
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "status": "waiting",
                "event": "Notification",
                "at": "2026-12-04T10:51:00Z",
                "agent_session_id": "5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10",
            })
        );
    }

    #[test]
    fn a_stop_with_open_work_keeps_its_mark_until_the_agent_works_again() {
        let env = Env::new(Some("bdm-x_1"));
        let background = |event: &str, status, stdin: &str| {
            let out = env.run(&args(event, status, &[]), stdin.as_bytes());
            let HookOutcome::Written { record, .. } = out else {
                panic!("no write");
            };
            record.background
        };
        let (idle, running) = (HookStatus::Idle, HookStatus::Running);
        let none = r#"{"background_tasks": [], "session_crons": []}"#;
        let task = r#"{"background_tasks": [{"id": "1", "type": "shell"}], "session_crons": []}"#;
        let cron = r#"{"background_tasks": [], "session_crons": [{"id": "1"}]}"#;
        assert!(!background("Stop", idle, none));
        assert!(!background("Notification", idle, "{}"));
        assert!(background("Stop", idle, task));
        assert!(background("Notification", idle, "{}"));
        assert!(!background("PreToolUse", running, "{}"));
        assert!(background("Stop", idle, cron));
        // Claude Code before 2.1.145 does not give the fields.
        assert!(!background("Stop", idle, "{}"));
    }

    #[test]
    fn waiting_tool_changes_the_status() {
        let env = Env::new(Some("bdm-x_1"));
        let hook = args("PreToolUse", HookStatus::Running, &["AskUserQuestion"]);
        let status = |stdin: &[u8]| match env.run(&hook, stdin) {
            HookOutcome::Written { record, .. } => record.status,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            status(&fixture("pre_tool_use_ask_user_question.json")),
            HookStatus::Waiting
        );
        assert_eq!(
            status(&fixture("pre_tool_use_bash.json")),
            HookStatus::Running
        );
    }

    #[test]
    fn bad_json_still_writes_the_status_from_the_args() {
        let env = Env::new(Some("bdm-x_1"));
        let out = env.run(
            &args("PreToolUse", HookStatus::Running, &["AskUserQuestion"]),
            b"{\"tool_name\": \"AskUserQ",
        );
        let HookOutcome::Written { record, .. } = out else {
            panic!("no write");
        };
        assert_eq!(record.status, HookStatus::Running);
        assert_eq!(record.agent_session_id, None);
    }

    #[test]
    fn without_status_the_builtin_mapping_applies() {
        let env = Env::new(Some("bdm-x_1"));
        let out = env.run(
            &HookArgs::default(),
            &fixture("pre_tool_use_ask_user_question.json"),
        );
        let HookOutcome::Written { record, .. } = out else {
            panic!("no write");
        };
        assert_eq!(record.status, HookStatus::Waiting);
        assert_eq!(record.event, "PreToolUse");
        let out = env.run(
            &HookArgs::default(),
            b"{\"hook_event_name\": \"SubagentStop\"}",
        );
        assert_eq!(out, HookOutcome::Skipped(SkipReason::NoStatus));
        let out = env.run(&HookArgs::default(), b"garbage");
        assert_eq!(out, HookOutcome::Skipped(SkipReason::NoStatus));
    }

    #[test]
    fn args_roundtrip_and_tolerant_parse() {
        let hook = args("PreToolUse", HookStatus::Running, &["AskUserQuestion", "X"]);
        assert_eq!(HookArgs::parse(hook.to_args()), hook);
        let parsed = HookArgs::parse([
            "--unknown",
            "--event=Stop",
            "--status",
            "bogus",
            "--waiting-tool",
        ]);
        assert_eq!(parsed.event.as_deref(), Some("Stop"));
        assert_eq!(parsed.status, None);
        assert!(parsed.waiting_tools.is_empty());
    }

    #[test]
    fn record_read_delete_and_watch_names() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("c"), dir.path().join("d"));
        assert_eq!(read_hook_record(&paths, "bdm-a").unwrap(), None);
        let record = HookRecord {
            status: HookStatus::Idle,
            event: "Stop".to_string(),
            at: now(),
            agent_session_id: None,
            background: false,
        };
        record.write(&paths.hook_record_file("bdm-a")).unwrap();
        assert_eq!(read_hook_record(&paths, "bdm-a").unwrap(), Some(record));
        delete_hook_record(&paths, "bdm-a").unwrap();
        delete_hook_record(&paths, "bdm-a").unwrap();
        assert_eq!(read_hook_record(&paths, "bdm-a").unwrap(), None);

        assert_eq!(
            session_of_record_path(Path::new("/d/hooks/bdm-a.json")).as_deref(),
            Some("bdm-a")
        );
        assert_eq!(
            session_of_record_path(Path::new("/d/hooks/.bdm-a.json.0a1b.tmp")),
            None
        );
        assert_eq!(session_of_record_path(Path::new("/d/hooks/x.txt")), None);
    }

    #[test]
    fn status_names() {
        for status in [
            HookStatus::Running,
            HookStatus::Waiting,
            HookStatus::Idle,
            HookStatus::Exited,
        ] {
            assert_eq!(status.as_str().parse::<HookStatus>(), Ok(status));
        }
        assert_eq!(
            HookStatus::Exited.to_agent_status(),
            AgentStatus::Exited { code: None }
        );
    }

    #[test]
    fn a_locked_session_answers_edits_of_locked_paths_and_read_only_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".bdm")).unwrap();
        std::os::unix::fs::symlink(&root, root.join(".bdm/link")).unwrap();
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let hook = |event: &str| HookArgs {
            edit_tools: vec!["Write".to_owned(), "NotebookEdit".to_owned()],
            locked_root: Some(text(&root)),
            writable: vec![text(&root.join(".bdm"))],
            ..args(event, HookStatus::Running, &[])
        };
        let pre = hook("PreToolUse");
        assert_eq!(HookArgs::parse(pre.to_args()), pre);
        let edit = |args: &HookArgs, tool: &str, key: &str, path: &str| {
            let input = serde_json::json!({
                "cwd": text(&root), "tool_name": tool, "tool_input": { key: path },
            });
            hook_answer(args, input.to_string().as_bytes())
        };
        for path in [
            text(&root.join("src/a.rs")),
            "a.rs".into(),
            ".bdm/link/a.rs".into(),
        ] {
            let answer = edit(&pre, "Write", "file_path", &path).expect(&path);
            let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
            let output = &answer["hookSpecificOutput"];
            assert_eq!(output["hookEventName"], "PreToolUse");
            assert_eq!(output["permissionDecision"], "deny");
            let reason = output["permissionDecisionReason"].as_str().unwrap();
            assert!(reason.contains("bdm start <bead id>"), "{reason}");
        }
        assert!(edit(&pre, "NotebookEdit", "notebook_path", "a.ipynb").is_some());
        for (tool, path) in [
            ("Write", ".bdm/x"),
            ("Write", "/elsewhere/a"),
            ("Read", "a.rs"),
        ] {
            assert_eq!(edit(&pre, tool, "file_path", path), None, "{tool} {path}");
        }
        let open = args("PreToolUse", HookStatus::Running, &[]);
        assert_eq!(edit(&open, "Write", "file_path", "a.rs"), None);

        let failure = |error: &str| {
            let input = serde_json::json!({ "tool_name": "Bash", "error": error });
            hook_answer(&hook("PostToolUseFailure"), input.to_string().as_bytes())
        };
        let answer = failure("Exit code 1\ntouch: x: Read-only file system").unwrap();
        assert!(answer.contains("additionalContext"), "{answer}");
        assert!(failure("sh: x: Operation not permitted").is_some());
        assert_eq!(failure("Exit code 1"), None);
        assert_eq!(hook_answer(&pre, b"no json"), None);
    }
}
