use beadmux_core::capacity::{Reason, Report};
use beadmux_core::routing::{Complexity, Request, RoutingConfig, Task, recommend};

use super::*;
use crate::capacity::plain_text;
use crate::capacity::tests::{CLAUDE, CODEX, report};
use crate::tui::testutil::routing;

/// The type `fix`: Codex for a routine task, Claude Code for a complex one.
pub(crate) fn fix_routing() -> RoutingConfig {
    let mut routing = routing(&[
        ("deep", "claude", "model-a", "high"),
        ("other", "claude", "model-c", "low"),
        ("quick", "codex", "model-b", "low"),
    ]);
    routing.mode = RoutingMode::Recommend;
    let names = |names: [&str; 2]| names.map(str::to_owned).to_vec();
    let lists = [
        (Complexity::Routine, names(["quick", "deep"])),
        (Complexity::Complex, names(["deep", "gone"])),
    ];
    let fix = ("fix".to_owned(), lists.into());
    routing.preferred_by_complexity = [fix].into();
    routing
}

/// Codex has nothing left. Claude Code has the two windows with 59 percent
/// left.
pub(crate) fn one_free() -> Report {
    let claude = CLAUDE
        .replace("@-7200@", "@-120@")
        .replace("@-600@", "@600@");
    report(&claude.replace("90.0", "41.25"), CODEX, Err(Reason::NoTmux))
}

/// No answer for the type `fix`: its only profile uses Codex.
pub(crate) fn hold() -> Recommendation {
    let mut routing = fix_routing();
    let only = vec!["quick".to_owned()];
    routing.preferred_by_complexity =
        [("fix".to_owned(), [(Complexity::Routine, only)].into())].into();
    beadmux_core::routing::recommend_from_list(&Request {
        routing: &routing,
        report: &one_free(),
        task: &Task {
            kind: "fix".to_owned(),
            complexity: Complexity::Routine,
        },
        pin: None,
        check: &|_| ProfileCheck::Supported,
        started: &BTreeMap::new(),
    })
}

fn text(
    routing: &RoutingConfig,
    report: &Report,
    complexity: Complexity,
    pin: Option<&str>,
) -> String {
    let kind = "fix".to_owned();
    let answer = recommend(&Request {
        routing,
        report,
        task: &Task { kind, complexity },
        pin,
        check: &|_| ProfileCheck::Supported,
        started: &BTreeMap::new(),
    });
    plain_text(&view(&answer.unwrap()))
}

#[test]
fn the_text_tells_the_choice_and_each_reason() {
    let mut routing = fix_routing();
    let free = one_free();
    let recommended = text(&routing, &free, Complexity::Routine, None);
    let pinned = text(&routing, &free, Complexity::Routine, Some("quick"));
    routing.mode = RoutingMode::Off;
    let old = crate::capacity::tests::full();
    let hold = text(&routing, &old, Complexity::Complex, None);
    insta::assert_snapshot!([recommended, pinned, hold].join("---\n"));
}

#[test]
fn the_text_shows_a_hidden_character_and_makes_no_line_of_the_task() {
    let mut answer = hold();
    answer.rejected[0].name = "qu\u{200b}ick\nHold".to_owned();
    let task = Task {
        kind: "fix\u{202e}\nRecommended: x\u{e0041}\u{1b}[31m".to_owned(),
        complexity: Complexity::Routine,
    };
    answer.task = task;
    let lines = view(&answer);
    let text = plain_text(&lines);
    assert_eq!(text.lines().count(), lines.len(), "{text}");
    assert!(text.contains("Rejected: qu\\u{200b}ick Hold ("), "{text}");
    let bad = |c: char| (c.is_control() && c != '\n') || matches!(c, '\u{200b}' | '\u{202e}');
    assert!(!text.contains(bad), "{text:?}");
}
