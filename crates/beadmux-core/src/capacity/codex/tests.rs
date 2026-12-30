use beadmux_testutil::write_executable;

use super::super::tests::{Env, env, fixture, t, why};
use super::super::{LimitGroup, ProviderCapacity, Window, WindowState};
use super::*;

const LIMIT: Duration = Duration::from_secs(20);

/// A fake app server. It writes its input to `$0.log`, its process id to
/// `$0.pid` and its directory to `$0.dir`.
///
/// It answers `account/read` with `$0.account` and `account/rateLimits/read`
/// with `$0.limits`, and mixes in other messages.
const SERVER: &str = r#"#!/bin/sh
echo $$ > "$0.pid"
pwd > "$0.dir"
echo run >> "$0.runs"
while read -r line; do
  printf '%s\n' "$line" >> "$0.log"
  case "$line" in
    *'"initialize"'*) echo '{"id":1,"result":{"userAgent":"x"}}' ;;
    *'"account/read"'*)
      echo '{"method":"configWarning","params":{"summary":"SECRET"}}'
      echo '{"method":"attestation/generate","id":2,"params":{}}'
      cat "$0.account" ;;
    *'"account/rateLimits/read"'*) cat "$0.limits" ;;
  esac
done
echo end >> "$0.log"
"#;

const CHATGPT: &str = r#"{"id":2,"result":{"account":{"type":"chatgpt","email":"SECRET@example.com","planType":"pro"},"userId":"SECRET","requiresOpenaiAuth":true}}"#;

struct Codex {
    env: Env,
    dir: tempfile::TempDir,
}

impl Codex {
    fn new(script: &str) -> Self {
        let codex = Self {
            env: env(),
            dir: tempfile::tempdir().unwrap(),
        };
        write_executable(codex.path(), script);
        codex.answer("account", CHATGPT);
        let limits: Value = serde_json::from_str(&fixture("codex.json")).unwrap();
        codex.answer("limits", &json!({ "id": 3, "result": limits }).to_string());
        codex
    }

    fn path(&self) -> String {
        self.dir.path().join("codex").display().to_string()
    }

    fn answer(&self, name: &str, text: &str) {
        std::fs::write(format!("{}.{name}", self.path()), format!("{text}\n")).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(format!("{}.{name}", self.path())).unwrap_or_default()
    }

    async fn refresh_for(&self, at: i64, limit: Duration) -> Refresh {
        let tool = Tool {
            command: self.path(),
            args: vec!["app-server".to_owned()],
        };
        refresh_with(&self.env.paths, Some(tool), t(at), limit, LIMIT)
            .await
            .unwrap()
    }

    async fn refresh(&self, at: i64) -> Refresh {
        self.refresh_for(at, LIMIT).await
    }

    fn view(&self, at: i64) -> ProviderCapacity {
        self.env.view(Provider::Codex, at)
    }

    /// True when the server process is gone.
    fn is_gone(&self) -> bool {
        let pid = self.read("pid").trim().parse().unwrap();
        rustix::process::test_kill_process(Pid::from_raw(pid).unwrap()).is_err()
    }
}

fn code(view: &ProviderCapacity) -> Option<Reason> {
    view.problem.map(|problem| problem.code)
}

fn window(limit: &LimitGroup, kind: WindowKind) -> &Window {
    limit.windows.iter().find(|w| w.kind == kind).unwrap()
}

fn parsed(text: &str) -> std::result::Result<Sample, Reason> {
    sample(serde_json::from_str(text).unwrap(), t(0))
}

#[tokio::test]
async fn a_probe_stores_each_limit_one_time() {
    let codex = Codex::new(SERVER);
    assert_eq!(codex.refresh(0).await, Refresh::Done);
    let view = codex.view(1);
    assert_eq!(view.problem, None);
    let sample = view.sample.as_ref().unwrap();
    assert_eq!(sample.ordinary_usage_allowed, Some(true));
    let ids: Vec<_> = sample
        .limits
        .iter()
        .map(|limit| limit.id.as_str())
        .collect();
    assert_eq!(ids, ["codex", "codex_small"], "not the legacy view");

    let main = &sample.limits[0];
    assert_eq!(
        (main.name.as_str(), main.reported_reached),
        ("codex", false)
    );
    let primary = window(main, WindowKind::FiveHour);
    assert_eq!(primary.state, WindowState::Current);
    assert_eq!(primary.used_percent, Some(25.0));
    assert_eq!(primary.duration_minutes, Some(300));
    assert_eq!(primary.resets_at, Some(t(6_000)));

    let small = &sample.limits[1];
    assert_eq!(
        (small.name.as_str(), small.reported_reached),
        ("Small model", true)
    );
    assert_eq!(window(small, WindowKind::Spend).used_percent, Some(70.0));
    let reason = |metric: &str| why(&view, metric);
    assert_eq!(small.windows.len(), 2, "only the windows of the answer");
    assert_eq!(
        reason("limits[codex_small].primary.resets_at"),
        Some(Reason::NotGiven)
    );
    // Without a reset time, the window ends after its length.
    let sample = codex.view(3_700).sample.unwrap();
    let primary = window(&sample.limits[1], WindowKind::Primary);
    assert_eq!(
        (primary.state, primary.used_percent),
        (WindowState::Reset, None)
    );

    let file = std::fs::read_to_string(codex.env.paths.capacity_file("codex")).unwrap();
    for word in ["SECRET", "example.com", "credits", "350", "pro\""] {
        assert!(!file.contains(word), "{word}: {file}");
    }
}

#[tokio::test]
async fn the_probe_sends_only_the_four_messages_from_an_empty_directory() {
    let codex = Codex::new(SERVER);
    codex.refresh(0).await;
    let log = codex.read("log");
    let (messages, end) = log.trim_end().rsplit_once('\n').unwrap();
    assert_eq!(end, "end", "the server stopped itself");
    let sent: Vec<Value> = messages
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        sent,
        [
            json!({"id": 1, "method": "initialize", "params": {"clientInfo":
                {"name": "bdm", "title": "beadmux", "version": version}}}),
            json!({"method": "initialized"}),
            json!({"id": 2, "method": "account/read", "params": {"refreshToken": false}}),
            json!({"id": 3, "method": "account/rateLimits/read",
                "params": {"excludeResetCreditDetails": true}}),
        ]
    );
    let dir = std::path::PathBuf::from(codex.read("dir").trim());
    assert!(dir.ends_with("capacity-work/empty"));
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
}

#[tokio::test]
async fn a_failed_read_keeps_the_last_sample() {
    let codex = Codex::new(SERVER);
    codex.refresh(0).await;
    let cases = [
        (
            "limits",
            r#"{"id":3,"error":{"code":-32600,"message":"SECRET"}}"#,
            Reason::ToolError,
        ),
        (
            "limits",
            r#"{"id":3,"result":{"rateLimits":3}}"#,
            Reason::Malformed,
        ),
        ("limits", "SECRET not json", Reason::Malformed),
        ("limits", r#"{"id":3}"#, Reason::Malformed),
        (
            "account",
            r#"{"id":2,"error":{"code":1,"message":"SECRET"}}"#,
            Reason::ToolError,
        ),
    ];
    for (n, (name, text, reason)) in (1..).zip(cases) {
        codex.answer("account", CHATGPT);
        codex.answer(name, text);
        let at = n * 100;
        codex.refresh(at).await;
        let view = codex.view(at);
        assert_eq!(code(&view), Some(reason), "{text}");
        assert!(view.checked_at.unwrap() >= t(at));
        assert!(view.sample.unwrap().age_seconds.unwrap() >= 90);
        assert!(codex.is_gone());
        let file = std::fs::read_to_string(codex.env.paths.capacity_file("codex")).unwrap();
        assert!(!file.contains("SECRET"));
    }
}

#[tokio::test]
async fn a_login_without_limits_removes_the_last_sample() {
    let codex = Codex::new(SERVER);
    let account = |account: Value, auth: bool| {
        json!({"id": 2, "result": {"account": account, "requiresOpenaiAuth": auth}}).to_string()
    };
    let cases = [
        // The answer of codex-cli 0.180.0 without a login.
        (account(Value::Null, true), Reason::NotLoggedIn),
        (account(Value::Null, false), Reason::UnsupportedLogin),
        (
            account(json!({"type": "apiKey"}), true),
            Reason::UnsupportedLogin,
        ),
        (
            account(json!({"type": "amazonBedrock"}), false),
            Reason::UnsupportedLogin,
        ),
    ];
    for (n, (text, reason)) in (0..).zip(cases) {
        codex.answer("account", CHATGPT);
        codex.refresh(n * 1_000).await;
        assert!(codex.view(n * 1_000).sample.is_some());
        codex.answer("account", &text);
        codex.refresh(n * 1_000 + 500).await;
        let view = codex.view(n * 1_000 + 500);
        assert_eq!((code(&view), &view.sample), (Some(reason), &None));
        assert_eq!(why(&view, "sample"), Some(reason));
    }
    let asked = codex.read("log").matches("rateLimits/read").count();
    assert_eq!(asked, 4, "no question about limits without such a login");
}

#[tokio::test]
async fn a_server_that_hangs_ends_with_its_children() {
    // The child holds the output open.
    let script = "#!/bin/sh\necho $$ > \"$0.pid\"\nsleep 600 &\necho $! > \"$0.child\"\nwait\n";
    let codex = Codex::new(script);
    let start = Instant::now();
    codex.refresh_for(0, Duration::from_millis(500)).await;
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(code(&codex.view(1)), Some(Reason::TimedOut));
    assert!(codex.is_gone());
    let child = Pid::from_raw(codex.read("child").trim().parse().unwrap()).unwrap();
    // `init` removes the child a short time after its end.
    let state = || std::fs::read_to_string(format!("/proc/{}/stat", child.as_raw_nonzero()));
    let ended = || {
        rustix::process::test_kill_process(child).is_err()
            || state().is_ok_and(|stat| stat.contains(") Z "))
    };
    while !ended() {
        assert!(start.elapsed() < Duration::from_secs(10), "the child runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_program_that_is_missing_ends_early_or_writes_too_much() {
    let cases = [
        ("#!/bin/sh\nexit 3\n", Reason::ToolError),
        ("#!/bin/sh\necho hello\nsleep 600\n", Reason::Malformed),
        (
            "#!/bin/sh\nexec head -c 3000000 /dev/zero\n",
            Reason::Malformed,
        ),
        (
            "#!/bin/sh\nwhile echo '{\"method\":\"x\"}'; do :; done\n",
            Reason::Malformed,
        ),
    ];
    for (script, reason) in cases {
        let codex = Codex::new(script);
        codex.refresh(0).await;
        assert_eq!(code(&codex.view(1)), Some(reason), "{script}");
    }
    let codex = Codex::new(SERVER);
    std::fs::remove_file(codex.path()).unwrap();
    codex.refresh(0).await;
    assert_eq!(code(&codex.view(1)), Some(Reason::ToolNotInstalled));
    let env = env();
    refresh_with(&env.paths, None, t(0), LIMIT, LIMIT)
        .await
        .unwrap();
    assert_eq!(code(&env.view(Provider::Codex, 1)), Some(Reason::NoSource));
}

/// As in the sandbox of an agent: the directory of the limits is read-only,
/// and the other directories can be written and are empty.
#[tokio::test]
async fn a_process_that_cannot_store_the_result_does_not_ask() {
    use std::os::unix::fs::PermissionsExt as _;
    let codex = Codex::new(SERVER);
    codex.refresh(0).await;
    let before = codex.view(5_000);
    std::fs::remove_dir_all(codex.env.paths.capacity_work_dir()).unwrap();
    let dir = codex.env.paths.capacity_dir();
    let set = |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode));
    set(0o500).unwrap();
    let tool = Some(Tool {
        command: codex.path(),
        args: Vec::new(),
    });
    let result = refresh_with(&codex.env.paths, tool, t(5_000), LIMIT, LIMIT).await;
    let after = codex.view(5_000);
    set(0o700).unwrap();
    assert!(result.is_err());
    assert_eq!(after, before);
    assert_eq!(codex.read("runs").lines().count(), 1);
    assert!(!codex.env.paths.capacity_work_dir().exists());
}

#[tokio::test]
async fn refreshes_at_the_same_time_run_one_probe() {
    let codex = Codex::new(SERVER);
    let (a, b, c) = tokio::join!(codex.refresh(0), codex.refresh(0), codex.refresh(0));
    let done = [a, b, c].iter().filter(|r| **r == Refresh::Done).count();
    assert_eq!((done, codex.read("runs").lines().count()), (1, 1));
    assert_eq!(codex.refresh(50).await, Refresh::Recent);
    assert_eq!(codex.refresh(90).await, Refresh::Done);
    // The clock went back.
    assert_eq!(codex.refresh(-500).await, Refresh::Done);

    let lock = cache::open_lock(&codex.env.paths, Provider::Codex).unwrap();
    // A process that another test starts holds a copy of the old lock until
    // its `exec`.
    let start = Instant::now();
    while !cache::try_lock(&codex.env.paths, &lock).unwrap() {
        assert!(start.elapsed() < LIMIT, "the lock is not free");
        tokio::time::sleep(LOCK_POLL).await;
    }
    let tool = Some(Tool {
        command: codex.path(),
        args: Vec::new(),
    });
    let wait = Duration::from_millis(50);
    let result = refresh_with(&codex.env.paths, tool, t(9_000), LIMIT, wait).await;
    assert_eq!(result.unwrap(), Refresh::Busy);
    assert!(codex.view(1).sample.is_some(), "a read needs no lock");
}

#[tokio::test]
async fn the_program_comes_from_the_definition_or_the_configuration() {
    let codex = Codex::new(SERVER);
    let agents = AgentRegistry::builtin().unwrap();
    let mut config = Config::default();
    config.agents.entry("codex".to_owned()).or_default().command = Some(codex.path());
    let result = refresh(&codex.env.paths, &agents, &config, t(0)).await;
    assert_eq!(result.unwrap(), Refresh::Done);
    assert_eq!(code(&codex.view(1)), None);
}

#[test]
fn the_older_form_gives_one_limit() {
    let mut answer: Value = serde_json::from_str(&fixture("codex.json")).unwrap();
    answer["rateLimitsByLimitId"] = Value::Null;
    answer["rateLimits"]["limitId"] = Value::Null;
    let sample = parsed(&answer.to_string()).unwrap();
    assert_eq!(sample.limits.len(), 1);
    assert_eq!(sample.limits[0].id, "codex");
    assert_eq!(sample.limits[0].windows.len(), 2);
}

#[test]
fn values_that_are_not_possible_are_refused() {
    let limit = |id: &str, limit: Value| {
        parsed(&json!({"rateLimits": {}, "rateLimitsByLimitId": {id: limit}}).to_string())
    };
    let negative = json!({"primary": {"usedPercent": -1}});
    assert_eq!(limit("codex", negative), Err(Reason::Malformed));
    for id in ["", "a b", "a\u{1b}[0m", &"a".repeat(65)] {
        assert_eq!(limit(id, json!({})), Err(Reason::Malformed), "{id:?}");
    }
    let window = json!({"primary": {"usedPercent": 1, "windowDurationMins": -3, "resetsAt": 0}});
    let sample = limit("codex", window).unwrap();
    let window = &sample.limits[0].windows[0];
    assert_eq!((window.duration_minutes, window.resets_at), (None, None));
    let unlimited = json!({"individualLimit": {"limit": "unlimited", "remainingPercent": 100,
        "resetsAt": 1, "used": "0"}, "spendControlReached": true});
    let sample = limit("codex", unlimited).unwrap();
    assert!(sample.limits[0].windows.is_empty() && sample.limits[0].reached);
}

#[tokio::test]
async fn a_login_with_only_a_weekly_window_has_no_error_and_no_other_window() {
    let codex = Codex::new(SERVER);
    let limits: Value = serde_json::from_str(&fixture("codex-weekly.json")).unwrap();
    codex.answer("limits", &json!({ "id": 3, "result": limits }).to_string());
    codex.refresh(0).await;
    let view = codex.view(1);
    assert_eq!((&view.problem, &view.unavailable), (&None, &Vec::new()));
    let limits = view.sample.unwrap().limits;
    assert_eq!((limits.len(), limits[0].windows.len()), (1, 1));
    let weekly = window(&limits[0], WindowKind::SevenDay);
    assert_eq!(weekly.state, WindowState::Current);
    assert_eq!(weekly.used_percent, Some(6.0));
}

#[test]
fn the_length_and_not_the_position_names_a_window() {
    let kinds = |first: Value, second: Value| {
        let window = |minutes| json!({"usedPercent": 1, "windowDurationMins": minutes});
        let limit = json!({"primary": window(first), "secondary": window(second)});
        let limits = parsed(&json!({ "rateLimits": limit }).to_string()).unwrap();
        let windows = limits.limits[0].windows.iter();
        windows.map(|window| window.kind).collect::<Vec<_>>()
    };
    use WindowKind::{FiveHour, Primary, Secondary, SevenDay};
    assert_eq!(kinds(json!(10_080), json!(300)), [SevenDay, FiveHour]);
    assert_eq!(kinds(json!(60), Value::Null), [Primary, Secondary]);
    assert_eq!(kinds(json!(300), json!(300)), [FiveHour, Secondary]);
}
