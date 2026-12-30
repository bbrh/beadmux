use chrono::TimeDelta;
use serde_json::{Value, json};

use super::*;
use crate::capacity::{ProviderCapacity, Snapshot, Unavailable, WindowKind, WorkerCount, Workers};

const HOUR: i64 = 60;

pub(crate) fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_798_626_000, 0).unwrap()
}

pub(crate) fn after(minutes: i64) -> DateTime<Utc> {
    now() + TimeDelta::minutes(minutes)
}

/// A window with this state, used part and time to the reset.
pub(crate) fn window(kind: WindowKind, state: WindowState, used: f64, minutes: i64) -> Window {
    let known = !matches!(state, WindowState::Reset | WindowState::Missing);
    Window {
        kind,
        state,
        used_percent: known.then_some(used),
        remaining_percent: known.then_some((100.0 - used).max(0.0)),
        duration_minutes: None,
        resets_at: (state != WindowState::Missing).then(|| after(minutes)),
        observed_at: None,
        age_seconds: None,
    }
}

pub(crate) fn current(kind: WindowKind, used: f64, minutes: i64) -> Window {
    window(kind, WindowState::Current, used, minutes)
}

pub(crate) fn limit(id: &str, windows: Vec<Window>) -> LimitGroup {
    LimitGroup {
        id: id.to_owned(),
        name: id.to_owned(),
        reported_reached: false,
        exhausted: windows.iter().any(Window::exhausted),
        windows,
    }
}

pub(crate) fn provider(provider: Provider, limits: Vec<LimitGroup>) -> ProviderCapacity {
    ProviderCapacity {
        provider,
        checked_at: Some(now()),
        problem: None,
        sample: Some(Observed {
            observed_at: Some(now()),
            age_seconds: Some(0),
            ordinary_usage_allowed: None,
            limits,
        }),
        unavailable: Vec::new(),
    }
}

/// Claude Code with these used parts, and the resets in 2 hours and 3 days.
pub(crate) fn claude(five_hour: f64, seven_day: f64) -> ProviderCapacity {
    let windows = vec![
        current(WindowKind::FiveHour, five_hour, 2 * HOUR),
        current(WindowKind::SevenDay, seven_day, 72 * HOUR),
    ];
    provider(Provider::Claude, vec![limit("account", windows)])
}

/// Codex with only a weekly window, and the reset in 1 day.
pub(crate) fn codex(used: f64) -> ProviderCapacity {
    let weekly = current(WindowKind::SevenDay, used, 24 * HOUR);
    provider(Provider::Codex, vec![limit("codex", vec![weekly])])
}

pub(crate) fn workers(starting: usize, by_agent: &[(&str, usize)]) -> Option<Workers> {
    let count = |by_agent: &[(&str, usize)]| WorkerCount {
        used: starting + by_agent.iter().map(|(_, n)| n).sum::<usize>(),
        starting,
        by_agent: by_agent
            .iter()
            .map(|(id, n)| ((*id).to_owned(), *n))
            .collect(),
    };
    Some(Workers {
        project: count(&[]),
        machine: count(by_agent),
    })
}

pub(crate) fn report(claude: ProviderCapacity, codex: ProviderCapacity) -> Report {
    Report {
        snapshot: Snapshot {
            version: 1,
            sampled_at: now(),
            providers: vec![claude, codex],
        },
        workers: workers(0, &[]),
        unavailable: Vec::new(),
    }
}

pub(crate) fn profile(agent: &str, model: &str) -> Profile {
    Profile {
        agent: agent.to_owned(),
        model: model.to_owned(),
        effort: "high".to_owned(),
    }
}

pub(crate) fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// `fix` has a list for each complexity, and `docs` only one list. The reserve
/// is 15 percent, and each worker adds 2 percent.
pub(crate) fn routing() -> RoutingConfig {
    let by_complexity = [
        (Complexity::Routine, names(&["quick", "deep"])),
        (Complexity::Complex, names(&["deep", "quick"])),
    ];
    RoutingConfig {
        profiles: [
            ("deep", profile("claude", "large")),
            ("other", profile("claude", "small")),
            ("quick", profile("codex", "mini")),
            ("open", profile("opencode", "a/b")),
        ]
        .map(|(name, profile)| (name.to_owned(), profile))
        .into(),
        preferred: [("docs".to_owned(), names(&["quick", "other"]))].into(),
        preferred_by_complexity: [("fix".to_owned(), by_complexity.into())].into(),
        ..RoutingConfig::default()
    }
}

/// All profiles of this list for the type `x`.
fn with_list(list: &[&str]) -> RoutingConfig {
    let mut routing = routing();
    routing.preferred.insert("x".to_owned(), names(list));
    routing
}

fn ask(
    routing: &RoutingConfig,
    report: &Report,
    kind: &str,
    complexity: Complexity,
) -> Recommendation {
    let task = Task {
        kind: kind.to_owned(),
        complexity,
    };
    let request = Request {
        routing,
        report,
        task: &task,
        pin: None,
        check: &|_| ProfileCheck::Supported,
        started: &BTreeMap::new(),
    };
    let answer = recommend(&request).unwrap();
    assert_eq!(recommend(&request).unwrap(), answer, "the same answer");
    answer
}

/// The answer for the type `x`, with this list.
fn ask_list(list: &[&str], report: &Report) -> Recommendation {
    ask(&with_list(list), report, "x", Complexity::Routine)
}

fn name(answer: &Recommendation) -> Option<&str> {
    answer.choice().map(|choice| choice.name.as_str())
}

/// The codes of each rejected candidate.
fn codes(answer: &Recommendation) -> Vec<(&str, Vec<&str>)> {
    let of = |r: &Rejected| r.reasons.iter().map(Rejection::code).collect();
    let rejected = answer.rejected.iter();
    rejected.map(|r| (r.name.as_str(), of(r))).collect()
}

fn next_reset(answer: &Recommendation) -> Option<(&str, DateTime<Utc>)> {
    match &answer.outcome {
        Outcome::Hold { next_reset, .. } => next_reset.as_ref().map(|r| (r.profile.as_str(), r.at)),
        other => panic!("no hold: {other:?}"),
    }
}

#[test]
fn a_routine_and_a_complex_fix_get_different_profiles() {
    let free = report(claude(10.0, 10.0), codex(10.0));
    let routing = routing();
    let routine = ask(&routing, &free, "fix", Complexity::Routine);
    let complex = ask(&routing, &free, "fix", Complexity::Complex);
    assert_eq!(
        (name(&routine), name(&complex)),
        (Some("quick"), Some("deep"))
    );
    assert_eq!(routine.list, Some(ListSource::Complexity));
    assert_eq!(routine.choice().unwrap().profile, profile("codex", "mini"));
    assert!(routine.rejected.is_empty() && routine.gaps.is_empty());

    // Without a list of the complexity, the list of the type applies.
    for complexity in Complexity::ALL {
        let docs = ask(&routing, &free, "docs", complexity);
        assert_eq!(
            (name(&docs), docs.list),
            (Some("quick"), Some(ListSource::Type))
        );
    }
}

#[test]
fn a_window_at_the_reserve_holds() {
    for (used, expected) in [
        (84.9, Some("quick")),
        (85.0, None),
        (85.1, None),
        (99.9, None),
    ] {
        let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), codex(used)));
        assert_eq!(name(&answer), expected, "{used}");
    }
    let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), codex(85.0)));
    assert_eq!(codes(&answer), [("quick", vec!["below_reserve"])]);
    assert_eq!(
        answer.rejected[0].reasons[0].to_string(),
        "limit codex, 7-day window: 15% left, more than 15% is necessary, resets at \
         2026-12-31T10:20:00Z"
    );
    // The reserve 0 needs something. The value for a bad setting holds all.
    for (reserve, used, expected) in [(0, 99.9, true), (0, 100.0, false), (100, 0.0, false)] {
        let mut routing = with_list(&["quick"]);
        routing.reserve_percent = reserve;
        let report = report(claude(0.0, 0.0), codex(used));
        let answer = ask(&routing, &report, "x", Complexity::Routine);
        assert_eq!(answer.choice().is_some(), expected, "{reserve} {used}");
    }
}

#[test]
fn each_window_must_qualify_and_the_first_free_candidate_gives_the_reset() {
    // The short window is free, but the long one is not.
    let answer = ask_list(&["deep", "quick"], &report(claude(0.0, 90.0), codex(50.0)));
    assert_eq!(name(&answer), Some("quick"));
    assert_eq!(codes(&answer), [("deep", vec!["below_reserve"])]);

    // Claude Code must wait for its two windows, so Codex is free first.
    let answer = ask_list(&["deep", "quick"], &report(claude(90.0, 90.0), codex(90.0)));
    assert_eq!(
        codes(&answer),
        [
            ("deep", vec!["below_reserve", "below_reserve"]),
            ("quick", vec!["below_reserve"]),
        ]
    );
    assert_eq!(answer.rejected[0].next_reset, Some(after(72 * HOUR)));
    assert_eq!(next_reset(&answer), Some(("quick", after(24 * HOUR))));

    // Only the short window of Claude Code stops it.
    let answer = ask_list(&["quick", "deep"], &report(claude(90.0, 0.0), codex(90.0)));
    assert_eq!(next_reset(&answer), Some(("deep", after(2 * HOUR))));

    // A window without a reset time gives no time.
    let mut unknown = codex(90.0);
    unknown.sample.as_mut().unwrap().limits[0].windows[0].resets_at = None;
    let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), unknown));
    assert_eq!(next_reset(&answer), None);
}

#[test]
fn agents_that_work_add_a_margin_to_the_reserve() {
    // 20 percent is left. The reserve is 15, and each worker adds 2.
    let mut busy = report(claude(0.0, 0.0), codex(80.0));
    for (starting, by_agent, started, expected) in [
        (0, &[][..], 0, 15),
        (0, &[("codex", 2)], 0, 19),
        (0, &[("claude", 9), ("codex-other", 9)], 0, 15),
        (0, &[("codex", 3)], 0, 21),
        // The agent of a start is not known, so it counts here too.
        (3, &[], 0, 21),
        // The batch of the caller.
        (0, &[("codex", 2)], 1, 21),
    ] {
        busy.workers = workers(starting, by_agent);
        let (routing, task) = (with_list(&["quick"]), task("x"));
        let started = [("codex".to_owned(), started)].into();
        let request = Request {
            routing: &routing,
            report: &busy,
            task: &task,
            pin: None,
            check: &|_| ProfileCheck::Supported,
            started: &started,
        };
        let answer = recommend(&request).unwrap();
        assert_eq!(request.needed("codex").percent, expected);
        assert_eq!(answer.choice().is_some(), expected < 20, "{by_agent:?}");
    }
}

fn task(kind: &str) -> Task {
    Task {
        kind: kind.to_owned(),
        complexity: Complexity::Routine,
    }
}

#[test]
fn an_unknown_number_of_workers_is_a_gap_and_no_hold() {
    let mut sandbox = report(claude(0.0, 0.0), codex(80.0));
    sandbox.workers = None;
    sandbox.unavailable = vec![Unavailable {
        metric: "workers".to_owned(),
        why: Reason::NoAccess.into(),
    }];
    let answer = ask_list(&["quick"], &sandbox);
    assert_eq!(name(&answer), Some("quick"));
    assert_eq!(answer.gaps, [Gap::WorkersUnknown(Reason::NoAccess)]);
    let needed = answer.choice().unwrap().needed;
    assert_eq!((needed.percent, needed.workers), (15, None));
}

#[test]
fn a_model_cannot_go_around_the_limit_of_another_one() {
    let mut used = claude(100.0, 20.0);
    // The two models of Claude Code share the limit. A limit with another name
    // also applies: nobody knows its models.
    let answer = ask_list(&["deep", "other"], &report(used.clone(), codex(0.0)));
    let exhausted = vec!["window_exhausted"];
    assert_eq!(
        codes(&answer),
        [("deep", exhausted.clone()), ("other", exhausted)]
    );
    assert_eq!(next_reset(&answer), Some(("deep", after(2 * HOUR))));

    let sample = used.sample.as_mut().unwrap();
    sample.limits = vec![
        limit("free", vec![current(WindowKind::SevenDay, 0.0, HOUR)]),
        limit("small", vec![current(WindowKind::SevenDay, 100.0, HOUR)]),
    ];
    let answer = ask_list(&["deep", "other", "quick"], &report(used, codex(0.0)));
    assert_eq!(name(&answer), Some("quick"));
    assert_eq!(answer.rejected.len(), 2);
}

#[test]
fn a_reached_limit_holds_and_gives_no_wrong_reset() {
    let mut blocked = codex(30.0);
    blocked.sample.as_mut().unwrap().ordinary_usage_allowed = Some(false);
    let mut reached = codex(30.0);
    reached.sample.as_mut().unwrap().limits[0].reported_reached = true;
    for (provider, code) in [(&blocked, "use_not_allowed"), (&reached, "limit_reached")] {
        let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), provider.clone()));
        assert_eq!(codes(&answer), [("quick", vec![code])]);
        assert_eq!(next_reset(&answer), None);
    }
    // Which window is the reached one is not known.
    reached.sample.as_mut().unwrap().limits[0].windows[0] =
        current(WindowKind::SevenDay, 90.0, HOUR);
    let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), reached.clone()));
    assert_eq!(next_reset(&answer), None);
    // The reset of another limit does not help. The one of this limit does.
    let limits = &mut reached.sample.as_mut().unwrap().limits;
    limits.push(limit(
        "full",
        vec![current(WindowKind::SevenDay, 100.0, HOUR)],
    ));
    let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), reached.clone()));
    assert_eq!(next_reset(&answer), None);
    let limits = &mut reached.sample.as_mut().unwrap().limits;
    limits[1].reported_reached = true;
    limits.remove(0);
    let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), reached.clone()));
    assert_eq!(next_reset(&answer), Some(("quick", after(HOUR))));
    // After the reset of all windows, the word of the provider is old.
    reached.sample.as_mut().unwrap().limits[0].windows[0] =
        window(WindowKind::SevenDay, WindowState::Reset, 0.0, -1);
    let answer = ask_list(&["quick"], &report(claude(0.0, 0.0), reached));
    assert_eq!(codes(&answer), [("quick", vec!["window_reset"])]);
}

#[test]
fn data_that_is_not_fresh_never_qualifies() {
    let weekly = |state, used, minutes| {
        let weekly = window(WindowKind::SevenDay, state, used, minutes);
        provider(Provider::Codex, vec![limit("codex", vec![weekly])])
    };
    let mut no_sample = codex(0.0);
    no_sample.sample = None;
    let mut no_login = no_sample.clone();
    no_login.problem = Some(Reason::NotLoggedIn.into());
    let mut no_login_now = codex(0.0);
    no_login_now.problem = Some(Reason::UnsupportedLogin.into());
    let none = provider(Provider::Codex, Vec::new());
    let no_windows = provider(Provider::Codex, vec![limit("codex", Vec::new())]);
    let stale = WindowState::Stale;
    for (provider, code, reset) in [
        (weekly(stale, 0.0, HOUR), "window_stale", None),
        (
            weekly(WindowState::Undated, 0.0, HOUR),
            "window_undated",
            None,
        ),
        (weekly(WindowState::Reset, 0.0, -1), "window_reset", None),
        (weekly(WindowState::Missing, 0.0, 0), "window_missing", None),
        (no_sample, "no_sample", None),
        (no_login, "no_sample", None),
        (no_login_now, "provider_problem", None),
        (none, "no_limits", None),
        (no_windows, "no_windows", None),
        // An old value without anything left is sufficient for the reason.
        (weekly(stale, 100.0, HOUR), "window_exhausted", Some(HOUR)),
        (
            weekly(WindowState::Undated, 100.0, HOUR),
            "window_exhausted",
            Some(HOUR),
        ),
    ] {
        // The next candidate gets its own examination.
        let report = report(claude(0.0, 0.0), provider);
        let answer = ask_list(&["quick", "deep"], &report);
        assert_eq!(name(&answer), Some("deep"), "{code}");
        assert_eq!(codes(&answer), [("quick", vec![code])]);
        let answer = ask_list(&["quick"], &report);
        let expected = reset.map(|minutes| ("quick", after(minutes)));
        assert_eq!(next_reset(&answer), expected, "{code}");
        let Outcome::Hold { reason, .. } = &answer.outcome else {
            panic!("{answer:?}");
        };
        assert_eq!(reason.advice(), Advice::WaitOrChoose);
    }
}

#[test]
fn a_failed_read_holds_only_when_the_values_are_not_current() {
    let failed = |mut provider: ProviderCapacity, reason: Reason| {
        provider.problem = Some(reason.into());
        report(claude(0.0, 0.0), provider)
    };
    let gap = [Gap::LastReadFailed(Provider::Codex, Reason::TimedOut)];
    let current = failed(codex(0.0), Reason::TimedOut);
    let answer = ask_list(&["quick", "deep"], &current);
    assert_eq!((name(&answer), &answer.gaps[..]), (Some("quick"), &gap[..]));
    let json = serde_json::to_value(&answer).unwrap();
    assert_eq!(json["gaps"][0]["code"], "last_read_failed");
    assert_eq!(json["gaps"][0]["detail"], "timed_out");

    // The values still count against the profile.
    let answer = ask_list(&["quick"], &failed(codex(90.0), Reason::TimedOut));
    assert_eq!(codes(&answer), [("quick", vec!["below_reserve"])]);
    assert_eq!(answer.gaps, gap);

    let mut old = codex(0.0);
    old.sample.as_mut().unwrap().limits[0].windows[0].state = WindowState::Stale;
    let answer = ask_list(&["quick"], &failed(old, Reason::TimedOut));
    let expected = vec!["provider_problem", "window_stale"];
    assert_eq!(codes(&answer), [("quick", expected)]);
    assert!(answer.gaps.is_empty());

    for reason in [Reason::NotLoggedIn, Reason::UnsupportedLogin] {
        let answer = ask_list(&["quick"], &failed(codex(0.0), reason));
        assert_eq!(codes(&answer), [("quick", vec!["provider_problem"])]);
        assert!(answer.gaps.is_empty());
    }
}

#[test]
fn only_the_profiles_of_the_list_are_candidates() {
    let free = report(claude(0.0, 0.0), codex(0.0));
    let hold = |answer: &Recommendation| match &answer.outcome {
        Outcome::Hold { reason, .. } => (reason.code(), reason.advice()),
        other => panic!("no hold: {other:?}"),
    };
    let choose = Advice::Choose;
    // `deep` is free, but nobody approved it for this task.
    let full = report(claude(0.0, 0.0), codex(100.0));
    let answer = ask_list(&["quick"], &full);
    assert_eq!(hold(&answer), ("none_qualifies", Advice::WaitOrChoose));
    assert_eq!(answer.rejected.len(), 1);

    assert_eq!(hold(&ask_list(&[], &free)), ("empty_list", choose));
    let answer = ask(&routing(), &free, "nope", Complexity::Routine);
    assert_eq!(hold(&answer), ("no_list", choose));
    assert!(answer.reason().ends_with("with a list are docs, fix"));
    let answer = ask(&RoutingConfig::default(), &free, "fix", Complexity::Routine);
    assert_eq!(hold(&answer), ("no_list", choose));

    // The project permits nothing of the list. A name without a definition, a
    // profile that is not valid and an agent without limits give no choice.
    let mut routing = with_list(&["quick", "quick", "gone", "bad", "open"]);
    let problem = ProfileProblem::NoAgent;
    routing.invalid.insert("bad".to_owned(), problem);
    routing.allowed_profiles = Some(names(&["bad", "deep", "open"]));
    let answer = ask(&routing, &free, "x", Complexity::Routine);
    assert_eq!(
        codes(&answer),
        [
            ("quick", vec!["not_allowed"]),
            ("gone", vec!["unknown_profile"]),
            ("bad", vec!["invalid_profile"]),
            ("open", vec!["no_source"]),
        ]
    );
    assert_eq!(hold(&answer), ("none_qualifies", choose));
}

#[test]
fn the_check_of_a_profile_rejects_it_or_gives_a_gap() {
    let free = report(claude(0.0, 0.0), codex(0.0));
    let (routing, task) = (with_list(&["quick", "deep"]), task("x"));
    let check = |profile: &Profile| match profile.agent.as_str() {
        "codex" => ProfileCheck::Unsupported(Unsupported::EffortNotOfModel),
        _ => ProfileCheck::NotChecked(NotChecked::ListFailed),
    };
    let request = Request {
        routing: &routing,
        report: &free,
        task: &task,
        pin: None,
        check: &check,
        started: &BTreeMap::new(),
    };
    let answer = recommend(&request).unwrap();
    assert_eq!(name(&answer), Some("deep"));
    assert_eq!(codes(&answer), [("quick", vec!["unsupported"])]);
    assert_eq!(answer.gaps, [Gap::NotChecked(NotChecked::ListFailed)]);
}

#[test]
fn a_pin_wins_and_shows_what_speaks_against_it() {
    let full = report(claude(0.0, 0.0), codex(100.0));
    let (mut routing, task) = (routing(), task("fix"));
    let check = |_: &Profile| ProfileCheck::Unsupported(Unsupported::EffortNotOfModel);
    let pinned = |routing: &RoutingConfig, pin| {
        recommend(&Request {
            routing,
            report: &full,
            task: &task,
            pin: Some(pin),
            check: &check,
            started: &BTreeMap::new(),
        })
    };
    let answer = pinned(&routing, "quick").unwrap();
    assert_eq!((answer.status(), name(&answer)), ("pinned", Some("quick")));
    let Outcome::Pinned { choice, warnings } = &answer.outcome else {
        panic!("{answer:?}");
    };
    assert_eq!(choice.profile, profile("codex", "mini"));
    let warnings: Vec<_> = warnings.iter().map(Rejection::code).collect();
    assert_eq!(warnings, ["unsupported", "window_exhausted"]);
    // The profile does not need a list, but the project must permit it.
    assert_eq!(name(&pinned(&routing, "open").unwrap()), Some("open"));
    routing.allowed_profiles = Some(names(&["deep"]));
    let error = pinned(&routing, "quick").unwrap_err();
    assert!(matches!(error, ProfileError::NotAllowed { .. }));
}

#[test]
fn the_json_has_all_fields_also_without_a_value() {
    let mut mixed = report(claude(40.0, 90.0), codex(40.0));
    mixed.workers = workers(0, &[("codex", 1)]);
    let answer = ask_list(&["deep", "quick"], &mixed);
    let below = "limit account, 7-day window: 10% left, more than 15% is necessary, resets at \
                 2027-01-02T10:20:00Z";
    assert_eq!(
        serde_json::to_value(&answer).unwrap(),
        json!({
            "version": 1,
            "sampled_at": "2026-12-30T10:20:00Z",
            "task": {"type": "x", "complexity": "routine"},
            "mode": "off",
            "reserve_percent": 15,
            "worker_margin_percent": 2,
            "list": "type",
            "status": "recommended",
            "code": "first_qualified",
            "reason": "the first profile of the list that qualifies: more than 17% is left in \
                       each known window",
            "choice": {
                "profile": "quick",
                "agent": "codex",
                "model": "mini",
                "effort": "high",
                "needed_percent": 17,
                "workers": 1,
                "tightest": {
                    "limit": "codex",
                    "window": "7-day window",
                    "remaining_percent": 60.0,
                    "resets_at": "2026-12-31T10:20:00Z",
                },
                "warnings": [],
            },
            "rejected": [{
                "profile": "deep",
                "agent": "claude",
                "model": "large",
                "effort": "high",
                "reasons": [{
                    "code": "below_reserve",
                    "detail": null,
                    "reason": below,
                    "limit": "account",
                    "window": "7-day window",
                    "remaining_percent": 10.0,
                    "needed_percent": 15,
                    "resets_at": "2027-01-02T10:20:00Z",
                }],
                "next_reset": "2027-01-02T10:20:00Z",
            }],
            "next_reset": null,
            "advice": null,
            "gaps": [],
        })
    );

    let hold = Recommendation::config_not_readable(task("x"), now());
    let hold = serde_json::to_value(&hold).unwrap();
    assert_eq!(hold["code"], "config_not_readable");
    assert_eq!(hold["advice"]["code"], "ask_operator");
    assert_eq!(
        (&hold["mode"], &hold["choice"]),
        (&Value::Null, &Value::Null)
    );
}

/// Programs read these codes.
#[test]
fn the_codes_of_the_check_are_stable() {
    use {NotChecked as N, Unsupported as U};
    let unsupported = [
        (U::UnknownAgent, "unknown_agent"),
        (U::NoModelChoice, "no_model_choice"),
        (U::ModelMissing, "model_missing"),
        (U::AgentWithoutEffort, "agent_without_effort"),
        (U::ModelWithoutEffort, "model_without_effort"),
        (U::EffortMissing, "effort_missing"),
        (U::EffortNotOfAgent, "effort_not_of_agent"),
        (U::EffortNotOfModel, "effort_not_of_model"),
    ];
    for (reason, code) in unsupported {
        assert_eq!(json!(reason), code);
    }
    let not_checked = [
        (N::NoModelList, "no_model_list"),
        (N::ListLoading, "list_loading"),
        (N::ListFailed, "list_failed"),
        (N::ModelNotListed, "model_not_listed"),
        (N::NoEffortData, "no_effort_data"),
    ];
    for (reason, code) in not_checked {
        assert_eq!(json!(reason), code);
    }
}
