//! A scripted validation session for the tests of a voyage.

use std::path::{Path, PathBuf};

/// The check that [`fake_validator`] knows, for `[[delegate.checks]]`.
pub const HEADER_CHECK: &str = "[[delegate.checks]]\nname = \"test\"\n\
     command = [\"grep\", \"-q\", \"header\", \"export.txt\"]\n";

/// The content of [`fake_validator`]. `$1` is the result directory of the session.
const FAKE_VALIDATOR: &str = r#"#!/bin/sh
field() { sed -n "s/^.*\"$1\": *\"\([^\"]*\)\".*$/\1/p" "$2/checks-request.json" | head -n 1; }
cd "$(field worktree "$1")" || exit 1
grep -q header export.txt
code=$?
report='{"version": 1, "run": "%s", "commit": "%s", "complete": true, "checks": [{"name": "test",
  "command": ["grep", "-q", "header", "export.txt"], "exit": "code", "code": %s}]}'
printf "$report" "$(field run "$1")" "$(field commit "$1")" "$code" > "$1/checks.json"
"#;

/// Writes a script `validator.sh` in the directory `dir` and returns its path.
///
/// The script stands for `bdm run-checks`, which refuses to run outside a sandbox,
/// and a test has none. It does [`HEADER_CHECK`] in the worktree of the request and
/// writes the report with the exit code. It reads no plan of the session and does
/// not call `bdm`, so a test with it proves nothing about the real runner.
pub fn fake_validator(dir: &Path) -> PathBuf {
    let path = dir.join("validator.sh");
    crate::write_executable(&path, FAKE_VALIDATOR);
    path
}
