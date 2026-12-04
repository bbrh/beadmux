//! Integration tests of `BdCli` with a fake `bd` shell script.

#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bdd_beads::{BdCli, BdCliConfig, BeadId, BeadsClient, BeadsError, DepKind};
use tempfile::TempDir;

/// The time limit of tests that do not measure the timeout. It is large,
/// because the tests of all crates can run at the same time.
const GENEROUS_TIMEOUT: Duration = Duration::from_secs(60);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Returns the fake `bd` program that all tests share.
///
/// macOS checks each new executable at its first start, and these checks
/// take seconds under load. So there is one program, and each test gives
/// its behavior in `body.sh` in its working directory. `sh` only reads
/// `body.sh`, so no check occurs for it.
fn fake_program() -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("bdd-beads-fake-bd");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bd");
        let script = format!(
            "#!/bin/sh\nD=$(pwd -P)\nF='{}'\necho \"$BEADS_DIR|$*\" >> \"$D/calls.log\"\n. \"$D/body.sh\"\n",
            fixtures().display(),
        );
        if std::fs::read_to_string(&path).ok().as_deref() != Some(script.as_str()) {
            let tmp = dir.join(format!("bd.{}.tmp", std::process::id()));
            std::fs::write(&tmp, &script).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&tmp, &path).unwrap();
        }
        path
    })
}

/// A test directory for the fake `bd`. Each run appends
/// `<BEADS_DIR>|<args>` to `calls.log`, then runs `body.sh`.
struct FakeBd {
    dir: TempDir,
}

impl FakeBd {
    fn new(body: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("body.sh"), body).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn config(&self) -> BdCliConfig {
        BdCliConfig {
            program: fake_program().to_path_buf(),
            beads_dir: Some(self.path(".beads")),
            working_dir: Some(self.dir.path().to_path_buf()),
            timeout: GENEROUS_TIMEOUT,
            lock_retry_delays: [10, 20, 40]
                .into_iter()
                .map(Duration::from_millis)
                .collect(),
        }
    }

    fn client(&self) -> BdCli {
        BdCli::new(self.config())
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn calls_of(&self, subcommand: &str) -> usize {
        let prefix = format!("{subcommand} ");
        self.calls()
            .iter()
            .filter(|c| {
                c.split_once('|')
                    .is_some_and(|(_, args)| args.starts_with(&prefix))
            })
            .count()
    }

    /// Waits until `subcommand` started `n` times.
    async fn wait_for_calls(&self, subcommand: &str, n: usize) {
        let deadline = Instant::now() + GENEROUS_TIMEOUT;
        while self.calls_of(subcommand) < n {
            assert!(Instant::now() < deadline, "bd {subcommand} did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

const WARNING: &str = "echo 'warning: beads.role not configured (GH#2950).' >&2\necho '  Fix: git config beads.role maintainer' >&2";

fn success_script() -> String {
    format!(
        r#"{WARNING}
case "$1" in
  list) cat "$F/list.json" ;;
  show) cat "$F/show_blocked.json" ;;
  comments) cat "$F/comments.json" ;;
  where) cat "$F/where.json" ;;
  version) cat "$F/version.json" ;;
  *) echo "unknown command" >&2; exit 2 ;;
esac"#
    )
}

#[tokio::test]
async fn success_parses_output_and_passes_argv_and_beads_dir() {
    let bd = FakeBd::new(&success_script());
    let client = bd.client();

    assert_eq!(client.list_all().await.unwrap().len(), 15);
    let detail = client.show(&BeadId::from("ws1-ofc.2")).await.unwrap();
    assert!(
        detail
            .dependencies
            .iter()
            .any(|d| d.kind == DepKind::Blocks)
    );
    assert_eq!(
        client
            .comments(&BeadId::from("ws1-nz6"))
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        client.where_info().await.unwrap().prefix.as_deref(),
        Some("ws1")
    );
    assert_eq!(client.version().await.unwrap().version, "1.0.5");

    let beads_dir = bd.path(".beads").display().to_string();
    let expected: Vec<String> = [
        "list --all --limit 0 --json",
        "show --json -- ws1-ofc.2",
        "comments --json -- ws1-nz6",
        "where --json",
        "version --json",
    ]
    .iter()
    .map(|args| format!("{beads_dir}|{args}"))
    .collect();
    assert_eq!(bd.calls(), expected);
}

#[tokio::test]
async fn show_returns_not_found_for_a_missing_bead() {
    let bd =
        FakeBd::new("cat \"$F/show_missing.json\"\ncat \"$F/show_missing.stderr\" >&2\nexit 1");
    let err = bd
        .client()
        .show(&BeadId::from("ws1-nope"))
        .await
        .unwrap_err();
    assert_eq!(err, BeadsError::NotFound(BeadId::from("ws1-nope")));
}

#[tokio::test]
async fn show_of_an_unexpected_bead_is_not_found() {
    let bd = FakeBd::new("cat \"$F/show_blocked.json\"");
    let err = bd
        .client()
        .show(&BeadId::from("ws1-other"))
        .await
        .unwrap_err();
    assert_eq!(err, BeadsError::NotFound(BeadId::from("ws1-other")));
}

#[tokio::test]
async fn non_zero_exit_reports_code_and_stderr() {
    let bd = FakeBd::new(&format!(
        "{WARNING}\necho 'Error: something broke' >&2\nexit 3"
    ));
    let err = bd.client().list_all().await.unwrap_err();
    let BeadsError::Failed {
        command,
        code,
        message,
        stderr,
    } = err
    else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(command, "list --all --limit 0 --json");
    assert_eq!(code, Some(3));
    assert_eq!(message, "Error: something broke");
    assert!(stderr.contains("warning: beads.role"));
    assert!(stderr.contains("something broke"));
}

#[tokio::test]
async fn no_workspace_is_reported() {
    let bd = FakeBd::new("cat \"$F/where_no_workspace.json\"\nexit 1");
    let err = bd.client().where_info().await.unwrap_err();
    assert!(matches!(err, BeadsError::NoWorkspace { .. }), "{err:?}");
}

#[tokio::test]
async fn bad_json_gives_a_parse_error_with_excerpt() {
    let bd = FakeBd::new("echo 'this is not json'");
    let err = bd.client().list_all().await.unwrap_err();
    let BeadsError::Parse { excerpt, .. } = err else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(excerpt, "this is not json");
}

#[tokio::test]
async fn missing_program_is_not_installed() {
    let dir = tempfile::tempdir().unwrap();
    let client = BdCli::new(BdCliConfig {
        program: dir.path().join("no-such-bd"),
        ..BdCliConfig::default()
    });
    let err = client.version().await.unwrap_err();
    assert!(matches!(err, BeadsError::NotInstalled { .. }), "{err:?}");
}

#[tokio::test]
async fn timeout_stops_the_process() {
    let bd = FakeBd::new(
        r#"case "$1" in
  version) cat "$F/version.json" ;;
  *) sleep 3; touch "$D/finished"; echo '[]' ;;
esac"#,
    );
    // The first start of the program can be slow. It must not count in the
    // short timeout below.
    bd.client().version().await.unwrap();
    let client = BdCli::new(BdCliConfig {
        timeout: Duration::from_millis(300),
        ..bd.config()
    });
    let started = Instant::now();
    let err = client.list_all().await.unwrap_err();
    assert!(matches!(err, BeadsError::Timeout { .. }), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "the result came before the end of the script"
    );
    assert_eq!(bd.calls_of("list"), 1, "no retry after a timeout");

    tokio::time::sleep_until((started + Duration::from_secs(4)).into()).await;
    assert!(!bd.path("finished").exists(), "the process was stopped");
}

#[tokio::test]
async fn lock_error_is_retried() {
    let bd = FakeBd::new(
        r#"n=$(cat "$D/count" 2>/dev/null || echo 0)
n=$((n + 1))
echo $n > "$D/count"
if [ "$n" -le 2 ]; then echo 'Error: database is locked' >&2; exit 1; fi
cat "$F/list.json""#,
    );
    assert_eq!(bd.client().list_all().await.unwrap().len(), 15);
    assert_eq!(bd.calls_of("list"), 3);
}

#[tokio::test]
async fn lock_error_after_all_retries_is_locked() {
    let bd = FakeBd::new("echo 'Error: database is locked' >&2\nexit 1");
    let err = bd.client().list_all().await.unwrap_err();
    assert!(matches!(err, BeadsError::Locked { .. }), "{err:?}");
    assert_eq!(bd.calls_of("list"), 4, "one run and three retries");
}

#[tokio::test]
async fn other_errors_are_not_retried() {
    let bd = FakeBd::new("echo 'Error: bad flag' >&2\nexit 1");
    assert!(bd.client().list_all().await.is_err());
    assert_eq!(bd.calls_of("list"), 1);
}

/// The script records an overlap when two runs are active at the same time.
fn slow_script() -> String {
    format!(
        r#"if ! mkdir "$D/running" 2>/dev/null; then echo overlap >> "$D/overlap.log"; fi
sleep 0.3
rmdir "$D/running" 2>/dev/null
{}"#,
        success_script()
    )
}

/// Like `slow_script`, but `show` waits until the file `release` exists.
fn gated_script() -> String {
    format!(
        r#"if ! mkdir "$D/running" 2>/dev/null; then echo overlap >> "$D/overlap.log"; fi
if [ "$1" = show ]; then
  i=0
  while [ ! -e "$D/release" ] && [ "$i" -lt 1200 ]; do sleep 0.05; i=$((i + 1)); done
fi
rmdir "$D/running" 2>/dev/null
{}"#,
        success_script()
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_requests_in_the_queue_are_merged() {
    let bd = FakeBd::new(&gated_script());
    let client = bd.client();

    let busy = {
        let client = client.clone();
        tokio::spawn(async move { client.show(&BeadId::from("ws1-ofc.2")).await })
    };
    bd.wait_for_calls("show", 1).await;
    // `join!` polls each `list_all` once before `release` makes the file, so
    // all five requests wait in the queue behind `show`.
    let release = async {
        tokio::task::yield_now().await;
        std::fs::write(bd.path("release"), "").unwrap();
    };
    let (a, b, c, d, e, ()) = tokio::join!(
        client.list_all(),
        client.list_all(),
        client.list_all(),
        client.list_all(),
        client.list_all(),
        release,
    );
    assert!(busy.await.unwrap().is_ok());
    for result in [a, b, c, d, e] {
        assert_eq!(result.unwrap().len(), 15);
    }
    assert_eq!(bd.calls_of("list"), 1, "five requests, one run");

    client.list_all().await.unwrap();
    assert_eq!(bd.calls_of("list"), 2, "a later request runs again");
    assert!(!bd.path("overlap.log").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_one_process_runs_at_a_time() {
    let bd = FakeBd::new(&slow_script());
    let client = bd.client();
    let ids = ["a", "b", "c"];
    let handles: Vec<_> = ids
        .iter()
        .map(|id| {
            let client = client.clone();
            let id = BeadId::from(*id);
            tokio::spawn(async move { client.comments(&id).await })
        })
        .collect();
    let version = client.version().await;
    for handle in handles {
        assert!(handle.await.unwrap().is_ok());
    }
    assert!(version.is_ok());
    assert_eq!(bd.calls().len(), 4);
    assert!(
        !bd.path("overlap.log").exists(),
        "two bd processes ran at the same time"
    );
}

#[tokio::test]
async fn discover_sets_beads_dir_from_where() {
    let bd = FakeBd::new(&success_script());
    let (client, info) = BdCli::discover(BdCliConfig {
        beads_dir: None,
        ..bd.config()
    })
    .await
    .unwrap();
    assert_eq!(info.path, PathBuf::from("/home/test/project/.beads"));
    assert_eq!(client.config().beads_dir, Some(info.path.clone()));
    client.version().await.unwrap();
    let last = bd.calls().pop().unwrap();
    assert_eq!(last, "/home/test/project/.beads|version --json");
}
