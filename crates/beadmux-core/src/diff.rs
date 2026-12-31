//! The diff of a pull request or of a session branch (ARCHITECTURE 8.19).
//!
//! [`load`] runs `gh pr diff <n>` in the project root, or `git diff
//! <base>...HEAD` in the worktree of a session, with the runner of the pull
//! request steps (8.15). [`split`] cuts the patch at each `diff --git` line
//! into one [`FileDiff`] for each file. [`filter`] sends one file patch
//! through the command of `ui.diff_filter`, for example `delta`. The patch
//! comes from the git host or from an agent, so it is untrusted text: the
//! path of a file has no control characters, and the patch goes only to
//! the standard input of the filter. The path and the patch show each hidden
//! character as an escape, because a review must not miss it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::hidden::reveal_hidden;
use crate::pull_request::{Call, Program, PullRequestError, Runner};

/// The time limit of one run of the filter.
const FILTER_TIMEOUT: Duration = Duration::from_secs(20);
/// The element of `ui.diff_filter` that becomes the width in columns.
pub const WIDTH_MARK: &str = "{width}";
/// The filter that gets its width and pager flags from `bdm`.
const DELTA: &str = "delta";

/// Where a diff comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSource {
    /// `gh pr diff <number>` in the project root.
    PullRequest { number: u64 },
    /// `git diff <base>...HEAD` in the worktree of a session.
    Branch { worktree: PathBuf, base: String },
}

/// The patch of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDiff {
    /// The path of the file, the new path after a rename.
    pub path: String,
    /// The lines that the patch adds.
    pub added: u32,
    /// The lines that the patch removes.
    pub removed: u32,
    /// The file is binary: the patch has no text lines.
    pub binary: bool,
    /// The lines before the first hunk: the header of the file.
    pub header_lines: usize,
    /// The number of lines of the patch.
    pub lines: usize,
    /// The number of the hidden characters in the patch.
    pub hidden: usize,
    /// The patch text, from the `diff --git` line. An escape such as
    /// `\u{202e}` replaces each hidden character and each control character
    /// other than the tab ([`reveal_hidden`]).
    pub patch: String,
}

/// The patch of `source`. `root` is the project root.
pub async fn load<R: Runner>(
    runner: &R,
    root: &Path,
    source: &DiffSource,
) -> Result<String, PullRequestError> {
    let call = match source {
        DiffSource::PullRequest { number } => {
            let number = number.to_string();
            Call::new(
                Program::Gh,
                root,
                &["pr", "diff", &number, "--color", "never"],
            )
        }
        DiffSource::Branch { worktree, base } => {
            let range = format!("{base}...HEAD");
            Call::new(
                Program::Git,
                worktree,
                &[
                    "--no-optional-locks",
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--end-of-options",
                    &range,
                    "--",
                ],
            )
        }
    };
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    Ok(finished.stdout)
}

/// Cuts a patch at each `diff --git` line. Text before the first such line
/// is not a part of a file.
pub fn split(patch: &str) -> Vec<FileDiff> {
    let mut files: Vec<Vec<&str>> = Vec::new();
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            files.push(Vec::new());
        }
        if let Some(file) = files.last_mut() {
            file.push(line);
        }
    }
    files.iter().map(|lines| file_diff(lines)).collect()
}

fn file_diff(lines: &[&str]) -> FileDiff {
    let header_lines = lines
        .iter()
        .position(|line| line.starts_with("@@"))
        .unwrap_or(lines.len());
    let (header, hunks) = lines.split_at(header_lines);
    let count = |mark: char| {
        let count = hunks.iter().filter(|line| line.starts_with(mark)).count();
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    let (patch, hidden) = reveal_hidden(&lines.join("\n"));
    FileDiff {
        path: reveal_hidden(&clean(&path_of(header))).0,
        added: count('+'),
        removed: count('-'),
        binary: header
            .iter()
            .any(|line| line.starts_with("Binary files ") || *line == "GIT binary patch"),
        header_lines,
        lines: lines.len(),
        hidden,
        patch,
    }
}

/// The path of a file from the header of its patch: the new path, else the
/// old path of a deleted file, else the path of the `diff --git` line.
fn path_of(header: &[&str]) -> String {
    let field = |prefix: &str| {
        header
            .iter()
            .find_map(|line| line.strip_prefix(prefix))
            .map(unquote)
            .filter(|path| path != "/dev/null")
    };
    let side = |prefix: &str, side: &str| {
        field(prefix).map(|path| path.strip_prefix(side).unwrap_or(&path).to_owned())
    };
    if let Some(path) = side("+++ ", "b/")
        .or_else(|| side("--- ", "a/"))
        .or_else(|| field("rename to "))
    {
        return path;
    }
    // `diff --git a/<path> b/<path>`: without a rename, the two paths are
    // equal, so the second path starts in the middle.
    let rest = header
        .first()
        .and_then(|line| line.strip_prefix("diff --git "))
        .unwrap_or_default();
    let half = rest.len() / 2;
    match (rest.get(..half), rest.get(half + 1..)) {
        (Some(a), Some(b)) if a.strip_prefix("a/") == b.strip_prefix("b/") => {
            unquote(b).strip_prefix("b/").unwrap_or(b).to_owned()
        }
        _ => unquote(rest),
    }
}

/// A path of a patch header without the quotes of git and without the tab
/// and the time that some tools add.
fn unquote(path: &str) -> String {
    let path = path.split('\t').next().unwrap_or(path).trim_end();
    path.strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(path)
        .to_owned()
}

/// Untrusted text without control characters.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// An error of [`filter`].
#[derive(Debug, thiserror::Error)]
pub enum FilterError {
    /// The program is not on the `PATH`.
    #[error("{0} is not installed")]
    NotInstalled(String),
    /// The program did not start, failed, or did not finish in its time
    /// limit.
    #[error("`{program}` failed: {message}")]
    Failed { program: String, message: String },
}

/// The arguments of the filter for a panel of `width` columns: the elements
/// of `command` after the program. [`WIDTH_MARK`] in an element becomes the
/// width. `delta` without that mark gets `--paging=never` and
/// `--width=<width>`.
pub fn filter_args(command: &[String], width: u16) -> Vec<String> {
    let width = width.to_string();
    let marked = command.iter().any(|arg| arg.contains(WIDTH_MARK));
    let mut args: Vec<String> = command
        .iter()
        .skip(1)
        .map(|arg| arg.replace(WIDTH_MARK, &width))
        .collect();
    let program = command.first().map(Path::new).and_then(Path::file_name);
    if !marked && program.is_some_and(|name| name == DELTA) {
        args.push("--paging=never".to_owned());
        args.push(format!("--width={width}"));
    }
    args
}

/// Sends `patch` through the filter `command` (the program and its
/// arguments) and returns its output: text with ANSI colors for a panel of
/// `width` columns. The filter runs in `dir`.
pub async fn filter(
    command: &[String],
    dir: &Path,
    width: u16,
    patch: &str,
) -> Result<String, FilterError> {
    let program = command.first().cloned().unwrap_or_default();
    let failed = |message: String| FilterError::Failed {
        program: program.clone(),
        message,
    };
    let mut child = Command::new(&program)
        .args(filter_args(command, width))
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => FilterError::NotInstalled(program.clone()),
            _ => failed(err.to_string()),
        })?;
    let mut stdin = child.stdin.take();
    let run = async {
        let input = async {
            if let Some(stdin) = stdin.as_mut() {
                // A filter that reads only a part of the patch closes the
                // pipe. Its exit status tells if that is an error.
                let _ = stdin.write_all(patch.as_bytes()).await;
                let _ = stdin.write_all(b"\n").await;
            }
            drop(stdin.take());
        };
        let (_, output) = tokio::join!(input, child.wait_with_output());
        output
    };
    let output = match tokio::time::timeout(FILTER_TIMEOUT, run).await {
        Err(_) => {
            return Err(failed(format!(
                "no result in {}s",
                FILTER_TIMEOUT.as_secs()
            )));
        }
        Ok(Err(err)) => return Err(failed(err.to_string())),
        Ok(Ok(output)) => output,
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = match stderr.trim() {
            "" => "the exit status is not 0".to_owned(),
            text => text.to_owned(),
        };
        return Err(failed(message));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pull_request::Finished;
    use std::sync::Mutex;

    struct Fake {
        answer: Finished,
        calls: Mutex<Vec<Call>>,
    }

    impl Fake {
        fn new(success: bool, stdout: &str, stderr: &str) -> Self {
            Self {
                answer: Finished {
                    success,
                    stdout: stdout.to_owned(),
                    stderr: stderr.to_owned(),
                    ..Finished::default()
                },
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl Runner for Fake {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            self.calls.lock().unwrap().push(call.clone());
            Ok(self.answer.clone())
        }
    }

    const PATCH: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,5 @@
 fn main() {
-    old();
+    new();
+    more();
--- not a header
 }
@@ -10,2 +11,1 @@
-gone
 kept
diff --git a/old name.txt b/new name.txt
similarity index 100%
rename from old name.txt
rename to new name.txt
diff --git a/logo.png b/logo.png
new file mode 100644
index 0000000..3333333
Binary files /dev/null and b/logo.png differ
diff --git a/gone.rs b/gone.rs
deleted file mode 100644
index 4444444..0000000
--- a/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git \"a/tab\\there.rs\" \"b/tab\\there.rs\"
new file mode 100644
--- /dev/null
+++ \"b/tab\\there.rs\"\t
@@ -0,0 +1 @@
+x";

    #[test]
    fn a_patch_splits_into_files_with_counts() {
        let files = split(PATCH);
        let rows: Vec<(&str, u32, u32, bool)> = files
            .iter()
            .map(|f| (f.path.as_str(), f.added, f.removed, f.binary))
            .collect();
        assert_eq!(
            rows,
            [
                ("src/lib.rs", 2, 3, false),
                ("new name.txt", 0, 0, false),
                ("logo.png", 0, 0, true),
                ("gone.rs", 0, 1, false),
                ("tab\\there.rs", 1, 0, false),
            ]
        );
        assert_eq!(files[0].header_lines, 4);
        assert_eq!(files[0].lines, 14);
        assert!(files[0].patch.starts_with("diff --git a/src/lib.rs"));
        assert!(files[0].patch.ends_with(" kept"));
        assert_eq!(files[1].header_lines, 4);
        assert!(split("").is_empty());
        assert!(split("warning: text before the patch\n").is_empty());
    }

    #[test]
    fn a_path_has_no_control_characters() {
        let files = split("diff --git a/x\u{1b}[31m b/x\u{1b}[31m\nBinary files differ\n");
        assert_eq!(files[0].path, "x [31m");
    }

    #[tokio::test]
    async fn the_calls_are_gh_pr_diff_and_git_diff() {
        let fake = Fake::new(true, PATCH, "");
        let source = DiffSource::PullRequest { number: 7 };
        let patch = load(&fake, Path::new("/repo"), &source).await.unwrap();
        assert_eq!(patch, PATCH);
        let source = DiffSource::Branch {
            worktree: PathBuf::from("/repo/.bdm/worktrees/x"),
            base: "main".to_owned(),
        };
        load(&fake, Path::new("/repo"), &source).await.unwrap();
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls[0].shown(), "gh pr diff 7 --color never");
        assert_eq!(calls[0].dir, Path::new("/repo"));
        assert_eq!(
            calls[1].shown(),
            "git --no-optional-locks diff --no-color --no-ext-diff --end-of-options main...HEAD --"
        );
        assert_eq!(calls[1].dir, Path::new("/repo/.bdm/worktrees/x"));
    }

    #[tokio::test]
    async fn a_failed_call_gives_its_error_text() {
        let fake = Fake::new(false, "", "HTTP 406: the diff is too large\n");
        let source = DiffSource::PullRequest { number: 7 };
        let err = load(&fake, Path::new("/repo"), &source).await.unwrap_err();
        assert!(
            err.to_string()
                .ends_with("failed: HTTP 406: the diff is too large")
        );
    }

    fn command(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn delta_gets_the_width_and_no_pager() {
        assert_eq!(
            filter_args(&command(&["delta"]), 80),
            ["--paging=never", "--width=80"]
        );
        assert_eq!(
            filter_args(&command(&["/opt/bin/delta", "--side-by-side"]), 120),
            ["--side-by-side", "--paging=never", "--width=120"]
        );
        assert_eq!(
            filter_args(&command(&["delta", "-w", "{width}"]), 90),
            ["-w", "90"]
        );
        assert_eq!(
            filter_args(&command(&["diff-so-fancy"]), 80),
            Vec::<String>::new()
        );
        assert_eq!(
            filter_args(&command(&["fmt", "--cols={width}"]), 72),
            ["--cols=72"]
        );
    }

    #[tokio::test]
    async fn the_filter_reads_the_patch_and_gives_its_output() {
        let dir = std::env::temp_dir();
        let out = filter(&command(&["cat"]), &dir, 80, "+a\n-b")
            .await
            .unwrap();
        assert_eq!(out, "+a\n-b\n");
        let err = filter(&command(&["bdm-no-such-filter"]), &dir, 80, "x")
            .await
            .unwrap_err();
        assert!(matches!(err, FilterError::NotInstalled(name) if name == "bdm-no-such-filter"));
        let err = filter(&command(&["false"]), &dir, 80, "x")
            .await
            .unwrap_err();
        assert!(matches!(err, FilterError::Failed { .. }), "{err}");
    }
}
