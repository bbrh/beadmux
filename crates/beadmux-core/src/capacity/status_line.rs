//! The status line setting of a Claude Code session that `bdm` starts.
//!
//! The settings file of the session (`--settings`) gets a `statusLine` with
//! the command `bdm status-line`. The command records the limits
//! ([`super::claude::record`]) and then becomes the status line command of
//! the user. `--settings` wins over the files of the user and of the project.
//! `bdm` changes no file of Claude Code, and reads only the field
//! `statusLine` of the settings files.
//!
//! When something is not clear, the session gets no recorder, and Claude Code
//! shows the status line that it always shows.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::agent::exec::passes;
use crate::agent::launch::{LaunchPlan, shell_quote};
use crate::fsutil::read_optional;
use crate::history::CLAUDE_DIR_ENV;
use crate::paths::canonical_path;

/// The subcommand of `bdm` that records the limits.
pub const STATUS_LINE_COMMAND: &str = "status-line";
/// Its option with the status line command of the user.
pub const COMMAND_OPTION: &str = "--command";

const KEY: &str = "statusLine";

/// The place where Claude Code runs.
pub struct Host<'a> {
    /// The absolute path of `bdm`.
    pub bdm_exe: &'a Path,
    pub project_root: &'a Path,
    pub home: Option<&'a Path>,
    /// The value of `CLAUDE_CONFIG_DIR`.
    pub claude_dir: Option<OsString>,
}

/// Adds the recorder to the settings of `plan`. It returns false, and changes
/// nothing, when it cannot tell which status line the session has without it.
/// It blocks the thread.
pub fn add_recorder(plan: &mut LaunchPlan, host: &Host<'_>) -> bool {
    let Some(setting) = recorder(plan, host) else {
        return false;
    };
    let Value::Object(settings) = &mut plan.settings else {
        return false;
    };
    settings.insert(KEY.to_owned(), setting);
    true
}

fn recorder(plan: &LaunchPlan, host: &Host<'_>) -> Option<Value> {
    let bdm = host.bdm_exe.to_str()?;
    if plan.settings.get(KEY).is_some() || !only_own_settings(plan) {
        return None;
    }
    // In a wrapper, Claude Code can have other files and another home.
    if plan.exec.is_some() && plan.pane_argv.first().is_none_or(|program| program != bdm) {
        return None;
    }
    let sources = setting_sources(&plan.argv)?;
    let project_files = [
        ("project", "settings.json"),
        ("local", "settings.local.json"),
    ];
    let user_dir = canonical_path(&user_dir(plan, host)?);
    let user_file = user_dir.join("settings.json");
    // Claude Code can read these files in the working directory, at the top
    // of the repository and in the main checkout. Each of them is here.
    for dir in plan
        .workdir
        .ancestors()
        .chain(host.project_root.ancestors())
    {
        for (source, name) in project_files {
            let file = canonical_path(&dir.join(".claude")).join(name);
            if sources.has(source)
                && file != user_file
                && !matches!(status_line_of(&file), StatusLine::None)
            {
                return None;
            }
        }
    }
    let user = match sources.has("user").then(|| status_line_of(&user_file)) {
        Some(StatusLine::Unclear) => return None,
        Some(StatusLine::Set(setting)) => Some(setting),
        Some(StatusLine::None) | None => None,
    };
    let own = format!("{} {STATUS_LINE_COMMAND}", shell_quote(bdm));
    // Only this line decides about a user without a status line.
    let Some(user) = user else {
        return Some(json!({ "type": "command", "command": own }));
    };
    // The other fields of the user stay, for example `padding`.
    let mut setting = command_setting(user)?;
    let command = setting.get("command")?.as_str()?;
    let command = format!("{own} {COMMAND_OPTION} {}", shell_quote(command));
    setting.insert("command".to_owned(), Value::String(command));
    Some(Value::Object(setting))
}

fn command_setting(setting: Value) -> Option<Map<String, Value>> {
    let Value::Object(setting) = setting else {
        return None;
    };
    let text = |key: &str| setting.get(key).and_then(Value::as_str);
    let valid = text("type") == Some("command")
        && text("command").is_some_and(|command| !command.trim().is_empty());
    valid.then_some(setting)
}

/// The arguments before the prompt.
fn flags(argv: &[String]) -> impl Iterator<Item = &str> {
    argv.iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--")
}

/// True when the settings file of the plan is the only one of `--settings`.
fn only_own_settings(plan: &LaunchPlan) -> bool {
    let count = flags(&plan.argv)
        .filter(|arg| *arg == "--settings" || arg.starts_with("--settings="))
        .count();
    let own = plan.settings_path.to_str();
    count == 1 && flags(&plan.argv).any(|arg| Some(arg) == own)
}

struct Sources<'a>(Option<&'a str>);

impl Sources<'_> {
    fn has(&self, source: &str) -> bool {
        self.0
            .is_none_or(|list| list.split(',').any(|item| item.trim() == source))
    }
}

/// The value of `--setting-sources`. No such flag: all sources. `None`: the
/// flag is there more than one time or without a value.
fn setting_sources(argv: &[String]) -> Option<Sources<'_>> {
    const FLAG: &str = "--setting-sources";
    let mut found = None;
    let mut args = flags(argv);
    while let Some(arg) = args.next() {
        let value = match arg.strip_prefix(FLAG) {
            Some("") => args.next()?,
            Some(rest) => match rest.strip_prefix('=') {
                Some(value) => value,
                None => continue,
            },
            None => continue,
        };
        if found.replace(value).is_some() {
            return None;
        }
    }
    Some(Sources(found))
}

/// The directory of the user settings.
fn user_dir(plan: &LaunchPlan, host: &Host<'_>) -> Option<PathBuf> {
    // `bdm agent-exec` can remove the variable.
    let reaches = |exec: &crate::agent::exec::ExecPlan| passes(CLAUDE_DIR_ENV.as_ref(), &exec.pass);
    let given = host
        .claude_dir
        .as_ref()
        .filter(|dir| !dir.is_empty() && plan.exec.as_ref().is_none_or(reaches));
    match given {
        // Claude Code decides what a relative path means.
        Some(dir) => Some(PathBuf::from(dir)).filter(|dir| dir.is_absolute()),
        None => host.home.map(|home| home.join(".claude")),
    }
}

enum StatusLine {
    None,
    Set(Value),
    Unclear,
}

fn status_line_of(file: &Path) -> StatusLine {
    let bytes = match read_optional(file) {
        Ok(None) => return StatusLine::None,
        Ok(Some(bytes)) => bytes,
        Err(_) => return StatusLine::Unclear,
    };
    // Claude Code skips an empty file.
    if bytes.trim_ascii().is_empty() {
        return StatusLine::None;
    }
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(mut settings)) => settings
            .remove(KEY)
            .map_or(StatusLine::None, StatusLine::Set),
        _ => StatusLine::Unclear,
    }
}
