//! Synthetic conversations of the agent CLIs, for the tests of the
//! conversation history. The files in `fixtures/history/` are templates:
//! `@CWD@` is the working directory, `@ID@` the session id and `@BRANCH@`
//! the git branch. No file comes from a real conversation.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A Claude Code conversation about the coordination of an epic: prompts,
/// replies, reasoning, a tool call with its result, generated user text, a
/// sidechain and a compaction summary.
pub const CLAUDE_EPIC: &str = include_str!("../fixtures/history/claude_epic.jsonl");
/// A Claude Code conversation of an older record form.
pub const CLAUDE_OLD: &str = include_str!("../fixtures/history/claude_old.jsonl");
/// A Claude Code conversation with escape sequences in its text.
pub const CLAUDE_ESCAPES: &str = include_str!("../fixtures/history/claude_escapes.jsonl");
/// A Claude Code conversation with lines that a reader cannot use, and a
/// last line without its end.
pub const CLAUDE_MALFORMED: &str = include_str!("../fixtures/history/claude_malformed.jsonl");
/// A Codex rollout of the `session_meta` form.
pub const CODEX_CURRENT: &str = include_str!("../fixtures/history/codex_current.jsonl");
/// A Codex rollout of the old form: a header without a type, and items
/// without a time.
pub const CODEX_OLD: &str = include_str!("../fixtures/history/codex_old.jsonl");

/// The name of the directory where Claude Code keeps the conversations of
/// the working directory `cwd`: each character that is not an ASCII letter
/// or a digit becomes `-`.
pub fn claude_dir_name(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Fills a template: `@CWD@`, `@ID@` and `@BRANCH@`.
pub fn fill(template: &str, cwd: &Path, id: &str, branch: &str) -> String {
    template
        .replace("@CWD@", &json_text(&cwd.to_string_lossy()))
        .replace("@ID@", &json_text(id))
        .replace("@BRANCH@", &json_text(branch))
}

/// Writes a Claude Code conversation below the configuration directory
/// `claude_dir`: `projects/<directory name of cwd>/<id>.jsonl`. `text` is
/// the content of the file, for example from [`fill`] or
/// [`claude_lines`].
///
/// # Panics
///
/// Panics when the file system refuses the write.
pub fn write_claude(claude_dir: &Path, cwd: &Path, id: &str, text: &str) -> PathBuf {
    let dir = claude_dir.join("projects").join(claude_dir_name(cwd));
    write(&dir, &format!("{id}.jsonl"), text)
}

/// Writes a Codex rollout below the home directory `codex_dir`:
/// `sessions/<year>/<month>/<day>/rollout-<date>T10-00-00-<id>.jsonl`.
/// `date` has the form `2026-11-05`.
///
/// # Panics
///
/// Panics when `date` has another form, or when the file system refuses
/// the write.
pub fn write_codex(codex_dir: &Path, date: &str, id: &str, text: &str) -> PathBuf {
    let parts: Vec<&str> = date.split('-').collect();
    assert_eq!(parts.len(), 3, "a date such as 2026-11-05: {date}");
    let dir = codex_dir
        .join("sessions")
        .join(parts[0])
        .join(parts[1])
        .join(parts[2]);
    write(&dir, &format!("rollout-{date}T10-00-00-{id}.jsonl"), text)
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap_or_else(|e| panic!("create {}: {e}", dir.display()));
    let path = dir.join(name);
    fs::write(&path, text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    path
}

/// Sets the time of the last change of `path` to `secs` seconds after the
/// Unix epoch.
///
/// # Panics
///
/// Panics when the file system refuses the change.
pub fn set_mtime(path: &Path, secs: u64) {
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .unwrap_or_else(|e| panic!("set the time of {}: {e}", path.display()));
}

/// The lines of a small Claude Code conversation. `start` is the minute of
/// the first record, for example `2026-10-03T10:00`. Each turn is a role
/// (`user` or `assistant`) and a text. A record comes one second after the
/// record before it.
pub fn claude_lines(
    cwd: &Path,
    id: &str,
    branch: Option<&str>,
    start: &str,
    turns: &[(&str, &str)],
) -> String {
    let cwd = json_text(&cwd.to_string_lossy());
    let branch = branch.map_or_else(String::new, |branch| {
        format!(r#""gitBranch":"{}","#, json_text(branch))
    });
    let mut out = String::new();
    for (i, (role, text)) in turns.iter().enumerate() {
        let text = json_text(text);
        let content = if *role == "assistant" {
            format!(r#"[{{"type":"text","text":"{text}"}}]"#)
        } else {
            format!(r#""{text}""#)
        };
        let _ = writeln!(
            out,
            r#"{{"isSidechain":false,"cwd":"{cwd}","sessionId":"{id}",{branch}"type":"{role}","message":{{"role":"{role}","content":{content}}},"uuid":"{id}-{i}","timestamp":"{start}:{i:02}.000Z"}}"#
        );
    }
    out
}

/// The lines of a small Codex rollout of the `session_meta` form. `start`
/// and `turns` are as for [`claude_lines`].
pub fn codex_lines(
    cwd: &Path,
    id: &str,
    branch: Option<&str>,
    start: &str,
    turns: &[(&str, &str)],
) -> String {
    let cwd = json_text(&cwd.to_string_lossy());
    let git = branch.map_or_else(String::new, |branch| {
        format!(r#","git":{{"branch":"{}"}}"#, json_text(branch))
    });
    let mut out = format!(
        r#"{{"timestamp":"{start}:00.000Z","type":"session_meta","payload":{{"id":"{id}","timestamp":"{start}:00.000Z","cwd":"{cwd}","originator":"codex_cli_rs"{git}}}}}"#
    );
    out.push('\n');
    for (i, (role, text)) in turns.iter().enumerate() {
        let text = json_text(text);
        let kind = if *role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        let _ = writeln!(
            out,
            r#"{{"timestamp":"{start}:{:02}.000Z","type":"response_item","payload":{{"type":"message","role":"{role}","content":[{{"type":"{kind}","text":"{text}"}}]}}}}"#,
            i + 1
        );
    }
    out
}

/// `text` as the content of a JSON string, without the quotes.
pub fn json_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_directory_name_of_claude_code_has_only_letters_digits_and_dashes() {
        assert_eq!(
            claude_dir_name(Path::new("/src/my_app/.bdm/worktrees/bdm-x.1")),
            "-src-my-app--bdm-worktrees-bdm-x-1"
        );
    }

    #[test]
    fn json_text_escapes_quotes_and_control_characters() {
        assert_eq!(json_text("a\"b\\c\n\u{1b}[0m"), "a\\\"b\\\\c\\n\\u001b[0m");
    }

    #[test]
    fn the_writers_put_the_files_where_the_providers_keep_them() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = Path::new("/src/app");
        let text = claude_lines(
            cwd,
            "id-1",
            Some("main"),
            "2026-10-03T10:00",
            &[("user", "hi")],
        );
        let file = write_claude(dir.path(), cwd, "id-1", &text);
        assert_eq!(file, dir.path().join("projects/-src-app/id-1.jsonl"));
        assert!(text.contains(r#""gitBranch":"main""#) && text.ends_with("Z\"}\n"));
        let text = codex_lines(
            cwd,
            "id-2",
            None,
            "2026-11-05T08:30",
            &[("assistant", "ok")],
        );
        let file = write_codex(dir.path(), "2026-11-05", "id-2", &text);
        assert_eq!(
            file,
            dir.path()
                .join("sessions/2026/11/05/rollout-2026-11-05T10-00-00-id-2.jsonl")
        );
        assert_eq!(text.lines().count(), 2);
        set_mtime(&file, 1_000);
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        assert_eq!(
            modified,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000)
        );
        let filled = fill(CODEX_CURRENT, cwd, "id-3", "bead/x-1");
        assert!(filled.contains(r#""cwd":"/src/app""#) && !filled.contains('@'));
    }
}
