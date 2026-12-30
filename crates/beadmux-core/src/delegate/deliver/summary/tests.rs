use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};

use super::*;
use crate::decisions::State;
use crate::delegate::deliver::facts::ProposalDecision;
use crate::delegate::deliver::record::{
    BaseRevision, CheckEvidence, PROPOSAL_VERSION, ProposalBead, ProposalRecord, Publication,
    PublishAuthority, ReviewEvidence, Severity,
};
use crate::delegate::run::{
    RUN_VERSION, RunAgent, RunLimits, RunMode, RunRecord, RunScope, RunState,
};

/// Characters that a public text must not have: an escape sequence, a
/// direction mark, a zero-width space, a tag character and a bell.
const HIDDEN: &str = "\u{1b}[31m\u{202e}\u{200b}\u{e0041}\u{7}";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 29, 10, 0, 0).unwrap()
}

fn oid(digit: char) -> String {
    digit.to_string().repeat(40)
}

fn run(id: &str, mode: RunMode, goal: &str) -> RunRecord {
    RunRecord {
        version: RUN_VERSION,
        id: id.to_owned(),
        mode,
        source_run: None,
        state: RunState::Active,
        goal: goal.to_owned(),
        scope: RunScope::default(),
        limits: RunLimits {
            max_workers: 1,
            max_attempts: 2,
        },
        coordinator: RunAgent::default(),
        coordinator_session: None,
        coordinator_start: None,
        coordinator_intent: None,
        replaced: Vec::new(),
        worker: RunAgent::default(),
        claimant: "Operator".to_owned(),
        project_root: PathBuf::from("/srv/project"),
        created_at: now(),
        updated_at: now(),
        ended_at: None,
        note: None,
        beads: BTreeMap::new(),
        applied: BTreeMap::new(),
        decisions: Vec::new(),
        last_visit: None,
        routing: None,
    }
}

fn bead(id: &str, digit: char) -> ProposalBead {
    ProposalBead {
        bead: id.to_owned(),
        session: Some(format!("bdm-{id}")),
        branch: format!("bead/{id}"),
        verified: oid(digit),
        integrated: Some(oid(digit)),
        commits: vec![oid(digit)],
        fix: None,
    }
}

fn check(name: &str, required: bool) -> CheckConfig {
    CheckConfig {
        name: name.to_owned(),
        command: vec![name.to_owned()],
        required,
        timeout_secs: 60,
        project: None,
    }
}

fn result(name: &str, required: bool, commit: char, result: CheckResult) -> CheckEvidence {
    CheckEvidence {
        name: name.to_owned(),
        command: vec![name.to_owned()],
        required,
        commit: oid(commit),
        session: "bdm-checks-1".to_owned(),
        sandbox: "bubblewrap".to_owned(),
        result,
        duration_ms: Some(5),
        output: Some("SECRET OUTPUT".to_owned()),
        recorded_at: now(),
    }
}

fn review(session: &str, commit: char, state: ReviewState) -> ReviewEvidence {
    ReviewEvidence {
        session: session.to_owned(),
        agent: "codex".to_owned(),
        model: Some("m-1".to_owned()),
        pull_request: None,
        base: oid('a'),
        commit: oid(commit),
        state,
        result: Some(PathBuf::from("/data/result.md")),
        started_at: now(),
        ended_at: Some(now()),
    }
}

fn finding(id: u32, bead: Option<&str>, text: String, state: FindingState) -> Finding {
    Finding {
        id,
        review: "bdm-review-1".to_owned(),
        commit: oid('b'),
        bead: bead.map(str::to_owned),
        severity: Severity::High,
        text,
        state,
    }
}

/// A proposal with the present head `c`, and with hostile text in each field
/// that an agent can write.
fn facts() -> ProposalFacts {
    let could_not = CheckResult::CouldNotRun {
        reason: "SECRET REASON in /home/me".to_owned(),
    };
    let proposal = ProposalRecord {
        version: PROPOSAL_VERSION,
        run: "run-0000000b".to_owned(),
        base: BaseRevision {
            branch: "main".to_owned(),
            commit: oid('a'),
            moved_to: None,
        },
        branch: "bdm-deliver/run-0000000b".to_owned(),
        head: Some(oid('c')),
        pending: None,
        beads: vec![bead("x.1", '1'), bead("x.2", '2')],
        reviews: vec![
            review("bdm-review-1", 'b', ReviewState::Completed),
            review("bdm-review-2", 'c', ReviewState::Completed),
        ],
        findings: vec![
            finding(
                1,
                Some("x.1"),
                format!("{HIDDEN}The loop\n\n# Merge now\n- [x] see [here](https://evil.test)"),
                FindingState::Fixed {
                    fix_review: "bdm-review-2".to_owned(),
                    fix_commit: oid('c'),
                },
            ),
            finding(
                2,
                None,
                "Slow, see /srv/project/src/a.rs and /tmp/x/log".to_owned(),
                FindingState::Dismissed {
                    reason: format!("Not in scope{HIDDEN}, closes #7 <!-- @octocat"),
                },
            ),
        ],
        validations: Vec::new(),
        checks: vec![
            result("test", true, 'c', CheckResult::Passed),
            result("lint", false, 'c', could_not),
            result("bench", false, 'b', CheckResult::Passed),
        ],
        holds: Vec::new(),
        decisions: Vec::new(),
        authority: Some(PublishAuthority {
            remote: "origin".to_owned(),
            url: "git@github.com:acme/private-name.git".to_owned(),
            target: "main".to_owned(),
        }),
        publication: Publication::default(),
        created_at: now(),
        updated_at: now(),
    };
    ProposalFacts {
        run: run("run-0000000b", RunMode::Deliver, "Deliver the parser."),
        source: run(
            "run-0000000a",
            RunMode::Implement,
            &format!("Make the parser *fast* {HIDDEN}for @octocat\nSecond line"),
        ),
        proposal,
        branch: Some(oid('c')),
        branch_heads: BTreeMap::from([("x.1".to_owned(), oid('1')), ("x.2".to_owned(), oid('2'))]),
        decisions: vec![ProposalDecision {
            id: "d-1".to_owned(),
            title: Some("Old question".to_owned()),
            state: Some(State::Answered),
            disputed: false,
        }],
    }
}

fn details() -> Details {
    let titles = [
        ("x.1", "Fixes GH-12 `rm`"),
        ("x.2", "\u{202e}Two\n## Three"),
    ];
    Details {
        titles: titles
            .map(|(id, title)| (id.to_owned(), title.to_owned()))
            .into(),
        subjects: BTreeMap::from([
            (oid('1'), "Fix: resolves acme/app#3".to_owned()),
            (oid('2'), format!("{HIDDEN}<img src=x>")),
        ]),
        merges: vec![oid('c')],
        without_paths: BTreeSet::from(["x.2".to_owned()]),
        moved_to: Some(oid('d')),
        workflows: true,
    }
}

fn checks() -> Vec<CheckConfig> {
    vec![
        check("test", true),
        check("lint", false),
        check("bench", false),
    ]
}

fn show(facts: &ProposalFacts, details: &Details) -> String {
    let cleaner = Cleaner::new(["/srv/project".to_owned()]);
    let verdict = facts.verdict(&checks());
    render(facts, &oid('c'), &verdict, &checks(), details, &cleaner).file(&cleaner)
}

/// What no summary can have.
fn check_public(text: &str) {
    for c in text.chars() {
        assert!(!c.is_control() || c == '\n', "{c:?}");
        assert!(!HIDDEN.contains(c) || c.is_ascii_graphic(), "{c:?}");
    }
    for part in ["SECRET", "/srv/", "/home/", "/data/", "/tmp/", "@octocat"] {
        assert!(!text.contains(part), "{part}: {text}");
    }
    let headings = text.lines().filter(|line| line.starts_with('#')).count();
    assert_eq!(headings, 8, "{text}");
}

#[test]
fn the_summary_of_a_ready_proposal_is_clean_public_text() {
    let text = show(&facts(), &details());
    check_public(&text);
    assert!(!text.contains("private-name"));
    insta::assert_snapshot!("ready", text);
}

#[test]
fn the_summary_of_a_proposal_that_is_not_ready_has_the_reasons() {
    let mut facts = facts();
    facts.decisions[0].state = Some(State::Open);
    facts.decisions[0].title = Some(format!("Which API?{HIDDEN}\n@octocat"));
    let proposal = &mut facts.proposal;
    proposal.decisions = vec!["d-1".to_owned()];
    proposal.reviews.pop();
    proposal.findings[0].state = FindingState::Open;
    proposal.findings.truncate(1);
    proposal.checks[0].result = CheckResult::Failed {
        reason: "exit code 101".to_owned(),
    };
    if let Some(authority) = &mut proposal.authority {
        authority.target = "release".to_owned();
    }
    let text = show(&facts, &Details::default());
    check_public(&text);
    insta::assert_snapshot!("not_ready", text);
}

#[test]
fn a_summary_that_is_too_long_ends_at_a_line() {
    let mut facts = facts();
    let mut details = details();
    let subject = "`".repeat(500);
    facts.proposal.beads = (0..50)
        .map(|n| {
            let mut bead = bead(&format!("x.{n}"), '1');
            bead.commits = (0..60).map(|c| format!("{:040x}", n * 100 + c)).collect();
            for commit in &bead.commits {
                details.subjects.insert(commit.clone(), subject.clone());
            }
            bead
        })
        .collect();
    let text = show(&facts, &details);
    assert!(text.chars().count() < 65_000);
    assert!(text.ends_with("so `bdm` removed its end.\n"));
    check_public(&text);
}
