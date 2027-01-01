use beadmux_core::decisions::State;
use beadmux_core::delegate::deliver::{
    CheckResult, Finding, FindingState, ProposalDecision, PullRequestRef, Severity,
};
use beadmux_core::delegate::{
    HoldReason, HostMerge, ManualBlocker, OpenBlocker, RunStatus, SeparateWork, UnmergedBranch,
    UnmergedWork,
};
use beadmux_core::start::Preview;
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::delegate::DeliverOptions;
use crate::delegate::fixtures::{
    check_result, deliver_options, deliver_plan, deliver_status, implement_status, oid,
    plan_status, reconciliation, recovery_plan,
};
use crate::delegate::recovery::RecoveryRequest;
use crate::tui::app::{App, DelegateMsg, Msg, Overlay, RunData, update};
use crate::tui::start::Event;
use crate::tui::testutil::{key, loaded, press, select, type_text};
use crate::tui::view::render;

fn draw(app: &App) -> String {
    let backend = TestBackend::new(app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            render(app, frame);
        })
        .unwrap();
    terminal.backend().to_string()
}

/// `Tab` to the field of the start window with this label. `Advanced` must
/// show it.
fn go_to(app: &mut App, label: &str) {
    for _ in 0..30 {
        match &app.overlay {
            Some(Overlay::StartForm(form)) if form.field.label() == label => return,
            _ => update(app, key(KeyCode::Tab)),
        };
    }
    panic!("no field {label}");
}

/// Selects the coordinated mode with `c`, `h` or `l`, and comes back to it.
fn mode(app: &mut App, c: char) {
    go_to(app, "Workflow");
    press(app, c);
}

fn advanced(app: &mut App) {
    go_to(app, "Advanced");
    press(app, 'l');
}

/// `O` on the bead `id`, then the answer of the executor: `run`.
fn open(app: &mut App, id: &str, run: Option<RunStatus>) {
    select(app, id);
    press(app, 'O');
    let run = run.map(|status| RunData {
        status,
        found: None,
    });
    answer(app, 1, run);
}

/// The executor answers the command `request`, a read of the run.
fn answer(app: &mut App, request: u64, run: Option<RunData>) {
    answer_with(app, request, run, Some(deliver_options()));
}

fn answer_with(app: &mut App, request: u64, run: Option<RunData>, deliver: Option<DeliverOptions>) {
    let msg = DelegateMsg::Opened {
        run: run.map(Box::new),
        claimant: "Operator".to_owned(),
        deliver,
    };
    update(app, Msg::Delegate(request, msg));
}

/// The operator opens the window again, and the executor answers with the
/// choices `deliver`.
fn offer(app: &mut App, deliver: Option<DeliverOptions>) {
    update(app, key(KeyCode::Esc));
    press(app, 'O');
    answer_with(app, 2, None, deliver);
}

/// `O` on the bead `id` of the run after a reboot.
fn open_recovery(app: &mut App, id: &str) {
    select(app, id);
    press(app, 'O');
    let found = reconciliation();
    let mut status = implement_status();
    status.run = found.run.clone();
    let found = Some(found);
    answer(app, 1, Some(RunData { status, found }));
}

#[test]
fn the_window_while_the_executor_reads_the_runs() {
    let mut app = loaded(110, 24);
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'O');
    assert_snapshot!(draw(&app));
}

#[test]
fn the_start_form_of_a_plan_run() {
    let mut app = loaded(110, 24);
    open(&mut app, "bdtest-hkd", None);
    offer(&mut app, None);
    assert_snapshot!(draw(&app));
}

#[test]
fn the_start_form_of_an_implement_run_with_a_goal() {
    let mut app = loaded(110, 24);
    open(&mut app, "bdtest-hkd", None);
    offer(&mut app, None);
    mode(&mut app, 'l');
    advanced(&mut app);
    go_to(&mut app, "Goal");
    type_text(&mut app, "Make the login quick.");
    assert_snapshot!("implement_form", draw(&app));
    // The executor makes the plan.
    update(&mut app, key(KeyCode::Enter));
    assert_snapshot!("implement_form_starting", draw(&app));
}

#[test]
fn the_start_form_of_an_implement_run_with_a_profile_for_each_bead() {
    let mut app = loaded(110, 30);
    app.project.routing = crate::recommend::tests::fix_routing();
    open(&mut app, "bdtest-hkd", None);
    mode(&mut app, 'l');
    advanced(&mut app);
    go_to(&mut app, "Profiles");
    insta::assert_snapshot!("profiles_off", draw(&app));
    press(&mut app, 'l');
    insta::assert_snapshot!("profiles_on", draw(&app));
}

#[test]
fn a_run_with_independent_held_and_verified_beads() {
    let mut app = loaded(120, 44);
    open(&mut app, "bdtest-hkd.2", Some(implement_status()));
    assert_snapshot!("implement_run", draw(&app));
    // The question before the end of the run.
    press(&mut app, 'H');
    assert_snapshot!("implement_run_handoff_question", draw(&app));
}

#[test]
fn a_run_with_a_bead_that_an_unmerged_manual_blocker_holds() {
    let mut status = implement_status();
    status.selection.held.truncate(1);
    status.selection.held[0].reason = HoldReason::Unmerged {
        by: vec![UnmergedBranch {
            blocker: ManualBlocker {
                bead: "bdtest-hkd.7".to_owned(),
                branch: "bead/bdtest-hkd.7".to_owned(),
                released: None,
            },
            work: UnmergedWork::Commits {
                count: 2,
                base: "the base branch main".to_owned(),
                host: HostMerge::NotInBase,
            },
        }],
    };
    let mut app = loaded(120, 44);
    open(&mut app, "bdtest-hkd.2", Some(status));
    assert_snapshot!("implement_run_unmerged_blocker", draw(&app));
}

#[test]
fn a_run_with_a_bead_that_separate_blockers_hold() {
    let mut status = implement_status();
    status.selection.held.truncate(1);
    status.selection.held[0].reason = HoldReason::Separate(SeparateWork::Blockers {
        base: "the base branch main".to_owned(),
        missing: vec!["bdtest-hkd.7".to_owned()],
        open: vec![OpenBlocker {
            bead: "bdtest-hkd.1".to_owned(),
            branch: "bead/bdtest-hkd.1".to_owned(),
            commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            host: HostMerge::NotMerged,
        }],
    });
    let mut app = loaded(120, 44);
    open(&mut app, "bdtest-hkd.2", Some(status));
    assert_snapshot!("implement_run_separate_blockers", draw(&app));
}

#[test]
fn a_long_report_shows_the_number_of_hidden_lines() {
    let mut app = loaded(110, 20);
    open(&mut app, "bdtest-hkd.2", Some(implement_status()));
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_snapshot!(draw(&app));
}

#[test]
fn a_plan_run_with_the_accept_question() {
    let mut app = loaded(110, 24);
    open(&mut app, "bdtest-hkd", Some(plan_status()));
    assert_snapshot!("plan_run", draw(&app));
    press(&mut app, 'a');
    let preview = DelegateMsg::Preview {
        text: "[[bead]]\n".to_owned(),
        summary: "Beads: 2 (2 to make)\n  parser [make] P2 task: Parse the list\n      parent: bdtest-hkd\n  docs [make] P2 chore: Document the list\n      parent: bdtest-hkd\n      after: parser\nQuestions: 1\n  1. Which format?\n".to_owned(),
    };
    update(&mut app, Msg::Delegate(2, preview));
    assert_snapshot!("plan_run_accept_question", draw(&app));
}

/// The sizes of the snapshots of a deliver run: a usual screen and a screen
/// with 80 columns.
const SIZES: [(&str, u16); 2] = [("", 120), ("_80", 80)];

#[test]
fn the_start_form_of_a_deliver_run() {
    for (suffix, width) in SIZES {
        let mut app = loaded(width, 26);
        open(&mut app, "bdtest-hkd", None);
        mode(&mut app, 'h');
        assert_snapshot!(format!("deliver_form_local{suffix}"), draw(&app));
        // Publishing to the first remote.
        go_to(&mut app, "Publishing");
        press(&mut app, 'l');
        update(&mut app, key(KeyCode::Tab));
        assert_snapshot!(format!("deliver_form_publishing{suffix}"), draw(&app));
    }
    // A remote that bdm cannot publish to.
    let mut app = loaded(80, 26);
    open(&mut app, "bdtest-hkd", None);
    mode(&mut app, 'h');
    go_to(&mut app, "Publishing");
    press(&mut app, 'h');
    assert!(draw(&app).contains("bdm cannot publish to the remote backup: no GitHub URL"));
}

/// The form asks for a plan, and the executor gives the plan of `authorized`.
fn confirm(app: &mut App, authorized: bool) {
    open(app, "bdtest-hkd", None);
    mode(app, 'h');
    update(app, key(KeyCode::Enter));
    let plan = deliver_plan(authorized, |facts| {
        if authorized {
            facts.hooks = vec!["pre-push".to_owned()];
        }
    });
    let result = Ok(Box::new(Preview::Coordinated(Box::new(plan))));
    update(
        app,
        Msg::Start(Box::new(Event::Previewed { id: 1, result })),
    );
}

#[test]
fn the_start_text_shows_the_full_publishing_authority() {
    let mut app = loaded(120, 50);
    confirm(&mut app, false);
    assert_snapshot!("deliver_start_local", draw(&app));
    let mut app = loaded(80, 50);
    confirm(&mut app, true);
    assert_snapshot!("deliver_start_publishing_80", draw(&app));

    // On a small screen, the question shows only at the end of the text.
    let mut app = loaded(80, 24);
    confirm(&mut app, true);
    assert_snapshot!("deliver_start_small_top", draw(&app));
    press(&mut app, 'G');
    assert_snapshot!("deliver_start_small_end", draw(&app));
}

#[test]
fn each_part_of_the_start_text_can_be_on_a_small_screen() {
    let mut app = loaded(80, 24);
    confirm(&mut app, true);
    // Without the frame, the spaces and the line breaks.
    let mut seen = String::new();
    for _ in 0..80 {
        for line in draw(&app).lines() {
            let mut cells = line.split('│');
            // The left panel can have a frame of its own.
            let part = cells.by_ref().max_by_key(|cell| cell.chars().count());
            seen.push_str(
                &part
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            seen.push(' ');
        }
        press(&mut app, 'j');
    }
    for part in [
        "remote: origin (git@github.test:acme/app.git)",
        "bdm pushes bdm-deliver/<run id> to origin and opens one pull request to main",
        "never with force, and never to the target branch.",
        "This also covers later commits of this proposal that you did not see.",
        "Each publish overwrites the title and the text of the pull request, without a new",
        "held: these git hooks hold each push, and bdm does not run them: pre-push",
    ] {
        assert!(seen.contains(part), "{part}");
    }
}

#[test]
fn a_deliver_run_with_a_ready_proposal() {
    for (suffix, width) in SIZES {
        let mut app = loaded(width, 60);
        open(
            &mut app,
            "bdtest-hkd.1",
            Some(deliver_status(true, |_, _| {})),
        );
        assert_snapshot!(format!("deliver_run_ready{suffix}"), draw(&app));
        press(&mut app, 'X');
        assert_snapshot!(format!("deliver_run_reject{suffix}"), draw(&app));
    }
}

#[test]
fn a_deliver_run_that_is_not_ready_shows_each_reason() {
    let status = || {
        deliver_status(false, |facts, _| {
            let proposal = &mut facts.proposal;
            proposal.checks = vec![check_result(
                "test",
                true,
                CheckResult::Failed {
                    reason: "exit 101".to_owned(),
                },
            )];
            proposal.findings.push(Finding {
                id: 1,
                review: "bdm-review-1".to_owned(),
                commit: oid('c'),
                bead: Some("bdtest-hkd.2".to_owned()),
                severity: Severity::High,
                text: "The store\u{202e} loses a\u{1b}[31m session".to_owned(),
                state: FindingState::Open,
            });
            proposal.decisions = vec!["bdtest-dec".to_owned()];
            facts.decisions.push(ProposalDecision {
                id: "bdtest-dec".to_owned(),
                title: Some("Keep the old store?".to_owned()),
                disputed: false,
                state: Some(State::Open),
            });
        })
    };
    for (suffix, width) in SIZES {
        let mut app = loaded(width, 74);
        open(&mut app, "bdtest-hkd.1", Some(status()));
        assert_snapshot!(format!("deliver_run_not_ready{suffix}"), draw(&app));
    }
}

#[test]
fn a_deliver_run_with_stale_evidence() {
    let status = || {
        deliver_status(false, |facts, _| {
            facts.proposal.head = Some(oid('d'));
            facts.branch = Some(oid('d'));
        })
    };
    for (suffix, width) in SIZES {
        let mut app = loaded(width, 60);
        open(&mut app, "bdtest-hkd.1", Some(status()));
        assert_snapshot!(format!("deliver_run_stale{suffix}"), draw(&app));
    }
}

#[test]
fn a_deliver_run_with_a_failed_publication() {
    let status = || {
        deliver_status(true, |facts, _| {
            let done = &mut facts.proposal.publication;
            done.pushed = Some(oid('c'));
            done.pull_request = Some(PullRequestRef {
                number: 7,
                url: "https://github.test/acme/app/pull/7".to_owned(),
            });
            done.error = Some("gh api: HTTP 502".to_owned());
        })
    };
    for (suffix, width) in SIZES {
        let mut app = loaded(width, 60);
        open(&mut app, "bdtest-hkd.1", Some(status()));
        assert_snapshot!(
            format!("deliver_run_failed_publication{suffix}"),
            draw(&app)
        );
    }
}

#[test]
fn the_recovery_summary_of_a_run_after_a_reboot() {
    let mut app = loaded(120, 90);
    open_recovery(&mut app, "bdtest-hkd.3");
    assert_snapshot!("recovery_summary", draw(&app));
}

#[test]
fn the_question_of_a_recovery_action() {
    let mut app = loaded(120, 30);
    for (c, name, request) in [
        (
            't',
            "recovery_question_restart",
            RecoveryRequest::Restart("bdtest-hkd.3".to_owned()),
        ),
        (
            'c',
            "recovery_question_coordinator",
            RecoveryRequest::ReplaceCoordinator,
        ),
    ] {
        open_recovery(&mut app, "bdtest-hkd.3");
        press(&mut app, c);
        let plan = Box::new(recovery_plan(&reconciliation(), request));
        update(
            &mut app,
            Msg::Delegate(2, DelegateMsg::RecoveryPlanned(plan)),
        );
        assert_snapshot!(name, draw(&app));
        app = loaded(120, 30);
    }
}

#[test]
fn a_small_screen_wraps_the_summary_and_keeps_the_close_hint() {
    let mut app = loaded(80, 24);
    open_recovery(&mut app, "bdtest-hkd");
    assert_snapshot!("recovery_summary_small", draw(&app));
}

#[test]
fn the_notice_of_a_run_that_needs_the_operator() {
    let mut app = loaded(80, 24);
    let run = "run-0123abcd".to_owned();
    update(&mut app, Msg::RunNeedsAttention(run));
    let screen = draw(&app);
    let expected = "! Press O: the delegated run run-0123abcd needs you.";
    assert!(screen.contains(expected), "{screen}");
}
