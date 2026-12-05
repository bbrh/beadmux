//! The editor for a long text (`Ctrl-g`): the editor command, the
//! temporary file and the run of the editor. The main loop gives the
//! terminal to the editor (ARCHITECTURE 9.6).

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The editor when `VISUAL`, `EDITOR` and `ui.editor` are not set.
const DEFAULT_EDITOR: &str = "vi";

/// An editor that returns in less time and does not change the file did
/// not wait for the user.
const AT_ONCE: Duration = Duration::from_secs(1);

/// The message for an editor that did not wait for the user.
pub const AT_ONCE_HINT: &str =
    "The editor returned at once. Set VISUAL to a command that waits, for example code --wait.";

/// The exit codes of `sh` for a command that it cannot find or run.
const CANNOT_RUN: [i32; 2] = [126, 127];

/// The tries to find a free file name.
const NAME_TRIES: u64 = 100;

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

/// The result of one run of the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditResult {
    /// The editor exited with success. The text of the file.
    Text(String),
    /// The editor returned in less than 1 s, and the file did not change.
    AtOnce,
    /// The editor did not start or exited with an error. The text tells
    /// why.
    Failed(String),
}

/// Reads an environment variable.
type EnvLookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The editor and the directory of its temporary files.
pub struct Editor {
    dir: PathBuf,
    /// The setting `ui.editor` of the global configuration file.
    setting: Option<String>,
    env: EnvLookup,
    /// The time limit of [`EditResult::AtOnce`].
    at_once: Duration,
}

impl Editor {
    /// An editor that reads `VISUAL` and `EDITOR` from the process
    /// environment.
    pub fn new(dir: PathBuf, setting: Option<String>) -> Self {
        Self::with_env(dir, setting, |name| std::env::var(name).ok())
    }

    /// An editor that reads the environment variables through `env`.
    pub fn with_env(
        dir: PathBuf,
        setting: Option<String>,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            dir,
            setting,
            env: Box::new(env),
            at_once: AT_ONCE,
        }
    }

    /// The editor with a different time limit for [`EditResult::AtOnce`].
    /// Tests use it, because a busy test run can make a quick editor slow.
    #[cfg(test)]
    pub fn with_at_once(mut self, at_once: Duration) -> Self {
        self.at_once = at_once;
        self
    }

    /// The editor command: `VISUAL`, else `EDITOR`, else `ui.editor`, else
    /// `vi`. An empty value counts as not set.
    fn command(&self) -> String {
        ["VISUAL", "EDITOR"]
            .into_iter()
            .filter_map(|name| (self.env)(name))
            .chain(self.setting.clone())
            .map(|value| value.trim().to_owned())
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_EDITOR.to_owned())
    }

    /// Writes `text` to a new file, runs the editor on the file, reads the
    /// file and removes it. `label`, a bead id or a session name, is a part
    /// of the file name.
    pub async fn edit(&self, label: &str, text: &str) -> EditResult {
        let path = match self.create(label, text) {
            Ok(path) => path,
            Err(e) => {
                let dir = self.dir.display();
                return EditResult::Failed(format!(
                    "Cannot write the file for the editor in {dir}: {e}"
                ));
            }
        };
        let result = self.run(&path, text).await;
        if let Err(e) = fs::remove_file(&path)
            && e.kind() != ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), error = %e, "cannot remove the file of the editor");
        }
        result
    }

    /// Makes a new file with the mode 600 and the suffix `.md`.
    fn create(&self, label: &str, text: &str) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.dir)?;
        let label = file_label(label);
        let pid = std::process::id();
        let mut last = io::Error::from(ErrorKind::AlreadyExists);
        for _ in 0..NAME_TRIES {
            let n = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
            let path = self.dir.join(format!("{label}-{pid}-{n}.md"));
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path);
            match file {
                Ok(mut file) => {
                    if let Err(e) = file.write_all(text.as_bytes()) {
                        let _ = fs::remove_file(&path);
                        return Err(e);
                    }
                    return Ok(path);
                }
                // A file of an old run of bdm can have the same name.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// Runs the editor as git does: `sh -c '<editor> "$1"' sh <file>`. The
    /// editor value can have arguments, and the file path is not part of
    /// the shell text.
    async fn run(&self, path: &Path, before: &str) -> EditResult {
        let command = self.command();
        let start = Instant::now();
        let status = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{command} \"$1\""))
            .arg("sh")
            .arg(path)
            .status()
            .await;
        let elapsed = start.elapsed();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => return EditResult::Failed(exit_message(&command, status)),
            Err(e) => {
                return EditResult::Failed(format!("Cannot start the editor \"{command}\": {e}"));
            }
        }
        let after = match fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => {
                return EditResult::Failed(format!("Cannot read the file of the editor: {e}"));
            }
        };
        if elapsed < self.at_once && after == before {
            EditResult::AtOnce
        } else {
            EditResult::Text(after)
        }
    }
}

/// The message for an editor that exited with an error. `sh` exits with
/// 126 or 127 when it cannot find or run the editor.
fn exit_message(command: &str, status: ExitStatus) -> String {
    if status.code().is_some_and(|code| CANNOT_RUN.contains(&code)) {
        format!("Cannot start the editor \"{command}\": sh {status}.")
    } else {
        format!("The editor \"{command}\" exited with {status}. The text did not change.")
    }
}

/// The label with only letters, digits, `.`, `_` and `-`, so that it
/// cannot change the directory of the file.
fn file_label(label: &str) -> String {
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::tui::testutil::{fake_editor, visual};

    #[test]
    fn command_follows_visual_editor_the_setting_and_vi() {
        let editor = |visual: &'static str, editor: &'static str, setting: Option<&str>| {
            Editor::with_env(
                PathBuf::new(),
                setting.map(str::to_owned),
                move |name| match name {
                    "VISUAL" => Some(visual.to_owned()),
                    "EDITOR" => Some(editor.to_owned()),
                    _ => None,
                },
            )
            .command()
        };
        assert_eq!(editor("code --wait", "nano", Some("hx")), "code --wait");
        assert_eq!(editor("", "nano", Some("hx")), "nano");
        assert_eq!(editor(" ", "", Some("hx")), "hx");
        assert_eq!(editor("", "", Some(" ")), "vi");
        assert_eq!(editor("", "", None), "vi");
    }

    #[tokio::test]
    async fn edit_returns_the_text_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_editor(dir.path(), "ed.sh", r#"printf 'one\ntwo\n' > "$1""#);
        let result = visual(dir.path(), script).edit("x.1", "old").await;
        assert_eq!(result, EditResult::Text("one\ntwo\n".to_owned()));
    }

    #[tokio::test]
    async fn the_editor_value_can_have_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_editor(dir.path(), "ed.sh", r#"printf '%s' "$1" > "$2""#);
        let result = visual(dir.path(), format!("{script} --wait"))
            .edit("x.1", "")
            .await;
        assert_eq!(result, EditResult::Text("--wait".to_owned()));
    }

    #[tokio::test]
    async fn the_file_has_mode_600_and_goes_away_after_the_edit() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let body = format!(
            r#"printf '%s' "$1" > '{0}/path'; cp -p "$1" '{0}/copy'; echo new > "$1""#,
            out.display()
        );
        let script = fake_editor(dir.path(), "ed.sh", &body);
        let editor = visual(dir.path(), script);
        let result = editor.edit("a/../b x.1", "the text").await;
        assert_eq!(result, EditResult::Text("new\n".to_owned()));
        let path = PathBuf::from(fs::read_to_string(out.join("path")).unwrap());
        assert_eq!(path.parent(), Some(dir.path().join("edit").as_path()));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("a-..-b-x.1-"), "{name}");
        assert!(name.ends_with(".md"), "{name}");
        assert!(!path.exists(), "bdm removes the file");
        let copy = fs::metadata(out.join("copy")).unwrap();
        assert_eq!(copy.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(out.join("copy")).unwrap(), "the text");
    }

    #[tokio::test]
    async fn an_error_exit_gives_the_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_editor(dir.path(), "ed.sh", r#"echo new > "$1"; exit 3"#);
        let result = visual(dir.path(), script.clone()).edit("x.1", "old").await;
        let expected =
            format!("The editor \"{script}\" exited with exit status: 3. The text did not change.");
        assert_eq!(result, EditResult::Failed(expected));
        assert_eq!(fs::read_dir(dir.path().join("edit")).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn an_editor_that_returns_at_once_gives_the_hint() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_editor(dir.path(), "ed.sh", "exit 0");
        let result = visual(dir.path(), script).edit("x.1", "old").await;
        assert_eq!(result, EditResult::AtOnce);
    }

    #[tokio::test]
    async fn an_editor_that_waits_and_changes_nothing_gives_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_editor(dir.path(), "ed.sh", "sleep 0.3");
        let editor = visual(dir.path(), script).with_at_once(Duration::from_millis(100));
        let result = editor.edit("x.1", "old").await;
        assert_eq!(result, EditResult::Text("old".to_owned()));
    }

    #[tokio::test]
    async fn a_missing_editor_gives_the_command_and_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-editor").display().to_string();
        let result = visual(dir.path(), missing.clone()).edit("x.1", "old").await;
        let EditResult::Failed(text) = result else {
            panic!("{result:?}");
        };
        assert!(
            text.starts_with(&format!(
                "Cannot start the editor \"{missing}\": sh exit status: 127"
            )),
            "{text}"
        );
    }
}
