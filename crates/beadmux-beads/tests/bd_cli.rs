//! Integration tests of `BdCli` with a fake `bd` shell script.

#![cfg(test)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use beadmux_beads::{
    BdCli, BdCliConfig, BeadEdit, BeadId, BeadStatus, BeadsClient, BeadsError, DepKind, Journal,
    JournalEvent, JournalRecord, JournalStop, NewBead,
};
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
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("beadmux-beads-fake-bd");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bd");
        let script = format!(
            "#!/bin/sh\nD=$(pwd -P)\nF='{}'\necho \"$BEADS_DIR|$*\" >> \"$D/calls.log\"\n. \"$D/body.sh\"\n",
            fixtures().display(),
        );
        if std::fs::read_to_string(&path).ok().as_deref() != Some(script.as_str()) {
            let tmp = dir.join(format!("bd.{}.tmp", std::process::id()));
            beadmux_testutil::write_executable(&tmp, &script);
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
    // The output of bd 1.0.5 and of bd 1.3.4.
    for fixture in ["show_missing", "show_missing_v1_3"] {
        let bd = FakeBd::new(&format!(
            "cat \"$F/{fixture}.json\"\ncat \"$F/{fixture}.stderr\" >&2\nexit 1"
        ));
        let err = bd
            .client()
            .show(&BeadId::from("ws1-nope"))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            BeadsError::NotFound(BeadId::from("ws1-nope")),
            "{fixture}"
        );
    }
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
async fn add_comment_puts_the_id_and_the_text_after_the_separator() {
    let bd = FakeBd::new(
        r#"case "$4" in
  ws1-nope) echo 'Error: issue ws1-nope not found' >&2; exit 1 ;;
  *) printf '%s\n' "$5" > "$D/text" ;;
esac"#,
    );
    let client = bd.client();
    client
        .add_comment(&BeadId::from("ws1-nz6"), "-PR: https://x.test/pull/1")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(bd.path("text")).unwrap(),
        "-PR: https://x.test/pull/1\n"
    );
    let beads_dir = bd.path(".beads").display().to_string();
    assert_eq!(
        bd.calls(),
        [format!(
            "{beads_dir}|comments add -- ws1-nz6 -PR: https://x.test/pull/1"
        )]
    );
    let err = client
        .add_comment(&BeadId::from("ws1-nope"), "x")
        .await
        .unwrap_err();
    assert_eq!(err, BeadsError::NotFound(BeadId::from("ws1-nope")));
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

/// Answers the writes and `ready`. Each run also writes its argv elements,
/// each one in brackets, as one line of `argv.log`.
fn write_script() -> String {
    format!(
        r#"{WARNING}
for a in "$@"; do printf '[%s]' "$a"; done >> "$D/argv.log"
echo >> "$D/argv.log"
case "$1" in
  ready) cat "$F/ready.json" ;;
  update) echo "Updated issue" ;;
  close) echo "Closed" ;;
  reopen) echo "Reopened" ;;
  create) cat "$F/create.json" ;;
  *) echo "unknown command" >&2; exit 2 ;;
esac"#
    )
}

fn argv_log(bd: &FakeBd) -> Vec<String> {
    std::fs::read_to_string(bd.path("argv.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn ready_parses_the_real_output() {
    let bd = FakeBd::new(&write_script());
    let ready = bd.client().ready().await.unwrap();
    let ids: Vec<&str> = ready.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(ids, ["t-6s1", "t-bfg", "t-xvx", "t-bfg.1"]);
    assert_eq!(argv_log(&bd), ["[ready][--limit][0][--json]"]);
}

#[tokio::test]
async fn writes_pass_the_id_after_a_double_dash() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let id = BeadId::from("t-1");
    client.claim(&id).await.unwrap();
    client.set_status(&id, BeadStatus::Open).await.unwrap();
    client
        .set_status(&id, BeadStatus::InProgress)
        .await
        .unwrap();
    client.set_status(&id, BeadStatus::Blocked).await.unwrap();
    client.set_status(&id, BeadStatus::Deferred).await.unwrap();
    client.close(&id, "  Done, see PR #4 ").await.unwrap();
    client.close(&id, "-x --y").await.unwrap();
    client.reopen(&id).await.unwrap();
    assert_eq!(
        argv_log(&bd),
        [
            "[update][--claim][--][t-1]",
            "[update][--status][open][--][t-1]",
            "[update][--status][in_progress][--][t-1]",
            "[update][--status][blocked][--][t-1]",
            "[update][--status][deferred][--][t-1]",
            "[close][--reason=Done, see PR #4][--][t-1]",
            "[close][--reason=-x --y][--][t-1]",
            "[reopen][--][t-1]",
        ]
    );
    let beads_dir = bd.path(".beads").display().to_string();
    assert!(bd.calls().iter().all(|c| c.starts_with(&beads_dir)));
}

#[tokio::test]
async fn a_write_of_more_than_one_bead_is_one_process_with_all_ids() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let ids = [
        BeadId::from("t-1"),
        BeadId::from("-t 2"),
        BeadId::from("t-3"),
    ];
    client.claim_all(&ids).await.unwrap();
    client
        .set_status_all(&ids, BeadStatus::Blocked)
        .await
        .unwrap();
    client.close_all(&ids, " Done ").await.unwrap();
    client.close_all(&ids, "").await.unwrap();
    client.reopen_all(&ids).await.unwrap();
    assert_eq!(
        argv_log(&bd),
        [
            "[update][--claim][--][t-1][-t 2][t-3]",
            "[update][--status][blocked][--][t-1][-t 2][t-3]",
            "[close][--reason=Done][--][t-1][-t 2][t-3]",
            "[close][--][t-1][-t 2][t-3]",
            "[reopen][--][t-1][-t 2][t-3]",
        ]
    );
}

#[tokio::test]
async fn a_write_of_no_beads_runs_no_process() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    client.claim_all(&[]).await.unwrap();
    client.set_status_all(&[], BeadStatus::Open).await.unwrap();
    client.close_all(&[], "x").await.unwrap();
    client.reopen_all(&[]).await.unwrap();
    assert!(bd.calls().is_empty(), "no bd process");
}

#[tokio::test]
async fn a_write_that_fails_for_some_beads_names_them() {
    let bd = FakeBd::new("cat \"$F/update_some_failed.stderr\" >&2\nexit 1");
    let ids = ["t-cr8", "t-13l", "t-nope", "t-puw"].map(BeadId::from);
    let err = bd.client().claim_all(&ids).await.unwrap_err();
    // The error is not `NotFound`: `bd` changed the other beads.
    let BeadsError::Failed {
        command, message, ..
    } = &err
    else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(command, "update --claim -- t-cr8 t-13l t-nope t-puw");
    assert_eq!(
        message,
        "Error: 2 of 4 issues failed to update \
         t-13l: updating issue: issue not claimable: status closed \
         t-nope: resolving issue: no issue found matching \"t-nope\" \
         Error updating t-13l: issue not claimable: status closed \
         Error resolving t-nope: no issue found matching \"t-nope\""
    );
    assert_eq!(bd.calls().len(), 1, "no retry and no check");
}

#[tokio::test]
async fn close_with_a_blank_reason_gives_no_reason_flag() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let id = BeadId::from("t-1");
    client.close(&id, "").await.unwrap();
    client.close(&id, " \t ").await.unwrap();
    assert_eq!(argv_log(&bd), ["[close][--][t-1]", "[close][--][t-1]"]);
}

#[tokio::test]
async fn set_status_refuses_closed_and_other_without_bd() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let id = BeadId::from("t-1");
    for status in [BeadStatus::Closed, BeadStatus::Other] {
        assert_eq!(
            client.set_status(&id, status).await,
            Err(BeadsError::StatusNotAllowed(status))
        );
    }
    assert!(bd.calls().is_empty(), "no bd process");
}

#[tokio::test]
async fn writes_of_an_unknown_bead_are_not_found() {
    let bd = FakeBd::new(
        r#"case "$1" in
  update) cat "$F/update_missing.stderr" >&2 ;;
  close) cat "$F/close_missing.stderr" >&2 ;;
  reopen) cat "$F/reopen_missing.stderr" >&2 ;;
esac
exit 1"#,
    );
    let client = bd.client();
    let id = BeadId::from("t-nope");
    let not_found = Err(BeadsError::NotFound(id.clone()));
    assert_eq!(client.claim(&id).await, not_found);
    assert_eq!(client.set_status(&id, BeadStatus::Blocked).await, not_found);
    assert_eq!(client.close(&id, "x").await, not_found);
    assert_eq!(client.reopen(&id).await, not_found);
    assert_eq!(bd.calls().len(), 4, "no retry and no check");
}

#[tokio::test]
async fn create_passes_each_flag_and_its_value_as_one_element() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let child = NewBead {
        title: " -x --y ".to_owned(),
        issue_type: "task".to_owned(),
        priority: 3,
        parent: Some(BeadId::from("t-g11")),
        description: " -d line1\nline2 ".to_owned(),
        design: "-g".to_owned(),
        acceptance_criteria: " -a ".to_owned(),
        notes: "-n".to_owned(),
        assignee: " -u ".to_owned(),
        labels: vec![
            " b ".to_owned(),
            "a\"q,r".to_owned(),
            " ".to_owned(),
            "b".to_owned(),
        ],
        metadata: [("bdm_promote".to_owned(), "main".to_owned())].into(),
    };
    assert_eq!(client.create(&child).await, Ok(BeadId::from("t-g11.1")));
    let root = NewBead {
        issue_type: "epic".to_owned(),
        priority: 0,
        ..NewBead::task("Root")
    };
    client.create(&root).await.unwrap();
    assert_eq!(
        argv_log(&bd),
        [
            "[create][--title=-x --y][--type=task][--priority=3][--parent=t-g11]\
             [--description=-d line1",
            "line2][--design=-g][--acceptance=-a][--notes=-n][--assignee=-u]\
             [--labels=\"a\"\"q,r\"][--labels=\"b\"]\
             [--metadata={\"bdm_promote\":\"main\"}][--json]",
            "[create][--title=Root][--type=epic][--priority=0][--json]",
        ]
    );
    let beads_dir = bd.path(".beads").display().to_string();
    let calls = bd.calls();
    // The line break of the description also splits the call log.
    assert_eq!(
        calls.iter().filter(|c| c.starts_with(&beads_dir)).count(),
        2,
        "{calls:?}"
    );
}

#[tokio::test]
async fn create_refuses_bad_fields_without_bd() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let no_type = NewBead {
        issue_type: " ".to_owned(),
        ..NewBead::task("T")
    };
    let low = NewBead {
        priority: 5,
        ..NewBead::task("T")
    };
    for bead in [NewBead::task(" \t"), no_type, low] {
        let result = client.create(&bead).await;
        assert!(
            matches!(result, Err(BeadsError::InvalidNewBead(_))),
            "{bead:?}: {result:?}"
        );
    }
    assert!(bd.calls().is_empty(), "no bd process");
}

#[tokio::test]
async fn create_reports_an_unknown_parent_and_an_unknown_type() {
    let bd = FakeBd::new(
        r#"case "$*" in
  *--parent=*) cat "$F/create_missing_parent.stderr" >&2 ;;
  *) cat "$F/create_bad_type.json" ;;
esac
exit 1"#,
    );
    let client = bd.client();
    let orphan = NewBead {
        parent: Some(BeadId::from("t-nope")),
        ..NewBead::task("T")
    };
    assert_eq!(
        client.create(&orphan).await,
        Err(BeadsError::NotFound(BeadId::from("t-nope")))
    );
    let odd = NewBead {
        issue_type: "nope".to_owned(),
        ..NewBead::task("T")
    };
    let err = client.create(&odd).await.unwrap_err();
    let BeadsError::Failed { message, .. } = &err else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(
        message,
        "validation failed: validation failed for issue : invalid issue type: nope"
    );
}

#[tokio::test]
async fn edit_passes_each_flag_and_its_value_as_one_element() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let id = BeadId::from("t-1");
    let all = BeadEdit {
        title: Some(" -x --y ".to_owned()),
        issue_type: Some("bug".to_owned()),
        status: Some(BeadStatus::Deferred),
        priority: Some(0),
        parent: Some(Some(BeadId::from("t-g11"))),
        description: Some(" -d line1\nline2 ".to_owned()),
        design: Some("-g".to_owned()),
        acceptance_criteria: Some(" -a ".to_owned()),
        notes: Some("-n".to_owned()),
        assignee: Some(" -u ".to_owned()),
        labels: Some(vec!["b".to_owned(), " a\"q ".to_owned()]),
        metadata: [
            ("bdm_promote".to_owned(), Some("a=b".to_owned())),
            ("old".to_owned(), None),
        ]
        .into(),
    };
    client.edit(&id, &all).await.unwrap();
    let remove = BeadEdit {
        parent: Some(None),
        description: Some(" ".to_owned()),
        design: Some(String::new()),
        acceptance_criteria: Some(String::new()),
        notes: Some(String::new()),
        assignee: Some(" ".to_owned()),
        labels: Some(vec![" ".to_owned()]),
        ..BeadEdit::default()
    };
    client.edit(&id, &remove).await.unwrap();
    let priority = BeadEdit {
        priority: Some(4),
        ..BeadEdit::default()
    };
    client.edit(&id, &priority).await.unwrap();
    assert_eq!(
        argv_log(&bd),
        [
            "[update][--title=-x --y][--type=bug][--status=deferred][--priority=0]\
             [--parent=t-g11][--description=-d line1",
            "line2][--design=-g][--acceptance=-a][--notes=-n][--assignee=-u]\
             [--set-labels=\"a\"\"q\"][--set-labels=\"b\"]\
             [--set-metadata=bdm_promote=a=b][--unset-metadata=old][--][t-1]",
            "[update][--parent=][--description=][--design=][--acceptance=][--notes=]\
             [--assignee=][--set-labels=][--][t-1]",
            "[update][--priority=4][--][t-1]",
        ]
    );
}

#[tokio::test]
async fn edit_refuses_bad_changes_without_bd() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let blank_title = BeadEdit {
        title: Some(" \t".to_owned()),
        ..BeadEdit::default()
    };
    let blank_type = BeadEdit {
        issue_type: Some(" ".to_owned()),
        ..BeadEdit::default()
    };
    let low = BeadEdit {
        priority: Some(5),
        ..BeadEdit::default()
    };
    for edit in [BeadEdit::default(), blank_title, blank_type, low] {
        let result = client.edit(&BeadId::from("t-1"), &edit).await;
        assert!(
            matches!(result, Err(BeadsError::InvalidEdit(_))),
            "{edit:?}: {result:?}"
        );
    }
    for status in [BeadStatus::Closed, BeadStatus::Other] {
        let edit = BeadEdit {
            title: Some("T".to_owned()),
            status: Some(status),
            ..BeadEdit::default()
        };
        assert_eq!(
            client.edit(&BeadId::from("t-1"), &edit).await,
            Err(BeadsError::StatusNotAllowed(status))
        );
    }
    assert!(bd.calls().is_empty(), "no bd process");
}

#[tokio::test]
async fn edit_reports_an_unknown_parent_and_an_unknown_bead() {
    let bd = FakeBd::new(
        r#"case "$*" in
  *--parent=*) cat "$F/update_missing_parent.stderr" >&2 ;;
  *) cat "$F/update_missing.stderr" >&2 ;;
esac
exit 1"#,
    );
    let client = bd.client();
    let orphan = BeadEdit {
        parent: Some(Some(BeadId::from("t-nope"))),
        ..BeadEdit::default()
    };
    assert_eq!(
        client.edit(&BeadId::from("t-7pi.1"), &orphan).await,
        Err(BeadsError::NotFound(BeadId::from("t-nope")))
    );
    let title = BeadEdit {
        title: Some("T".to_owned()),
        ..BeadEdit::default()
    };
    let missing = BeadId::from("t-nope");
    assert_eq!(
        client.edit(&missing, &title).await,
        Err(BeadsError::NotFound(missing))
    );
    assert_eq!(bd.calls().len(), 2, "no retry and no check");
}

#[tokio::test]
async fn refused_claim_is_a_failure() {
    let bd = FakeBd::new("cat \"$F/claim_closed.stderr\" >&2\nexit 1");
    let err = bd.client().claim(&BeadId::from("t-6s1")).await.unwrap_err();
    let BeadsError::Failed { message, .. } = &err else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(
        message,
        "Error claiming t-6s1: issue not claimable: status closed"
    );
}

#[tokio::test]
async fn claim_unassigned_passes_the_conditions_and_the_id_after_a_double_dash() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    let claimed = client
        .claim_unassigned(&BeadId::from("t-1"), " alice ")
        .await;
    assert_eq!(claimed, Ok(true));
    let claimed = client
        .claim_unassigned(&BeadId::from("-t 2"), "-u bob")
        .await;
    assert_eq!(claimed, Ok(true));
    assert_eq!(
        argv_log(&bd),
        [
            "[update][--if-assignee][][--if-status][open][--assignee][alice]\
             [--status][in_progress][--][t-1]",
            "[update][--if-assignee][][--if-status][open][--assignee][-u bob]\
             [--status][in_progress][--][-t 2]",
        ]
    );
    assert_eq!(bd.calls().len(), 2, "one bd process for each claim");
}

#[tokio::test]
async fn claim_unassigned_refuses_a_blank_assignee_without_bd() {
    let bd = FakeBd::new(&write_script());
    let client = bd.client();
    for assignee in ["", " \t"] {
        let result = client
            .claim_unassigned(&BeadId::from("t-1"), assignee)
            .await;
        assert!(
            matches!(result, Err(BeadsError::InvalidEdit(_))),
            "{assignee:?}: {result:?}"
        );
    }
    assert!(bd.calls().is_empty(), "no bd process");
}

#[tokio::test]
async fn claim_unassigned_is_false_only_for_the_exit_code_13() {
    let id = BeadId::from("t-1");
    // The stderr of bd 1.3.4 for a bead that has an assignee.
    let bd = FakeBd::new("cat \"$F/update_condition_failed.stderr\" >&2\nexit 13");
    assert_eq!(bd.client().claim_unassigned(&id, "alice").await, Ok(false));
    assert_eq!(bd.calls().len(), 1, "no retry and no check");

    // The same text with the exit code 1 is an error.
    let bd = FakeBd::new("cat \"$F/update_condition_failed.stderr\" >&2\nexit 1");
    let err = bd
        .client()
        .claim_unassigned(&id, "alice")
        .await
        .unwrap_err();
    let BeadsError::Failed { code, message, .. } = &err else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(*code, Some(1));
    assert!(message.contains("assignee mismatch"), "{message}");
    assert_eq!(bd.calls().len(), 1, "no retry and no check");

    let bd = FakeBd::new("cat \"$F/update_missing.stderr\" >&2\nexit 1");
    let missing = BeadId::from("t-nope");
    assert_eq!(
        bd.client().claim_unassigned(&missing, "alice").await,
        Err(BeadsError::NotFound(missing))
    );
}

#[tokio::test]
async fn release_claim_passes_the_conditions_and_is_false_for_the_exit_code_13() {
    let bd = FakeBd::new(&write_script());
    let id = BeadId::from("t-1");
    assert_eq!(bd.client().release_claim(&id, " -u bob ").await, Ok(true));
    assert_eq!(
        argv_log(&bd),
        [
            "[update][--if-assignee=-u bob][--if-status=in_progress][--assignee=][--status=open][--][t-1]"
        ]
    );

    let bd = FakeBd::new("exit 13");
    assert_eq!(bd.client().release_claim(&id, "alice").await, Ok(false));
    let bd = FakeBd::new("exit 1");
    assert!(bd.client().release_claim(&id, "alice").await.is_err());
    let blank = bd.client().release_claim(&id, " ").await;
    assert!(
        matches!(blank, Err(BeadsError::InvalidEdit(_))),
        "{blank:?}"
    );
}

#[tokio::test]
async fn set_in_progress_passes_the_conditions_and_is_false_for_the_exit_code_13() {
    let bd = FakeBd::new(&write_script());
    let id = BeadId::from("t-1");
    for (from, assignee) in [
        (BeadStatus::Closed, Some("-u bob")),
        (BeadStatus::Open, None),
    ] {
        let done = bd.client().set_in_progress(&id, from, assignee).await;
        assert_eq!(done, Ok(true));
    }
    assert_eq!(
        argv_log(&bd),
        [
            "[update][--if-assignee=-u bob][--if-status=closed][--status=in_progress][--][t-1]",
            "[update][--if-assignee=][--if-status=open][--status=in_progress][--][t-1]",
        ]
    );

    let bd = FakeBd::new("exit 13");
    let refused = bd
        .client()
        .set_in_progress(&id, BeadStatus::Closed, Some("alice"))
        .await;
    assert_eq!(refused, Ok(false));
    let bd = FakeBd::new("exit 1");
    let failed = bd
        .client()
        .set_in_progress(&id, BeadStatus::Closed, Some("alice"))
        .await;
    assert!(failed.is_err());
}

/// Answers `show` with `show-<id>.json` and accepts `bd dep add`. Each run
/// also writes its argv elements, as [`write_script`] does.
const DEPENDENCY_SCRIPT: &str = r#"for a in "$@"; do printf '[%s]' "$a"; done >> "$D/argv.log"
echo >> "$D/argv.log"
case "$1" in
  show) cat "$D/show-$4.json" ;;
  dep) echo "Added dependency" ;;
  *) echo "unknown command" >&2; exit 2 ;;
esac"#;

/// Writes the `show` output of the open bead `id`, for a script that
/// prints `show-<id>.json`.
fn write_show(bd: &FakeBd, id: &str) {
    let show = show_json("open", None).replace(r#""t-1""#, &format!("{id:?}"));
    std::fs::write(bd.path(&format!("show-{id}.json")), show).unwrap();
}

#[tokio::test]
async fn add_dependency_reads_the_blocker_and_passes_the_ids_after_a_double_dash() {
    let bd = FakeBd::new(DEPENDENCY_SCRIPT);
    write_show(&bd, "-t 2");
    let (bead, blocker) = (BeadId::from("-t 1"), BeadId::from("-t 2"));
    bd.client().add_dependency(&bead, &blocker).await.unwrap();
    assert_eq!(
        argv_log(&bd),
        ["[show][--json][--][-t 2]", "[dep][add][--][-t 1][-t 2]"]
    );
    let beads_dir = bd.path(".beads").display().to_string();
    assert!(bd.calls().iter().all(|c| c.starts_with(&beads_dir)));
}

#[tokio::test]
async fn add_dependency_of_an_unknown_bead_is_not_found() {
    // An unknown blocker: `bd dep add` does not run.
    let bd = FakeBd::new(
        "cat \"$F/show_missing_v1_3.json\"\ncat \"$F/show_missing_v1_3.stderr\" >&2\nexit 1",
    );
    let blocker = BeadId::from("ws1-nope");
    assert_eq!(
        bd.client()
            .add_dependency(&BeadId::from("t-1"), &blocker)
            .await,
        Err(BeadsError::NotFound(blocker))
    );
    let calls = bd.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].ends_with("|show --json -- ws1-nope"), "{calls:?}");

    // An unknown bead: the stderr of bd 1.3.4.
    let bd = FakeBd::new(
        r#"case "$1" in
  show) cat "$D/show-$4.json" ;;
  *) cat "$F/dep_add_missing.stderr" >&2; exit 1 ;;
esac"#,
    );
    write_show(&bd, "t-2");
    let bead = BeadId::from("t-nope");
    assert_eq!(
        bd.client()
            .add_dependency(&bead, &BeadId::from("t-2"))
            .await,
        Err(BeadsError::NotFound(bead))
    );
    assert_eq!(bd.calls().len(), 2, "no retry and no check");
}

#[tokio::test]
async fn refused_dependency_is_a_failure() {
    let bd = FakeBd::new(
        r#"case "$1" in
  show) cat "$D/show-$4.json" ;;
  *) echo 'Error: adding dependency would create a cycle' >&2; exit 1 ;;
esac"#,
    );
    write_show(&bd, "t-2");
    let err = bd
        .client()
        .add_dependency(&BeadId::from("t-1"), &BeadId::from("t-2"))
        .await
        .unwrap_err();
    let BeadsError::Failed {
        command, message, ..
    } = &err
    else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(command, "dep add -- t-1 t-2");
    assert_eq!(message, "Error: adding dependency would create a cycle");
}

#[tokio::test]
async fn write_lock_error_is_retried() {
    let bd = FakeBd::new(
        r#"n=$(cat "$D/count" 2>/dev/null || echo 0)
n=$((n + 1))
echo $n > "$D/count"
if [ "$n" -le 2 ]; then echo 'Error: database is locked' >&2; exit 1; fi
echo "Closed""#,
    );
    bd.client().close(&BeadId::from("t-1"), "x").await.unwrap();
    assert_eq!(bd.calls_of("close"), 3);
}

/// The time limit of the write check tests. `show` must finish in this time
/// also when the machine is busy.
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// A write hangs until the timeout. `show` prints `show.json`, or fails when
/// the file does not exist.
const HANGING_WRITE: &str = r#"case "$1" in
  version) cat "$F/version.json" ;;
  show) cat "$D/show.json" ;;
  *) exec sleep 30 ;;
esac"#;

fn show_json(status: &str, assignee: Option<&str>) -> String {
    let assignee = assignee
        .map(|a| format!(r#""assignee": "{a}", "#))
        .unwrap_or_default();
    format!(
        r#"[{{"id": "t-1", "title": "T", "status": "{status}", {assignee}"priority": 2,
            "issue_type": "task", "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"}}]"#
    )
}

#[derive(Debug, Clone, Copy)]
enum Write {
    Claim,
    /// A claim of a free bead for `Test User`.
    ClaimUnassigned,
    SetStatus(BeadStatus),
    Close,
    Reopen,
    /// An edit of the title, the priority, the parent and the description.
    /// The other values are the values of [`show_json`].
    Edit(&'static str),
}

async fn run_write(client: &BdCli, write: Write) -> Result<(), BeadsError> {
    let id = BeadId::from("t-1");
    match write {
        Write::Claim => client.claim(&id).await,
        Write::ClaimUnassigned => {
            let claimed = client.claim_unassigned(&id, "Test User").await;
            claimed.map(|claimed| assert!(claimed, "a timeout is not a refusal"))
        }
        Write::SetStatus(status) => client.set_status(&id, status).await,
        Write::Close => client.close(&id, "x").await,
        Write::Reopen => client.reopen(&id).await,
        Write::Edit(title) => {
            let edit = BeadEdit {
                title: Some(title.to_owned()),
                priority: Some(2),
                parent: Some(None),
                description: Some(String::new()),
                ..BeadEdit::default()
            };
            client.edit(&id, &edit).await
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timed_out_write_is_checked_with_show() {
    let deferred = Write::SetStatus(BeadStatus::Deferred);
    let in_progress = Some(show_json("in_progress", None));
    // (write, show output, true when the write check succeeds)
    let cases = [
        (
            Write::Claim,
            Some(show_json("in_progress", Some("Test User"))),
            true,
        ),
        (Write::Claim, in_progress.clone(), false),
        (Write::Claim, Some(show_json("open", None)), false),
        (
            Write::ClaimUnassigned,
            Some(show_json("in_progress", Some("Test User"))),
            true,
        ),
        (
            Write::ClaimUnassigned,
            Some(show_json("in_progress", Some("Other User"))),
            false,
        ),
        (Write::ClaimUnassigned, in_progress.clone(), false),
        (Write::ClaimUnassigned, Some(show_json("open", None)), false),
        (deferred, Some(show_json("deferred", None)), true),
        (deferred, Some(show_json("open", None)), false),
        (Write::Close, Some(show_json("closed", None)), true),
        (Write::Close, Some(show_json("open", None)), false),
        (Write::Close, None, false),
        (Write::Reopen, in_progress, true),
        (Write::Reopen, Some(show_json("closed", None)), false),
        (Write::Edit("T"), Some(show_json("open", None)), true),
        (Write::Edit("U"), Some(show_json("open", None)), false),
    ];
    // The first start of the program can be slow. It must not count in the
    // short timeout below.
    FakeBd::new(HANGING_WRITE).client().version().await.unwrap();

    let mut runs = Vec::new();
    for (write, show, ok) in cases {
        let bd = FakeBd::new(HANGING_WRITE);
        if let Some(show) = &show {
            std::fs::write(bd.path("show.json"), show).unwrap();
        }
        let client = BdCli::new(BdCliConfig {
            timeout: CHECK_TIMEOUT,
            ..bd.config()
        });
        let handle = tokio::spawn(async move { run_write(&client, write).await });
        runs.push((bd, write, show, ok, handle));
    }
    for (bd, write, show, ok, handle) in runs {
        let result = handle.await.unwrap();
        let case = format!("{write:?} with {show:?}: {result:?}");
        if ok {
            assert_eq!(result, Ok(()), "{case}");
        } else {
            assert!(matches!(result, Err(BeadsError::Timeout { .. })), "{case}");
        }
        let calls = bd.calls();
        assert_eq!(calls.len(), 2, "{case}: {calls:?}");
        assert!(
            calls[1].ends_with("|show --json -- t-1"),
            "{case}: {calls:?}"
        );
    }
}

/// A write hangs until the timeout. `show` prints `show-<id>.json`.
const HANGING_WRITE_OF_MORE: &str = r#"case "$1" in
  version) cat "$F/version.json" ;;
  show) cat "$D/show-$4.json" ;;
  *) exec sleep 30 ;;
esac"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timed_out_write_of_more_than_one_bead_checks_each_bead() {
    FakeBd::new(HANGING_WRITE_OF_MORE)
        .client()
        .version()
        .await
        .unwrap();
    let ids = [BeadId::from("t-1"), BeadId::from("t-2")];
    // (status of t-2, true when the write check succeeds)
    let cases = [("closed", true), ("open", false)];
    let mut runs = Vec::new();
    for (second, ok) in cases {
        let bd = FakeBd::new(HANGING_WRITE_OF_MORE);
        std::fs::write(bd.path("show-t-1.json"), show_json("closed", None)).unwrap();
        let show = show_json(second, None).replace(r#""t-1""#, r#""t-2""#);
        std::fs::write(bd.path("show-t-2.json"), show).unwrap();
        let client = BdCli::new(BdCliConfig {
            timeout: CHECK_TIMEOUT,
            ..bd.config()
        });
        let ids = ids.clone();
        let handle = tokio::spawn(async move { client.close_all(&ids, "x").await });
        runs.push((bd, second, ok, handle));
    }
    for (bd, second, ok, handle) in runs {
        let result = handle.await.unwrap();
        let case = format!("t-2 is {second}: {result:?}");
        if ok {
            assert_eq!(result, Ok(()), "{case}");
        } else {
            assert!(matches!(result, Err(BeadsError::Timeout { .. })), "{case}");
        }
        let calls = bd.calls();
        assert_eq!(calls.len(), 3, "{case}: {calls:?}");
        assert!(calls[0].ends_with("|close --reason=x -- t-1 t-2"), "{case}");
        assert!(calls[1].ends_with("|show --json -- t-1"), "{case}");
        assert!(calls[2].ends_with("|show --json -- t-2"), "{case}");
    }
}

/// The `show` output of `t-1`, with one dependency of `kind` on `t-2` or
/// with no dependency.
fn show_json_with_dependency(kind: Option<&str>) -> String {
    let dependencies = kind
        .map(|kind| {
            format!(
                r#""dependencies": [{{"id": "t-2", "title": "B", "status": "open",
                "dependency_type": "{kind}"}}], "#
            )
        })
        .unwrap_or_default();
    format!(
        r#"[{{"id": "t-1", "title": "T", "status": "open", {dependencies}"priority": 2,
            "issue_type": "task", "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"}}]"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timed_out_add_dependency_is_checked_with_show() {
    FakeBd::new(HANGING_WRITE_OF_MORE)
        .client()
        .version()
        .await
        .unwrap();
    // (dependency of t-1 on t-2, true when the write check succeeds)
    let cases = [
        (Some("blocks"), true),
        (Some("parent-child"), false),
        (None, false),
    ];
    let mut runs = Vec::new();
    for (kind, ok) in cases {
        let bd = FakeBd::new(HANGING_WRITE_OF_MORE);
        std::fs::write(bd.path("show-t-1.json"), show_json_with_dependency(kind)).unwrap();
        write_show(&bd, "t-2");
        let client = BdCli::new(BdCliConfig {
            timeout: CHECK_TIMEOUT,
            ..bd.config()
        });
        let handle = tokio::spawn(async move {
            client
                .add_dependency(&BeadId::from("t-1"), &BeadId::from("t-2"))
                .await
        });
        runs.push((bd, kind, ok, handle));
    }
    for (bd, kind, ok, handle) in runs {
        let result = handle.await.unwrap();
        let case = format!("t-1 has the dependency {kind:?}: {result:?}");
        if ok {
            assert_eq!(result, Ok(()), "{case}");
        } else {
            assert!(matches!(result, Err(BeadsError::Timeout { .. })), "{case}");
        }
        let calls = bd.calls();
        assert_eq!(calls.len(), 3, "{case}: {calls:?}");
        assert!(calls[0].ends_with("|show --json -- t-2"), "{case}");
        assert!(calls[1].ends_with("|dep add -- t-1 t-2"), "{case}");
        assert!(calls[2].ends_with("|show --json -- t-1"), "{case}");
    }
}

#[tokio::test]
async fn list_some_passes_the_ids_as_one_element() {
    let bd = FakeBd::new(&success_script());
    let client = bd.client();
    assert!(client.list_some(&[]).await.unwrap().is_empty());
    assert!(bd.calls().is_empty(), "no ids, no bd process");

    let ids = [BeadId::from("ws1-ofc.2"), BeadId::from("-x")];
    assert_eq!(client.list_some(&ids).await.unwrap().len(), 15);
    let calls = bd.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].ends_with("|list --all --limit 0 --id=ws1-ofc.2,-x --json"),
        "{calls:?}"
    );
}

/// The body of a fake `bd` that counts its runs of `bd events` in the file
/// `n`, and runs `first` for the first run and `later` for the next runs.
fn events_script(first: &str, later: &str) -> String {
    format!(
        r#"case "$1" in
  events)
    n=$(cat "$D/n" 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" > "$D/n"
    if [ "$n" = 1 ]; then {first}; else {later}; fi ;;
  *) echo "unknown command" >&2; exit 2 ;;
esac"#
    )
}

/// The text of `bd` 1.3.4 when the journal is off. `bd` then waits without
/// an end.
const JOURNAL_OFF: &str = "echo 'note: the events journal is disabled for this workspace (enable: bd config set events-journal true)' >&2; exec sleep 30";

async fn next_event(journal: &mut Journal) -> JournalEvent {
    tokio::time::timeout(GENEROUS_TIMEOUT, journal.recv())
        .await
        .expect("a journal message in time")
        .expect("the journal is open")
}

#[tokio::test]
async fn journal_follow_gives_the_records_and_continues_after_the_last() {
    let bd = FakeBd::new(&events_script(
        r#"cat "$F/events_tail_v1_3.jsonl"; exit 0"#,
        JOURNAL_OFF,
    ));
    let mut journal = bd.client().follow_journal(None);
    let mut seqs = Vec::new();
    loop {
        match next_event(&mut journal).await {
            JournalEvent::Record(record) => seqs.push(record.seq),
            JournalEvent::Stopped(reason) => {
                assert_eq!(reason, JournalStop::Disabled);
                break;
            }
            JournalEvent::Gap => panic!("no gap expected"),
        }
    }
    assert_eq!(seqs, (1..=9).collect::<Vec<u64>>());
    let calls = bd.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].ends_with("|events tail --follow --since 0 --json"));
    assert!(calls[1].ends_with("|events tail --follow --since 9 --json"));
}

#[tokio::test]
async fn journal_follow_continues_at_the_head_after_a_cut() {
    let bd = FakeBd::new(&events_script(
        r#"cat "$F/events_truncated_v1_3.json"; exit 1"#,
        r#"echo 'Error: unknown command "events" for "bd"' >&2; exit 1"#,
    ));
    let mut journal = bd.client().follow_journal(None);
    assert_eq!(next_event(&mut journal).await, JournalEvent::Gap);
    assert_eq!(
        next_event(&mut journal).await,
        JournalEvent::Stopped(JournalStop::Unsupported)
    );
    let calls = bd.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[1].ends_with("|events tail --follow --since 22 --json"));
}

/// The record with `seq` in the fixture of `bd events tail`.
fn fixture_record(seq: u64) -> JournalRecord {
    let text = std::fs::read_to_string(fixtures().join("events_tail_v1_3.jsonl")).unwrap();
    text.lines()
        .map(|line| serde_json::from_str::<JournalRecord>(line).unwrap())
        .find(|r| r.seq == seq)
        .unwrap()
}

#[tokio::test]
async fn journal_follow_starts_after_the_given_record_only_when_bd_has_it() {
    let record = fixture_record(9);
    let other_clone = JournalRecord {
        ts: "2026-11-01T10:00:00Z".to_owned(),
        ..record.clone()
    };
    let cases = [
        (
            "the same record",
            &record,
            r#"sed -n 9p "$F/events_tail_v1_3.jsonl""#,
            9,
        ),
        (
            "a record of another clone",
            &other_clone,
            r#"sed -n 9p "$F/events_tail_v1_3.jsonl""#,
            0,
        ),
        ("a journal with fewer records", &record, "exit 0", 0),
        (
            "a cut journal",
            &record,
            r#"cat "$F/events_truncated_v1_3.json"; exit 1"#,
            0,
        ),
        (
            "an old bd",
            &record,
            r#"echo 'Error: unknown command "events" for "bd"' >&2; exit 1"#,
            0,
        ),
    ];
    for (case, after, check, since) in cases {
        let bd = FakeBd::new(&format!(
            r#"case "$*" in
  "events tail --since 8 --limit 1 --json") {check} ;;
  "events tail --follow "*) {JOURNAL_OFF} ;;
  *) echo "unknown command" >&2; exit 2 ;;
esac"#
        ));
        let mut journal = bd.client().follow_journal(Some(after.clone()));
        assert_eq!(
            next_event(&mut journal).await,
            JournalEvent::Stopped(JournalStop::Disabled),
            "{case}"
        );
        let calls = bd.calls();
        assert_eq!(calls.len(), 2, "{case}: {calls:?}");
        assert!(
            calls[1].ends_with(&format!("|events tail --follow --since {since} --json")),
            "{case}: {calls:?}"
        );
    }

    // A record with `seq` 0 needs no check.
    let bd = FakeBd::new(JOURNAL_OFF);
    let first = JournalRecord {
        seq: 0,
        ..record.clone()
    };
    let mut journal = bd.client().follow_journal(Some(first));
    next_event(&mut journal).await;
    let calls = bd.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].ends_with("|events tail --follow --since 0 --json"));
}

#[tokio::test(start_paused = true)]
async fn journal_follow_stops_after_five_failed_restarts() {
    let bd = FakeBd::new(&events_script(
        "echo 'Error: boom' >&2; exit 1",
        "echo 'Error: boom' >&2; exit 1",
    ));
    let mut journal = bd.client().follow_journal(None);
    // Paused time: the restart delays pass at once.
    let Some(JournalEvent::Stopped(JournalStop::Failed(message))) = journal.recv().await else {
        panic!("expected a failed follow");
    };
    assert!(message.contains("Error: boom"), "{message}");
    assert_eq!(bd.calls_of("events"), 6);
}
