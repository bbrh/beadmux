use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::claude::{Recorded, record};
use super::*;
use crate::agent::def::AgentDef;
use crate::agent::exec::ExecPlan;
use crate::agent::launch::LaunchPlan;
use crate::capacity::status_line::{Host, add_recorder};
use crate::slots::{Room, SlotUser};

pub(super) fn fixture(name: &str) -> String {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/capacity");
    std::fs::read_to_string(Path::new(dir).join(name)).unwrap()
}

/// 1 hour and 40 minutes before the first reset of the fixtures.
pub(super) fn t(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_798_626_000 + seconds, 0).unwrap()
}

pub(super) struct Env {
    _dir: tempfile::TempDir,
    pub paths: Paths,
}

pub(super) fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
    Env { _dir: dir, paths }
}

/// The input of a run of `session`, with the limits (five hours, seven days).
fn input(session: &str, api_ms: u32, limits: Option<(f64, f64)>) -> Vec<u8> {
    let mut input: Value = serde_json::from_str(&fixture("claude.json")).unwrap();
    input["session_id"] = json!(session);
    input["cost"]["total_api_duration_ms"] = json!(api_ms);
    match limits {
        Some((five, seven)) => {
            input["rate_limits"]["five_hour"]["used_percentage"] = json!(five);
            input["rate_limits"]["seven_day"]["used_percentage"] = json!(seven);
        }
        None => {
            input.as_object_mut().unwrap().remove("rate_limits");
        }
    }
    serde_json::to_vec(&input).unwrap()
}

impl Env {
    fn run(&self, session: &str, api_ms: u32, limits: Option<(f64, f64)>, at: i64) -> Recorded {
        record(&self.paths, &input(session, api_ms, limits), t(at)).unwrap()
    }

    pub fn view(&self, provider: Provider, at: i64) -> ProviderCapacity {
        let snapshot = snapshot(&self.paths, t(at));
        snapshot.provider(provider).unwrap().clone()
    }

    fn claude_window(&self, kind: WindowKind, at: i64) -> Window {
        let sample = self.view(Provider::Claude, at).sample.unwrap();
        assert_eq!(sample.limits.len(), 1);
        let windows = &sample.limits[0].windows;
        windows.iter().find(|w| w.kind == kind).unwrap().clone()
    }
}

pub(super) fn why(view: &ProviderCapacity, metric: &str) -> Option<Reason> {
    let entry = view.unavailable.iter().find(|entry| entry.metric == metric);
    entry.map(|entry| entry.why.code)
}

#[test]
fn without_a_file_each_provider_has_a_reason() {
    let env = env();
    for provider in Provider::ALL {
        let view = env.view(provider, 0);
        assert_eq!((view.checked_at, &view.problem), (None, &None));
        assert_eq!(why(&view, "sample"), Some(Reason::NoData));
        assert_eq!(why(&view, "checked_at"), Some(Reason::NoData));
    }
    // A read makes no directory.
    assert!(!env.paths.data_dir().exists());
}

#[test]
fn the_remaining_part_and_an_exhausted_limit_come_from_the_last_sample() {
    let env = env();
    env.run("a", 0, None, 0);
    for (n, (used, left, exhausted)) in [
        (99.7, 0.3, false),
        (41.2, 58.8, false),
        (0.0, 100.0, false),
        (100.0, 0.0, true),
        (104.5, 0.0, true),
    ]
    .into_iter()
    .enumerate()
    {
        let n = u32::try_from(n).unwrap() + 1;
        env.run("a", n * 10, Some((used, 1.0)), i64::from(n));
        let window = env.claude_window(WindowKind::FiveHour, i64::from(n));
        assert_eq!(window.remaining_percent, Some(left));
        let sample = env.view(Provider::Claude, i64::from(n)).sample.unwrap();
        assert_eq!(sample.limits[0].exhausted, exhausted, "{used}");
    }
    // After the reset nobody knows, and this is no free capacity.
    let view = env.view(Provider::Claude, 6_000);
    let metric = "limits[account].five_hour.remaining_percent";
    assert_eq!(why(&view, metric), Some(Reason::WindowReset));
    let limit = &view.sample.unwrap().limits[0];
    assert_eq!(limit.windows[0].remaining_percent, None);
    assert!(!limit.exhausted);
}

#[test]
fn the_report_counts_the_sessions_by_agent_and_gives_a_reason_without_a_count() {
    let user = |session: &str, project: &str, agent: &str| SlotUser {
        session: session.to_owned(),
        project: project.to_owned(),
        agent: agent.to_owned(),
    };
    let room = Room {
        agents: vec![
            user("s-1", "/a", "claude"),
            user("s-2", "/a", "codex"),
            user("s-3", "/b", "claude"),
        ],
        project: "/a".to_owned(),
        starting: 2,
        project_starting: 1,
        run_starts: 0,
        limit: 3,
        project_limit: None,
        free: None,
        need_mib: 0,
        reserve_mib: 0,
        load: None,
    };
    let env = env();
    let report = Report::read(&env.paths, Ok(Workers::from(&room)), t(0));
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(
        (&json["version"], &json["unavailable"]),
        (&json!(1), &json!([]))
    );
    assert_eq!(
        json["workers"],
        json!({
            "project": {"used": 3, "starting": 1, "by_agent": {"claude": 1, "codex": 1}},
            "machine": {"used": 5, "starting": 2, "by_agent": {"claude": 2, "codex": 1}},
        })
    );
    let report = Report::read(&env.paths, Err(Reason::NoTmux), t(0));
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["workers"], json!(null));
    let reason = json!([{"metric": "workers", "code": "no_tmux", "reason": "tmux does not work"}]);
    assert_eq!(json["unavailable"], reason);
}

#[test]
fn a_broken_file_does_not_affect_the_other_provider() {
    let env = env();
    env.run("a", 0, None, 0);
    env.run("a", 10, Some((23.5, 41.2)), 1);
    for text in ["not json", "{}", r#"{"format": 99}"#] {
        std::fs::write(env.paths.capacity_file("codex"), text).unwrap();
        let codex = env.view(Provider::Codex, 1);
        assert_eq!(codex.problem.unwrap().code, Reason::CacheUnreadable);
        assert_eq!(why(&codex, "sample"), Some(Reason::CacheUnreadable));
    }
    let window = env.claude_window(WindowKind::FiveHour, 1);
    assert_eq!(window.state, WindowState::Current);
}

#[test]
fn only_an_answer_of_the_api_gives_a_new_observation() {
    let env = env();
    // The start of the session gives only the values to compare with.
    assert_eq!(env.run("a", 0, None, 0), Recorded::NothingNew);
    assert_eq!(env.view(Provider::Claude, 0).sample, None);
    assert_eq!(env.run("a", 900, Some((20.0, 40.0)), 10), Recorded::Stored);
    // A new run without an answer repeats the numbers.
    for at in [20, 5_000] {
        let result = env.run("a", 900, Some((20.0, 40.0)), at);
        assert_eq!(result, Recorded::NothingNew);
    }
    let view = env.view(Provider::Claude, 600);
    let sample = view.sample.unwrap();
    let time = (sample.observed_at, sample.age_seconds);
    assert_eq!(time, (Some(t(10)), Some(590)));
    // The same numbers after an answer are a new observation.
    env.run("a", 950, Some((20.0, 40.0)), 700);
    assert_eq!(
        env.claude_window(WindowKind::FiveHour, 700).age_seconds,
        Some(0)
    );
    // Other numbers without an answer can come from an older store.
    let result = env.run("a", 950, Some((21.0, 40.0)), 710);
    assert_eq!(result, Recorded::NothingNew);
    let window = env.claude_window(WindowKind::FiveHour, 710);
    assert_eq!(window.used_percent, Some(20.0));
}

#[test]
fn the_numbers_at_the_start_have_no_age() {
    let env = env();
    let start = fixture("claude-start.json");
    let start = |at| record(&env.paths, start.as_bytes(), t(at)).unwrap();
    assert_eq!(start(0), Recorded::Undated);
    assert_eq!(start(10), Recorded::NothingNew);
    let view = env.view(Provider::Claude, 10);
    let sample = view.sample.as_ref().unwrap();
    assert_eq!((sample.observed_at, sample.age_seconds), (None, None));
    let window = env.claude_window(WindowKind::FiveHour, 10);
    assert_eq!(window.state, WindowState::Undated);
    assert_eq!(window.used_percent, Some(12.0));
    assert_eq!((window.observed_at, window.age_seconds), (None, None));
    for metric in [
        "sample.observed_at",
        "sample.age_seconds",
        "limits[account].five_hour.observed_at",
        "limits[account].five_hour.age_seconds",
    ] {
        assert_eq!(why(&view, metric), Some(Reason::UnknownAge), "{metric}");
    }
    // Of two values for one window, the higher one is newer.
    for (session, five, used) in [("b", 11.0, 12.0), ("c", 13.0, 13.0)] {
        env.run(session, 0, Some((five, 4.0)), 20);
        let window = env.claude_window(WindowKind::FiveHour, 20);
        assert_eq!(window.used_percent, Some(used));
        assert_eq!(window.state, WindowState::Undated);
    }

    // An answer gives a time, and then no undated value replaces it.
    env.run("b", 5, Some((12.0, 4.0)), 30);
    assert_eq!(
        env.run("d", 0, Some((50.0, 60.0)), 40),
        Recorded::NothingNew
    );
    for kind in [WindowKind::FiveHour, WindowKind::SevenDay] {
        let window = env.claude_window(kind, 40);
        assert_eq!(window.state, WindowState::Current);
        assert_eq!(window.observed_at, Some(t(30)));
    }
}

#[test]
fn numbers_without_an_age_end_at_their_reset_and_can_follow_a_reset() {
    let env = env();
    record(&env.paths, fixture("claude-start.json").as_bytes(), t(0)).unwrap();
    let window = env.claude_window(WindowKind::FiveHour, 6_000);
    assert_eq!(
        (window.state, window.used_percent),
        (WindowState::Reset, None)
    );
    assert_eq!(window.observed_at, None);

    env.run("session-a", 5, Some((12.0, 4.0)), 100);
    // After the reset of a value with a time, a new session gives a value.
    let mut next: Value = serde_json::from_slice(&input("b", 0, Some((1.0, 5.0)))).unwrap();
    next["rate_limits"]["five_hour"]["resets_at"] = json!(t(24_000).timestamp());
    let next = serde_json::to_vec(&next).unwrap();
    assert_eq!(
        record(&env.paths, &next, t(6_010)).unwrap(),
        Recorded::Undated
    );
    let window = env.claude_window(WindowKind::FiveHour, 6_010);
    assert_eq!(window.state, WindowState::Undated);
    assert_eq!(window.used_percent, Some(1.0));
    let window = env.claude_window(WindowKind::SevenDay, 6_010);
    assert_eq!(
        (window.used_percent, window.observed_at),
        (Some(4.0), Some(t(100)))
    );
}

#[test]
fn an_idle_session_does_not_replace_a_newer_sample() {
    let env = env();
    for session in ["idle", "busy"] {
        env.run(session, 0, None, 0);
    }
    env.run("idle", 100, Some((10.0, 40.0)), 10);
    env.run("busy", 100, Some((30.0, 45.0)), 20);
    assert_eq!(
        env.run("idle", 100, Some((10.0, 40.0)), 30),
        Recorded::NothingNew
    );
    // `/clear` gives a new session id, and the process repeats the numbers.
    assert_eq!(
        env.run("cleared", 0, Some((10.0, 40.0)), 40),
        Recorded::NothingNew
    );
    let window = env.claude_window(WindowKind::FiveHour, 40);
    assert_eq!(
        (window.used_percent, window.observed_at),
        (Some(30.0), Some(t(20)))
    );
    // A session that waited for the lock has an older time.
    env.run("late", 0, None, 0);
    env.run("late", 5, Some((25.0, 44.0)), 15);
    let window = env.claude_window(WindowKind::FiveHour, 40);
    assert_eq!(
        (window.used_percent, window.observed_at),
        (Some(30.0), Some(t(20)))
    );
}

#[test]
fn parallel_sessions_keep_the_files_readable() {
    let env = env();
    std::thread::scope(|scope| {
        for n in 0..4 {
            let env = &env;
            scope.spawn(move || {
                let session = format!("s{n}");
                for run in 0..10_u32 {
                    env.run(&session, run, Some((f64::from(run), 1.0)), 10);
                }
            });
        }
    });
    let view = env.view(Provider::Claude, 10);
    assert_eq!(view.problem, None);
    assert!(view.sample.is_some());
}

#[test]
fn a_reset_makes_the_use_unknown_until_a_new_observation() {
    let env = env();
    env.run("a", 0, None, 0);
    env.run("a", 10, Some((95.0, 40.0)), 5_000);
    let reset = 6_000;
    let window = env.claude_window(WindowKind::FiveHour, reset - 1);
    assert_eq!(window.state, WindowState::Stale);
    assert_eq!(window.used_percent, Some(95.0));
    for at in [reset, reset + 100_000] {
        let window = env.claude_window(WindowKind::FiveHour, at);
        assert_eq!(
            (window.state, window.used_percent),
            (WindowState::Reset, None)
        );
        let metric = "limits[account].five_hour.used_percent";
        let view = env.view(Provider::Claude, at);
        assert_eq!(why(&view, metric), Some(Reason::WindowReset));
    }
    // The other window has its own reset.
    let window = env.claude_window(WindowKind::SevenDay, reset);
    assert_eq!(window.used_percent, Some(40.0));

    // Claude Code drops the window after its reset.
    let mut next: Value = serde_json::from_slice(&input("a", 20, Some((0.0, 41.0)))).unwrap();
    next["rate_limits"]
        .as_object_mut()
        .unwrap()
        .remove("five_hour");
    let next = serde_json::to_vec(&next).unwrap();
    record(&env.paths, &next, t(reset + 10)).unwrap();
    let window = env.claude_window(WindowKind::FiveHour, reset + 10);
    assert_eq!(window.state, WindowState::Missing);
    let view = env.view(Provider::Claude, reset + 10);
    assert_eq!(
        why(&view, "limits[account].five_hour"),
        Some(Reason::WindowMissing)
    );
    let window = env.claude_window(WindowKind::SevenDay, reset + 10);
    assert_eq!(
        (window.state, window.used_percent),
        (WindowState::Current, Some(41.0))
    );
}

#[test]
fn an_old_sample_is_stale_and_a_sample_from_the_future_too() {
    let env = env();
    env.run("a", 0, None, 0);
    env.run("a", 10, Some((1.0, 2.0)), 1_000);
    let state = |at| env.claude_window(WindowKind::SevenDay, at).state;
    let limit = STALE_AFTER.num_seconds();
    assert_eq!(state(1_000 + limit), WindowState::Current);
    assert_eq!(state(1_001 + limit), WindowState::Stale);
    assert_eq!(state(990), WindowState::Current);
    assert_eq!(state(0), WindowState::Stale);
}

#[test]
fn an_answer_without_limits_and_a_bad_field_keep_the_last_sample() {
    let env = env();
    env.run("a", 0, None, 0);
    env.run("a", 10, Some((1.0, 2.0)), 10);
    env.run("key", 0, None, 20);
    env.run("key", 10, None, 30);
    let view = env.view(Provider::Claude, 30);
    assert_eq!(view.problem.unwrap().code, Reason::UnsupportedLogin);
    assert_eq!(view.checked_at, Some(t(30)));
    assert_eq!(view.sample.unwrap().observed_at, Some(t(10)));

    let bad = [
        json!(3),
        json!({"five_hour": {}}),
        json!({"five_hour": {"used_percentage": "SECRET"}}),
        json!({"seven_day": {"used_percentage": -1}}),
    ];
    for (n, limits) in bad.into_iter().enumerate() {
        let mut text: Value = serde_json::from_slice(&input("a", 0, None)).unwrap();
        text["rate_limits"] = limits;
        text["cost"]["total_api_duration_ms"] = json!(100 + n);
        let text = serde_json::to_vec(&text).unwrap();
        assert_eq!(record(&env.paths, &text, t(40)).unwrap(), Recorded::Stored);
        let view = env.view(Provider::Claude, 40);
        assert_eq!(view.problem.unwrap().code, Reason::Malformed);
        assert_eq!(view.sample.unwrap().observed_at, Some(t(10)));
    }
    env.run("a", 500, Some((3.0, 4.0)), 50);
    assert_eq!(env.view(Provider::Claude, 50).problem, None);
}

#[test]
fn an_input_without_a_session_or_an_api_time_writes_nothing() {
    let env = env();
    for text in [
        "",
        "not json",
        "[]",
        "{}",
        r#"{"session_id": "a", "cost": {}}"#,
    ] {
        let result = record(&env.paths, text.as_bytes(), t(0)).unwrap();
        assert_eq!(result, Recorded::Unusable, "{text}");
    }
    assert!(!env.paths.data_dir().exists());
}

#[test]
fn a_gateway_has_only_the_spend_limit() {
    let env = env();
    env.run("session-a", 0, None, 0);
    record(&env.paths, fixture("claude-gateway.json").as_bytes(), t(1)).unwrap();
    let sample = env.view(Provider::Claude, 1).sample.unwrap();
    let windows = &sample.limits[0].windows;
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].kind, WindowKind::Spend);
    assert_eq!(windows[0].used_percent, Some(104.5));
    assert_eq!(windows[0].duration_minutes, Some(1440));
    assert_eq!(windows[0].resets_at, Some(t(49_200)));
}

#[test]
fn the_files_have_no_other_field_of_the_input_and_are_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = env();
    env.run("a", 0, None, 0);
    env.run("a", 10, Some((1.0, 2.0)), 10);
    let cache = env.paths.capacity_file("claude");
    let state = env.paths.capacity_work_dir().join("claude-sessions.json");
    for file in [&cache, &state] {
        let text = std::fs::read_to_string(file).unwrap();
        for word in ["transcript", "/repo", "Model A", "cost_usd"] {
            assert!(!text.contains(word), "{text}");
        }
        let mode = std::fs::metadata(file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(!std::fs::read_to_string(&cache).unwrap().contains("session"));
}

#[test]
fn a_reset_time_must_be_possible() {
    assert_eq!(reset_time(1_798_632_000, t(0)), Some(t(6_000)));
    for seconds in [0, -5, 1_798_632_000_000, i64::MAX] {
        assert_eq!(reset_time(seconds, t(0)), None, "{seconds}");
    }
}

#[test]
fn the_json_has_a_reason_for_each_null() {
    let env = env();
    env.run("a", 0, None, 0);
    env.run("a", 10, Some((23.5, 41.2)), 10);
    let json = serde_json::to_value(snapshot(&env.paths, t(6_000))).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["sampled_at"], "2026-12-30T12:00:00Z");
    let claude = &json["providers"][0];
    assert_eq!(claude["provider"], "claude");
    assert_eq!(claude["problem"], Value::Null);
    let window = &claude["sample"]["limits"][0]["windows"][0];
    assert_eq!(
        *window,
        json!({
            "kind": "five_hour",
            "state": "reset",
            "used_percent": null,
            "remaining_percent": null,
            "duration_minutes": 300,
            "resets_at": "2026-12-30T12:00:00Z",
            "observed_at": "2026-12-30T10:20:10Z",
            "age_seconds": 5990,
        })
    );
    assert_eq!(
        claude["unavailable"],
        json!([
            {
                "metric": "sample.ordinary_usage_allowed",
                "code": "not_given",
                "reason": "the provider did not give the value",
            },
            {
                "metric": "limits[account].five_hour.used_percent",
                "code": "window_reset",
                "reason": "the window reset, and there is no newer observation",
            },
            {
                "metric": "limits[account].five_hour.remaining_percent",
                "code": "window_reset",
                "reason": "the window reset, and there is no newer observation",
            },
        ])
    );
    let codex = &json["providers"][1];
    assert_eq!(codex["sample"], Value::Null);
    assert_eq!(codex["unavailable"][1]["metric"], "sample");
}

/// The files and the plan of one Claude Code session.
struct Line {
    dir: tempfile::TempDir,
    plan: LaunchPlan,
}

const OWN: &str = "/opt/bdm status-line";

impl Line {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let argv = ["claude", "--settings", "/data/settings.json", "the prompt"];
        let plan = LaunchPlan {
            argv: argv.map(str::to_owned).to_vec(),
            pane_argv: argv.map(str::to_owned).to_vec(),
            exec: None,
            exec_path: PathBuf::new(),
            env: Vec::new(),
            workdir: root.join(".bdm/worktrees/a"),
            settings: json!({ "hooks": {} }),
            settings_path: PathBuf::from("/data/settings.json"),
            plugin_dir: None,
            prompt: None,
            system_prompt: String::new(),
            agent_session_id: None,
        };
        Self { dir, plan }
    }

    /// Writes the settings file `name` in the test directory.
    fn file(&self, name: &str, text: &str) -> &Self {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self
    }

    fn sandboxed(mut self, pass: &[&str]) -> Self {
        self.plan
            .argv
            .extend(["--setting-sources", "user"].map(str::to_owned));
        self.plan.pane_argv = vec!["/opt/bdm".to_owned(), "agent-exec".to_owned()];
        self.plan.exec = Some(ExecPlan {
            argv: self.plan.argv.clone(),
            env: Vec::new(),
            pass: pass.iter().map(|&name| name.to_owned()).collect(),
        });
        self
    }

    fn setting_with(&self, claude_dir: Option<&str>) -> Option<Value> {
        let mut plan = self.plan.clone();
        let host = Host {
            bdm_exe: Path::new("/opt/bdm"),
            project_root: &self.dir.path().join("repo"),
            home: Some(&self.dir.path().join("home")),
            claude_dir: claude_dir.map(|dir| self.dir.path().join(dir).into()),
        };
        let added = add_recorder(&mut plan, &host);
        assert_eq!(added, plan.settings != self.plan.settings);
        assert_eq!(plan.settings["hooks"], json!({}));
        plan.settings.get("statusLine").cloned()
    }

    fn setting(&self) -> Option<Value> {
        self.setting_with(None)
    }
}

#[test]
fn the_recorder_runs_the_command_of_the_user_and_keeps_its_fields() {
    let own = Some(json!({ "type": "command", "command": OWN }));
    let line = Line::new();
    assert_eq!(line.setting(), own, "no settings of the user");
    line.file("home/.claude/settings.json", "\n");
    assert_eq!(line.setting(), own, "an empty file");
    let user = r#"{"model": "x", "statusLine":
        {"type": "command", "command": "jq '.a' | it's", "padding": 2, "refreshInterval": 5}}"#;
    line.file("home/.claude/settings.json", user);
    let with_user = Some(json!({
        "type": "command",
        "command": format!("{OWN} --command 'jq '\\''.a'\\'' | it'\\''s'"),
        "padding": 2,
        "refreshInterval": 5,
    }));
    assert_eq!(line.setting(), with_user);
    // The setting of another key in the project is not important.
    line.file("repo/.claude/settings.json", r#"{"model": "x"}"#);
    assert_eq!(line.setting(), with_user);

    line.file("other/settings.json", "{}");
    assert_eq!(line.setting_with(Some("other")), own);
    // Without the name in `pass`, the agent does not get the variable.
    let line = Line::new().sandboxed(&[]);
    line.file("home/.claude/settings.json", user);
    assert_eq!(line.setting_with(Some("other")), with_user);
}

#[test]
fn an_unclear_status_line_gets_no_recorder() {
    let set = r#"{"statusLine": {"type": "command", "command": "x"}}"#;
    for text in [
        "not json",
        "[]",
        r#"{"statusLine": null}"#,
        r#"{"statusLine": {"type": "other", "command": "x"}}"#,
        r#"{"statusLine": {"type": "command", "command": " "}}"#,
    ] {
        let line = Line::new();
        line.file("home/.claude/settings.json", text);
        assert_eq!(line.setting(), None, "{text}");
    }
    for name in [
        "repo/.claude/settings.json",
        "repo/.claude/settings.local.json",
        "repo/.bdm/worktrees/a/.claude/settings.json",
        ".claude/settings.local.json",
    ] {
        for text in [set, "not json"] {
            let line = Line::new();
            line.file(name, text);
            assert_eq!(line.setting(), None, "{name}");
        }
        // A sandboxed session does not load the files of the project.
        let line = Line::new().sandboxed(&[]);
        line.file(name, set);
        assert!(line.setting().is_some(), "{name}");
    }

    let mut wrapped = Line::new().sandboxed(&[]);
    wrapped.plan.pane_argv.insert(0, "docker".to_owned());
    assert_eq!(wrapped.setting(), None);
    for args in [
        &["--settings", "/other.json"][..],
        &["--settings=/other.json"],
        &["--setting-sources=user", "--setting-sources", "project"],
        &["--setting-sources"],
    ] {
        let mut line = Line::new();
        line.plan
            .argv
            .extend(args.iter().map(|&arg| arg.to_owned()));
        assert_eq!(line.setting(), None, "{args:?}");
    }
    let mut own = Line::new();
    own.plan.settings["statusLine"] = json!("of the definition");
    assert_eq!(own.setting(), Some(json!("of the definition")));
}

#[test]
fn the_built_in_definitions_have_their_source() {
    let source = |id: &str| {
        let def = AgentDef::builtin(id).unwrap().unwrap();
        def.capacity.map(|capacity| capacity.source)
    };
    assert_eq!(
        source(Provider::Claude.id()),
        Some(Source::ClaudeStatusLine)
    );
    assert_eq!(source(Provider::Codex.id()), Some(Source::CodexAppServer));
    assert_eq!(source("opencode"), None);
}
