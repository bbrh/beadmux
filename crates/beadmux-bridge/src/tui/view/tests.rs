//! The screen for real states of an overview with a fake transport.

use std::sync::Arc;

use async_trait::async_trait;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::time::{advance, timeout};

use super::*;
use crate::config::{Target, TransportKind};
use crate::overview::Overview;
use crate::transport::{GuestProgram, OpenError, StatusLimits, Transport};

/// The first word of the directory of a target gives its reply.
struct Fake;

#[async_trait]
impl Transport for Fake {
    async fn status(&self, target: &Target, _: StatusLimits) -> Result<Vec<u8>, StatusError> {
        let reply = |statuses: &[&str]| {
            let rows: Vec<_> = statuses
                .iter()
                .map(|status| format!(r#"{{"status": "{status}"}}"#))
                .collect();
            Ok(format!("[{}]", rows.join(",")).into_bytes())
        };
        match target.directory.as_str().split('/').nth(1) {
            Some("waiting") => reply(&["waiting", "running", "waiting", "idle"]),
            Some("running") => reply(&["running", "starting", "new"]),
            Some("empty") => reply(&["exited"]),
            Some("bad") => Ok(b"no JSON".to_vec()),
            Some("stopped") => Err(StatusError::Stopped),
            Some("offline") => Err(StatusError::Unavailable {
                reason: "the host key is not accepted; run `ssh vm` in a terminal to examine it"
                    .to_owned(),
            }),
            _ => std::future::pending().await,
        }
    }

    async fn open(&self, _: &Target, _: GuestProgram) -> Result<(), OpenError> {
        unreachable!("a view opens nothing")
    }
}

/// An overview of `(name, machine, directory)` after the first replies.
async fn overview(targets: &[(&str, &str, &str)]) -> Overview {
    let targets = targets
        .iter()
        .map(|(name, machine, directory)| Target {
            name: (*name).to_owned().try_into().expect("a good value"),
            transport: if *machine == "vm" {
                TransportKind::Ssh
            } else {
                TransportKind::Orb
            },
            machine: (*machine).to_owned().try_into().expect("a good value"),
            directory: (*directory).to_owned().try_into().expect("a good value"),
        })
        .collect();
    let mut overview = Overview::new(targets, Arc::new(Fake));
    settle(&mut overview).await;
    overview
}

/// Runs the checks that have a reply.
async fn settle(overview: &mut Overview) {
    while timeout(Duration::from_millis(1), overview.changed())
        .await
        .is_ok()
    {}
}

fn screen(
    overview: &Overview,
    selector: &Selector,
    (width, height): (u16, u16),
) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a terminal");
    terminal
        .draw(|frame| render(overview.rows(), selector, frame))
        .expect("draw");
    terminal
}

fn select(selected: usize) -> Selector {
    Selector {
        selected,
        failure: None,
    }
}

fn text(overview: &Overview, selector: &Selector, size: (u16, u16)) -> String {
    screen(overview, selector, size).backend().to_string()
}

const MIXED: &[(&str, &str, &str)] = &[
    ("api", "vm", "/waiting/projects/api"),
    ("beadmux", "bdd", "~/running/beadmux"),
    ("docs", "bdd", "/empty/docs"),
    ("legacy", "old-machine", "/stopped/legacy"),
    ("mobile", "vm", "/offline/mobile"),
    ("tools", "bdd", "/bad/tools"),
    ("web", "bdd", "/slow/web"),
];

#[tokio::test(start_paused = true)]
async fn shows_each_state() {
    let mut overview = overview(MIXED).await;
    advance(Duration::from_secs(5)).await;
    assert_snapshot!("mixed_100", text(&overview, &select(0), (100, 20)));
    assert_snapshot!("mixed_80", text(&overview, &select(4), (80, 24)));

    // After a guest, the old counts are not current.
    overview.suspend();
    advance(Duration::from_secs(400)).await;
    overview.resume();
    let selector = Selector {
        selected: 0,
        failure: Some(
            "api: cannot connect: ssh could not connect or lost the connection".to_owned(),
        ),
    };
    assert_snapshot!("after_a_failed_open", text(&overview, &selector, (100, 20)));
}

#[tokio::test(start_paused = true)]
async fn waiting_agents_have_text_and_color() {
    let overview = overview(MIXED).await;
    let terminal = screen(&overview, &select(1), (100, 20));
    let buffer = terminal.backend().buffer();
    let line = |y| -> String { (0..100).map(|x| buffer[(x, y)].symbol()).collect() };
    let row = (0..20).find(|y| line(*y).contains("api")).expect("the row");
    let at = line(row).find("2 waiting").expect("the text");
    let x = u16::try_from(line(row)[..at].chars().count()).unwrap();
    assert_eq!(buffer[(x, row)].fg, AMBER);
    assert!(buffer[(x, row)].modifier.contains(Modifier::BOLD));
    assert!(line(0).contains("2 waiting"), "{}", line(0));
}

#[tokio::test(start_paused = true)]
async fn a_failed_or_missing_check_never_shows_zero_agents() {
    let overview = overview(MIXED).await;
    for size in [(100, 20), (40, 20), (28, 20)] {
        let text = text(&overview, &select(0), size);
        let zero: Vec<_> = text.lines().filter(|l| l.contains("no age")).collect();
        assert_eq!(zero.len(), 1, "{text}");
        assert!(zero[0].contains("docs"), "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn long_and_wide_values_stay_in_their_columns() {
    let overview = overview(&[
        (
            "a-very-long-project-name-without-an-end",
            "a-machine-with-a-very-long-name",
            "/waiting/one/two/three/four/five/six/seven/eight/nine/ten/eleven/twelve/thirteen/fourteen",
        ),
        ("日本語のプロジェクト名前です", "vm", "/running/日本語/プロジェクト"),
    ])
    .await;
    assert_snapshot!("long_100", text(&overview, &select(0), (100, 14)));
    assert_snapshot!("long_40", text(&overview, &select(1), (40, 14)));
}

#[tokio::test(start_paused = true)]
async fn the_selected_row_is_visible_in_a_long_list() {
    let names: Vec<String> = (0..30).map(|n| format!("target-{n:02}")).collect();
    let targets: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), "bdd", "/empty/x"))
        .collect();
    let overview = overview(&targets).await;
    assert_snapshot!("long_list", text(&overview, &select(15), (60, 14)));
    for size in [(28, 8), (32, 9), (60, 14), (200, 50)] {
        for selected in 0..30 {
            let text = text(&overview, &select(selected), size);
            let row = text.lines().find(|line| line.contains('›'));
            assert!(row.is_some_and(|row| row.contains("targe")), "{text}");
            let details = format!("│ target-{selected:02} · orb");
            assert!(text.contains(&details), "{text}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn each_size_has_a_screen() {
    let mixed = overview(MIXED).await;
    let none = overview(&[]).await;
    let failed = Selector {
        selected: 4,
        failure: Some("mobile: cannot connect: ssh could not connect ".repeat(9)),
    };
    for width in (1..40).chain([60, 79, 80, 81, 100, 200]) {
        for height in 1..30 {
            for selector in [&select(0), &failed] {
                let text = text(&mixed, selector, (width, height));
                if width >= MIN_SIZE.0 && height >= MIN_SIZE.1 {
                    assert!(text.contains('›'), "{text}");
                    assert!(text.contains("⏎ bdm  t shell  q quit"), "{text}");
                    let wanted = selector.selected != 0 || text.contains("◆ api      2 waiting");
                    assert!(wanted, "{text}");
                    let failed = text.contains("✕ mobile: ");
                    assert_eq!(failed, selector.failure.is_some(), "{text}");
                }
            }
            text(&none, &select(0), (width, height));
        }
    }
    assert_snapshot!("smallest", text(&mixed, &failed, MIN_SIZE));
    assert_snapshot!("too_small", text(&mixed, &select(0), (20, 5)));
    assert_snapshot!("no_targets", text(&none, &select(0), (60, 10)));
}

#[test]
fn wraps_text_at_spaces_and_in_long_words() {
    assert_eq!(wrap("one two three", 7), ["one two", "three"]);
    assert_eq!(
        wrap("a /very/long/path", 6),
        ["a", "/very/", "long/p", "ath"]
    );
    assert_eq!(wrap("日本語", 4), ["日本", "語"]);
    assert_eq!(wrap("", 4), [""]);
}

#[test]
fn an_age_has_one_unit() {
    for (seconds, text) in [
        (0, "0s ago"),
        (59, "59s ago"),
        (60, "1m ago"),
        (7300, "2h ago"),
        (200_000, "2d ago"),
    ] {
        assert_eq!(age(Duration::from_secs(seconds)), text);
    }
}
