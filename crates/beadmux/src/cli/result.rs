//! `bdm result <bead|session>`: prints the result file of a helper session
//! (ARCHITECTURE 8.20).
//!
//! A sandboxed helper session writes the file, and `bdm result` can run
//! without a sandbox. Thus the command opens the result directory and the
//! result file without following a symbolic link, and it reads only a
//! regular file with one link and at most [`RESULT_LIMIT`] bytes. A link to
//! a file outside the sandbox does not reach the caller. The text is
//! untrusted: the output has no escape sequences, no control characters
//! other than the line break and the tab, and no hidden characters.

use std::fmt;
use std::fs::File;
use std::io::{self, Read as _, Write};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

use anyhow::Context as _;
use beadmux_core::paths::RESULT_FILE_NAME;
use beadmux_core::{strip_ansi, strip_hidden};
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;

use super::agent::{Want, resolve};
use crate::context::AppContext;

/// The largest result file that `bdm result` reads, in bytes (1 MiB).
pub const RESULT_LIMIT: usize = 1024 * 1024;

/// `bdm result <bead|session>`. The target is a session name, or a bead id
/// with one live session, as for `bdm wait`.
pub async fn run(ctx: &AppContext, target: &str) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Live)?;
    let name = view.session.name;
    let dir = runtime.paths().session_result_dir(&name);
    let text = tokio::task::spawn_blocking(move || read_result(&dir))
        .await
        .context("the read of the result file stopped")?
        .with_context(|| format!("cannot read the result of the agent session {name}"))?;
    let mut stdout = io::stdout().lock();
    write_result(&mut stdout, &text)?;
    stdout.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Why `bdm result` prints no text.
#[derive(Debug)]
pub(crate) enum ResultError {
    /// The result file, or its directory, does not exist.
    Missing(PathBuf),
    /// The result file, or its directory, is a symbolic link.
    Link(PathBuf),
    /// The result directory is not a directory.
    NotDir(PathBuf),
    /// The result file is not a regular file.
    NotFile(PathBuf),
    /// The result file has more than one hard link.
    HardLinks { path: PathBuf, count: u64 },
    /// The result file has more than [`RESULT_LIMIT`] bytes.
    TooLarge(PathBuf),
    /// Another error of the file system.
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for ResultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(path) => write!(
                f,
                "the result file {} does not exist. The agent writes it when its work is complete",
                path.display()
            ),
            Self::Link(path) => write!(f, "{} is a symbolic link", path.display()),
            Self::NotDir(path) => write!(f, "{} is not a directory", path.display()),
            Self::NotFile(path) => write!(f, "{} is not a regular file", path.display()),
            Self::HardLinks { path, count } => write!(
                f,
                "the result file {} has {count} hard links. bdm reads only a file with one link",
                path.display()
            ),
            Self::TooLarge(path) => write!(
                f,
                "the result file {} is larger than {RESULT_LIMIT} bytes",
                path.display()
            ),
            Self::Io { path, source } => write!(f, "cannot read {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for ResultError {}

/// Reads the result file in the result directory `dir`. Bytes that are not
/// UTF-8 become U+FFFD.
pub(crate) fn read_result(dir: &Path) -> Result<String, ResultError> {
    read_result_file(dir).map(|(text, _)| text)
}

/// The text of [`read_result`] and the time of the last change of the file.
pub(crate) fn read_result_file(dir: &Path) -> Result<(String, SystemTime), ResultError> {
    read_untrusted_file(dir, RESULT_FILE_NAME)
}

/// Reads the file `name` in the result directory `dir`, with the rules of
/// `bdm result`: a session in a sandbox wrote the file.
pub(crate) fn read_untrusted_file(
    dir: &Path,
    name: &str,
) -> Result<(String, SystemTime), ResultError> {
    let path = dir.join(name);
    // `O_NOFOLLOW` refuses a symbolic link only in the last component of a
    // path, so the directory and the file open one at a time.
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let dir_fd = rustix::fs::open(dir, flags | OFlags::DIRECTORY, Mode::empty())
        .map_err(|errno| open_error(dir, &path, errno, true))?;
    // With `O_NONBLOCK`, the open of a FIFO does not wait for a writer.
    let flags = flags | OFlags::NONBLOCK;
    let file_fd = rustix::fs::openat(&dir_fd, name, flags, Mode::empty())
        .map_err(|errno| open_error(&path, &path, errno, false))?;
    let file = File::from(file_fd);
    let meta = file.metadata().map_err(io_error(&path))?;
    if !meta.is_file() {
        return Err(ResultError::NotFile(path));
    }
    // A hard link can give a file outside the sandbox of the agent.
    if meta.nlink() != 1 {
        let count = meta.nlink();
        return Err(ResultError::HardLinks { path, count });
    }
    if meta.len() > RESULT_LIMIT as u64 {
        return Err(ResultError::TooLarge(path));
    }
    let mut bytes = Vec::new();
    file.take(RESULT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error(&path))?;
    // The agent can write more bytes after the check of the size.
    if bytes.len() > RESULT_LIMIT {
        return Err(ResultError::TooLarge(path));
    }
    let modified = meta.modified().map_err(io_error(&path))?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), modified))
}

/// The error of the open of `path`, the result directory (`dir`) or the
/// result file `file`. The type of the entry gives the message. The open
/// alone decides what `bdm` reads.
fn open_error(path: &Path, file: &Path, errno: Errno, dir: bool) -> ResultError {
    if errno == Errno::NOENT {
        return ResultError::Missing(file.to_path_buf());
    }
    let path = path.to_path_buf();
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => ResultError::Link(path),
        Ok(meta) if dir && !meta.is_dir() => ResultError::NotDir(path),
        Ok(meta) if !dir && !meta.is_file() => ResultError::NotFile(path),
        _ => ResultError::Io {
            path,
            source: errno.into(),
        },
    }
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> ResultError + '_ {
    move |source| ResultError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Writes the untrusted text `text` without escape sequences and without
/// control characters other than the line break and the tab, as the status
/// detection reads a pane (ARCHITECTURE 8.6). The hidden characters go too
/// ([`strip_hidden`]): the agent of the caller can read them, and the
/// operator does not see them.
pub(crate) fn write_result(out: &mut impl Write, text: &str) -> io::Result<()> {
    out.write_all(strip_hidden(&strip_ansi(text)).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A temporary directory with an empty result directory in it.
    fn result_dir() -> (tempfile::TempDir, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("sessions/bdm-root-app-2/result");
        std::fs::create_dir_all(&dir).unwrap();
        (base, dir)
    }

    #[test]
    fn a_regular_file_gives_its_text() {
        let (_base, dir) = result_dir();
        let file = dir.join("result.md");
        std::fs::write(&file, "Two findings.\n\n- a\n\t- b\n").unwrap();
        assert_eq!(read_result(&dir).unwrap(), "Two findings.\n\n- a\n\t- b\n");
        // A new result replaces the file.
        std::fs::write(&file, "No findings.\n").unwrap();
        assert_eq!(read_result(&dir).unwrap(), "No findings.\n");
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        let expected = ("No findings.\n".to_owned(), time);
        assert_eq!(read_result_file(&dir).unwrap(), expected);
        // A file of exactly the limit is not too large.
        std::fs::write(&file, "x".repeat(RESULT_LIMIT)).unwrap();
        assert_eq!(read_result(&dir).unwrap().len(), RESULT_LIMIT);
        // Bytes that are not UTF-8 become U+FFFD.
        std::fs::write(&file, b"ok \xff\n").unwrap();
        assert_eq!(read_result(&dir).unwrap(), "ok \u{fffd}\n");
        // An empty file is an empty result.
        std::fs::write(&file, "").unwrap();
        assert_eq!(read_result(&dir).unwrap(), "");
    }

    #[test]
    fn a_missing_file_a_link_a_directory_and_a_large_file_fail() {
        let (base, dir) = result_dir();
        let file = dir.join("result.md");
        let error = |dir: &Path| read_result(dir).unwrap_err();

        let missing = error(&dir);
        assert!(matches!(&missing, ResultError::Missing(path) if *path == file));
        assert!(
            missing.to_string().ends_with(
                "result.md does not exist. The agent writes it when its work is complete"
            )
        );
        let other = base.path().join("sessions/other/result");
        let missing = error(&other);
        assert!(matches!(&missing, ResultError::Missing(path) if *path == other.join("result.md")));

        // A symbolic link to a file outside the sandbox.
        let secret = base.path().join("secret.txt");
        std::fs::write(&secret, "secret\n").unwrap();
        symlink(&secret, &file).unwrap();
        let link = error(&dir);
        assert!(matches!(&link, ResultError::Link(path) if *path == file));
        assert_eq!(
            link.to_string(),
            format!("{} is a symbolic link", file.display())
        );
        std::fs::remove_file(&file).unwrap();
        // A link to a directory is a link too.
        symlink(base.path(), &file).unwrap();
        assert!(matches!(error(&dir), ResultError::Link(_)));
        std::fs::remove_file(&file).unwrap();

        // A directory.
        std::fs::create_dir(&file).unwrap();
        let not_file = error(&dir);
        assert!(matches!(&not_file, ResultError::NotFile(path) if *path == file));
        assert!(
            not_file
                .to_string()
                .ends_with("result.md is not a regular file")
        );
        std::fs::remove_dir(&file).unwrap();

        // A file larger than 1 MiB.
        std::fs::write(&file, "x".repeat(RESULT_LIMIT + 1)).unwrap();
        let large = error(&dir);
        assert!(matches!(&large, ResultError::TooLarge(path) if *path == file));
        assert!(large.to_string().ends_with("is larger than 1048576 bytes"));
        std::fs::remove_file(&file).unwrap();

        // A hard link to a file outside the result directory.
        std::fs::hard_link(&secret, &file).unwrap();
        let linked = error(&dir);
        assert!(matches!(&linked, ResultError::HardLinks { count: 2, .. }));
        std::fs::remove_file(&file).unwrap();

        // A FIFO fails at once: the open does not wait for a writer.
        let status = std::process::Command::new("mkfifo")
            .arg(&file)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(matches!(error(&dir), ResultError::NotFile(_)));
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_link_or_a_file_in_place_of_the_result_directory_fails() {
        let (base, dir) = result_dir();
        let outside = base.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("result.md"), "secret\n").unwrap();
        std::fs::remove_dir(&dir).unwrap();
        symlink(&outside, &dir).unwrap();
        let link = read_result(&dir).unwrap_err();
        assert!(
            matches!(&link, ResultError::Link(path) if *path == dir),
            "{link:?}"
        );
        std::fs::remove_file(&dir).unwrap();
        std::fs::write(&dir, "file\n").unwrap();
        let not_dir = read_result(&dir).unwrap_err();
        assert!(
            matches!(&not_dir, ResultError::NotDir(path) if *path == dir),
            "{not_dir:?}"
        );
    }

    #[test]
    fn an_escape_sequence_in_the_result_does_not_reach_the_output() {
        let (_base, dir) = result_dir();
        let text = "\u{1b}]0;new title\u{7}Result:\u{1b}[2J \u{1b}[31mred\u{1b}[0m\r\n\
                    \tdone\u{7}\u{9b}31m\u{1b}P1;2q\u{1b}\\\n";
        std::fs::write(dir.join("result.md"), text).unwrap();
        let mut out = Vec::new();
        write_result(&mut out, &read_result(&dir).unwrap()).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out, "Result: red\n\tdone\n");
        assert!(
            out.chars()
                .all(|c| !c.is_control() || c == '\n' || c == '\t'),
            "{out:?}"
        );
    }

    #[test]
    fn a_hidden_character_in_the_result_does_not_reach_the_output() {
        let written = |text: &str| {
            let mut out = Vec::new();
            write_result(&mut out, text).unwrap();
            String::from_utf8(out).unwrap()
        };
        // Direction marks, zero-width characters and tag characters.
        for c in [
            '\u{202a}',
            '\u{202e}',
            '\u{2066}',
            '\u{2069}',
            '\u{200e}',
            '\u{200f}',
            '\u{61c}',
            '\u{200b}',
            '\u{200c}',
            '\u{200d}',
            '\u{2060}',
            '\u{feff}',
            '\u{e0000}',
            '\u{e0041}',
            '\u{e007f}',
        ] {
            assert_eq!(written(&format!("a{c}b\n")), "ab\n", "{c:?}");
        }
        // A line separator and a paragraph separator are line breaks.
        assert_eq!(written("a\u{2028}b\u{2029}c\n"), "a\nb\nc\n");
        // Text in other scripts does not change.
        let text = "Готово: ошибок нет.\n\t完了。问题：无。\n한국어 é ✅\n";
        assert_eq!(written(text), text);
    }
}
