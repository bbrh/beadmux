//! Helpers for the tests of the other crates. No crate uses this crate
//! outside its tests.

mod checks;
pub mod history;
mod linear;
mod lock;

pub use checks::{HEADER_CHECK, fake_validator};
pub use linear::{FAKE_LINEAR_TEAM, fake_linear};
pub use lock::{until_free, until_free_async};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The content of [`fake_bwrap`]: it drops the arguments of the outer sandbox of a locked project session. The test command of the lock
/// (`/bin/sh -c`) succeeds, and each other command runs without a sandbox.
const FAKE_BWRAP: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
  --dev-bind | --ro-bind | --bind) shift 3 ;;
  --die-with-parent) shift ;;
  *) break ;;
  esac
done
if [ "$1" = /bin/sh ] && [ "$2" = -c ]; then exit 0; fi
exec "$@"
"#;

/// Writes a script `bwrap` in the directory `dir` and returns its path. It
/// replaces the outer sandbox of a locked project session in a test, because
/// the real program does not work on each test system.
pub fn fake_bwrap(dir: &Path) -> PathBuf {
    let path = dir.join("bwrap");
    write_executable(&path, FAKE_BWRAP);
    path
}

/// The content of [`fake_tmux`]. `@DIR@` is its directory. The process id of
/// each pane is above the largest one of Linux (4194304) and macOS (99999), so
/// no pane is an ancestor of a test. Process 1 would be one on macOS.
const FAKE_TMUX: &str = r#"#!/bin/sh
dir='@DIR@'
if [ "$1" = -V ]; then echo 'tmux 3.5a'; exit 0; fi
case "$*" in
*new-session*)
  if [ -f "$dir/fail" ]; then echo 'the fake start fails' >&2; exit 1; fi
  name=''; bead=''; agent=''; project=''; prev=''
  for arg; do
    case "$prev" in
    -s) name=${name:-$arg} ;;
    @bdm_bead) bead=$arg ;;
    @bdm_agent) agent=$arg ;;
    @bdm_project) project=$arg ;;
    esac
    prev=$arg
  done
  if [ -f "$dir/exits" ]; then echo 1 > "$dir/$name.dead"; fi
  echo "$name" >> "$dir/starts"
  echo "$bead|~|$agent|~|$project" > "$dir/$name.pane"
  ;;
*list-panes*)
  for file in "$dir"/*.pane; do
    [ -f "$file" ] || continue
    name=$(basename "$file" .pane)
    dead=0
    if [ -f "$dir/$name.dead" ]; then dead=1; fi
    echo "pane|~|$name|~|%$name|~|$dead|~||~||~|0|~|9999999|~|80|~|24|~|$(cat "$file")"
    time=$(date +%s)
    if [ -f "$dir/$name.silent" ]; then time=$((time - $(cat "$dir/$name.silent"))); fi
    echo "activity|~|%$name|~|$time"
  done
  ;;
esac
"#;

/// Writes a script `tmux` in the directory `dir` and returns its path. It
/// keeps its sessions as files in `dir` and runs no program, so it also works
/// where a sandbox stops a tmux server. A test changes the state with these
/// files:
///
/// - `<session>.pane`: a session with a live agent. Remove it to end the
///   session.
/// - `<session>.dead`: the agent of the session exited.
/// - `<session>.silent`: the seconds since the last output. The default is 0.
/// - `fail`: each new session fails. `exits`: each new agent exits at once.
///
/// The file `starts` has a line with the name of each started session.
pub fn fake_tmux(dir: &Path) -> PathBuf {
    let path = dir.join("tmux");
    let text = FAKE_TMUX.replace("@DIR@", &dir.display().to_string());
    write_executable(&path, &text);
    path
}

/// Writes the executable file `path` with `content` and mode 755. A test
/// can then start the file immediately.
///
/// A child `sh` writes the file, so the test process never has a write
/// descriptor of the file. On Linux, a parallel test that forks gives a copy
/// of each open descriptor to its child until the `exec` of the child. If
/// the copy is a write descriptor of the file, a start of the file fails
/// with `ETXTBSY` ("Text file busy"). A rename of the file does not prevent
/// this failure, because the descriptor stays with the file.
///
/// # Panics
///
/// Panics when `sh` does not start or cannot write the file.
pub fn write_executable(path: impl AsRef<Path>, content: &str) {
    let path = path.as_ref();
    let status = Command::new("/bin/sh")
        .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(content)
        .status()
        .unwrap_or_else(|e| panic!("start sh to write {}: {e}", path.display()));
    assert!(status.success(), "write {}: {status}", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn write_executable_keeps_the_content_and_sets_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("it's a $(tool)");
        let content = "#!/bin/sh\nprintf '%s\\n' \"100% $1\" 'a\\nb'\n";
        write_executable(&path, content);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        let output = Command::new(&path).arg("x").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "100% x\na\\nb\n");

        // A second call replaces the content.
        write_executable(&path, "#!/bin/sh\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "#!/bin/sh\n");
    }
}
