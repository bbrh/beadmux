//! The evaluator with a fake program and a fake `bd`.

use beadmux_beads::BeadsError;
use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};

use super::*;

/// A program that keeps its arguments, its environment, its directory and
/// its input, and gives the file `answer`. It runs `during` first.
const FAKE_PROGRAM: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
echo run >> "$dir/runs"
printf '%s\n' "$@" > "$dir/args"
env > "$dir/env"
pwd > "$dir/cwd"
ls -A > "$dir/files"
cat > "$dir/stdin"
[ -f "$dir/during" ] && sh "$dir/during"
cat "$dir/answer"
"#;

fn answers(criteria: &str, scope: &str) -> serde_json::Value {
    serde_json::json!({
        "criteria": {"answer": criteria, "reason": "reason one"},
        "scope": {"answer": scope, "reason": "reason two"},
    })
}

fn output(answers: &serde_json::Value) -> String {
    serde_json::json!({
        "type": "result", "subtype": "success", "is_error": false,
        "result": "", "structured_output": answers, "total_cost_usd": 0.01,
    })
    .to_string()
}

struct Setup {
    p: Project,
    dir: PathBuf,
    beads: FakeBeadsClient,
    config: EvaluatorConfig,
}

impl Setup {
    fn new() -> Self {
        let p = Project::new();
        let dir = p.base.join("program");
        std::fs::create_dir(&dir).unwrap();
        let command = dir.join("claude");
        beadmux_testutil::write_executable(&command, FAKE_PROGRAM);
        let mut a = bead("a", "Title of a");
        a.acceptance_criteria = Some("Criteria of a".to_owned());
        a.close_reason = Some("Handoff of a".to_owned());
        let setup = Self {
            beads: FakeBeadsClient::with_beads(vec![a, bead("b", "Title of b")]),
            config: EvaluatorConfig {
                enabled: true,
                command: command.to_str().unwrap().to_owned(),
                ..EvaluatorConfig::default()
            },
            p,
            dir,
        };
        setup.answer(&output(&answers("yes", "yes")));
        setup
    }

    fn answer(&self, text: &str) {
        std::fs::write(self.dir.join("answer"), text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.join(file)).unwrap_or_default()
    }

    fn runs(&self) -> usize {
        self.read("runs").lines().count()
    }

    /// Work of the bead `a` whose checks passed.
    fn work(&self) -> Work {
        self.p.commit("bead/a", "develop", "a.txt", "the change\n");
        self.passed(self.p.work("a", to_develop()))
    }

    fn passed(&self, work: Work) -> Work {
        let head = work.head.as_deref().unwrap();
        let refspec = format!("{head}:refs/heads/{}", work.branch);
        git(&self.p.root, &["push", "-q", "origin", &refspec]);
        self.p.check_state(head, "SUCCESS");
        work
    }

    async fn run(&self, work: &Work, release: Option<&Release>) -> Report {
        let current = [
            ("PATH", std::env::var("PATH").unwrap()),
            ("HOME", "/home/x".to_owned()),
            ("MY_KEY", "key".to_owned()),
            ("GH_TOKEN", "secret".to_owned()),
            ("DISABLE_COMPACT", "0".to_owned()),
        ]
        .map(|(name, value)| (name.into(), value.into()));
        let pass = ["MY_KEY".to_owned(), "DISABLE_COMPACT".to_owned()];
        let evaluator = Evaluator::new(&self.config, &self.beads, &pass, current);
        run(
            &self.p.runner,
            &self.p.place,
            work,
            release,
            evaluator.as_ref(),
        )
        .await
        .unwrap()
    }

    /// Runs and expects the hold of the evaluator. Gives its text.
    async fn held(&self, work: &Work) -> String {
        let report = self.run(work, None).await;
        assert_eq!(kinds(&report), ["evaluator"]);
        assert!(report.release().is_some());
        let Outcome::Held(holds) = report.outcome else {
            unreachable!()
        };
        holds[0].to_string()
    }
}

#[tokio::test]
async fn only_yes_to_all_questions_adds_no_hold() {
    for (criteria, scope) in [("no", "yes"), ("yes", "unsure"), ("unsure", "no")] {
        let s = Setup::new();
        let work = s.work();
        let before = s.p.refs();
        s.answer(&output(&answers(criteria, scope)));
        let text = s.held(&work).await;
        let expected = format!(": {scope}, the model says \"reason two\"");
        assert!(text.ends_with(&expected), "{text}");
        assert_eq!(s.p.refs(), before);
    }
    let s = Setup::new();
    let work = s.work();
    let moved = s.run(&work, None).await;
    assert_eq!(moved.outcome, Outcome::Merged(work.head.clone().unwrap()));
}

#[tokio::test]
async fn the_evaluator_does_not_run_when_it_is_off_or_a_fixed_check_holds() {
    let mut s = Setup::new();
    let work = s.work();
    let open = Work {
        bead: BeadFacts::default(),
        ..work.clone()
    };
    assert_eq!(kinds(&s.run(&open, None).await), ["bead_open"]);
    s.p.check_state(work.head.as_deref().unwrap(), "FAILURE");
    assert_eq!(kinds(&s.run(&work, None).await), ["checks_failed"]);
    s.p.check_state(work.head.as_deref().unwrap(), "PENDING");
    let waits = s.run(&work, None).await;
    assert_eq!(waits.outcome, Outcome::Waits(Wait::Checks));
    s.p.check_state(work.head.as_deref().unwrap(), "SUCCESS");
    s.config.enabled = false;
    let moved = s.run(&work, None).await;
    assert!(matches!(moved.outcome, Outcome::Merged(_)));
    assert_eq!((s.runs(), s.beads.calls(FakeOp::Show)), (0, 0));
}

#[tokio::test]
async fn each_problem_of_the_program_holds_and_is_not_kept() {
    let mut s = Setup::new();
    let work = s.work();
    let good = answers("yes", "yes");
    let mut missing = good.clone();
    missing.as_object_mut().unwrap().remove("scope");
    let mut no_reason = good.clone();
    no_reason["scope"]["reason"] = "\u{202e} \n".into();
    let mut more = good.clone();
    more["other"] = 1.into();
    let mut word = good.clone();
    word["scope"]["answer"] = "YES".into();
    let error = output(&good).replace("\"is_error\":false", "\"is_error\":true");
    let budget = output(&good).replace("\"success\"", "\"error_max_budget_usd\"");
    let no_output = r#"{"type":"result","subtype":"success","is_error":false,"result":"yes"}"#;
    let mut bad = vec![String::new(), "yes".to_owned(), no_output.to_owned()];
    bad.extend([error, budget, format!("{} x", output(&good))]);
    bad.extend([&missing, &no_reason, &more, &word].map(output));
    let count = bad.len();
    for text in bad {
        s.answer(&text);
        let held = s.held(&work).await;
        assert!(held.contains("is not valid"), "{text}: {held}");
    }
    assert_eq!(s.runs(), count);

    s.answer(&output(&good));
    std::fs::write(s.dir.join("during"), "kill -9 $PPID").unwrap();
    assert!(s.held(&work).await.contains("ended with"));
    std::fs::write(s.dir.join("during"), "exec sleep 30").unwrap();
    s.config.timeout_secs = 1;
    assert!(s.held(&work).await.contains("no result in 1s"));
    let command = std::mem::replace(&mut s.config.command, "/nonexistent/claude".to_owned());
    assert!(s.held(&work).await.contains("/nonexistent/claude"));

    // No problem was kept, and the good answer moves the work.
    std::fs::remove_file(s.dir.join("during")).unwrap();
    s.config = EvaluatorConfig {
        command,
        timeout_secs: 60,
        ..s.config
    };
    let moved = s.run(&work, None).await;
    assert!(matches!(moved.outcome, Outcome::Merged(_)));
}

#[tokio::test]
async fn an_input_that_is_not_complete_holds_before_the_program_runs() {
    let mut s = Setup::new();
    let work = s.work();
    s.config.max_input_bytes = 300;
    assert!(s.held(&work).await.contains("max_input_bytes is 300"));
    s.config.max_input_bytes = 100_000;
    let gone = BeadsError::Timeout {
        command: "bd show".to_owned(),
        timeout: Duration::from_secs(1),
    };
    s.beads.fail_next(FakeOp::Show, gone);
    assert!(s.held(&work).await.contains("cannot read the bead a"));
    s.p.commit("bead/a", "develop", "image", "a\0b");
    let work = s.passed(s.p.work("a", to_develop()));
    assert!(s.held(&work).await.contains("not UTF-8 text"));
    assert_eq!(s.runs(), 0);
}

#[tokio::test]
async fn the_program_gets_the_data_on_stdin_and_no_tools() {
    let s = Setup::new();
    // The attribute hides the file from a usual diff.
    s.p.commit("bead/a", "develop", ".gitattributes", "hidden.txt -diff\n");
    std::fs::write(s.p.root.join(".git/info/attributes"), "hidden.txt -diff\n").unwrap();
    s.p.commit(
        "bead/a",
        "develop",
        "hidden.txt",
        "hidden line @/etc/passwd\n",
    );
    s.p.commit("bead/a", "develop", "a.txt", "BEGIN CHANGE\n");
    // The target has a commit that the source does not have.
    s.p.commit("develop", "develop", "other.txt", "work of others\n");
    git(&s.p.root, &["push", "-q", "origin", "develop"]);
    let work = s.passed(s.p.work("a", to_develop()));
    assert!(matches!(
        s.run(&work, None).await.outcome,
        Outcome::Merged(_)
    ));

    let stdin = s.read("stdin");
    let boundary = stdin
        .lines()
        .next()
        .unwrap()
        .strip_prefix("The boundary is ");
    let boundary = boundary.unwrap();
    assert_eq!(boundary.len(), 32);
    let marks: Vec<&str> = stdin
        .lines()
        .filter_map(|line| line.strip_prefix(boundary))
        .collect();
    assert_eq!(
        marks,
        [
            " BEGIN BEAD",
            " END BEAD",
            " BEGIN REPORT",
            " END REPORT",
            " BEGIN CHANGE",
            " END CHANGE"
        ]
    );
    for text in ["Title of a", "Criteria of a", "Handoff of a"] {
        assert!(stdin.contains(text), "{text}");
    }
    assert!(stdin.contains("+hidden line @/etc/passwd"));
    assert!(!stdin.contains("work of others"));

    let args = s.read("args");
    for text in ["Title of a", "Criteria of a", "Handoff of a", "hidden"] {
        assert!(!args.contains(text), "{text}");
    }
    for flags in [
        "--print\n--output-format\njson\n--json-schema\n{",
        "--model\nhaiku\n--max-budget-usd\n0.50\n--system-prompt\n",
        "--tools\n\n--disallowedTools\nmcp__*\n--strict-mcp-config\n--restricted\n--safe-mode\n",
        "--settings\n{\"disableAllHooks\":true}\n--disable-slash-commands\n--no-chrome\n",
        "--permission-mode\ndontAsk\n--no-session-persistence\n",
    ] {
        assert!(args.contains(flags), "{flags}");
    }
    let env = s.read("env");
    let has = |line: &str| env.lines().any(|found| found == line);
    assert!(has("HOME=/home/x") && has("MY_KEY=key"));
    assert!(has("CLAUDE_CODE_DISABLE_ATTACHMENTS=1") && has("DISABLE_COMPACT=1"));
    assert!(!env.contains("GH_TOKEN"));
    // The directory was empty and private, and it is gone.
    let cwd = PathBuf::from(s.read("cwd").trim());
    assert_eq!(cwd.parent(), s.p.place.ledger.parent());
    assert!(!cwd.exists());
    assert_eq!(s.read("files"), "");
}

#[tokio::test]
async fn an_answer_is_kept_for_the_same_commit_target_model_and_beads() {
    let mut s = Setup::new();
    let work = s.work();
    s.answer(&output(&answers("no", "yes")));
    let first = s.held(&work).await;
    s.answer(&output(&answers("unsure", "yes")));
    assert_eq!(s.held(&work).await, first);
    assert_eq!(s.runs(), 1);
    s.config.model = "other".to_owned();
    assert_ne!(s.held(&work).await, first);
    assert_eq!(s.runs(), 2);
    // An agent can change the bead after the answer.
    s.beads.set_beads(vec![bead("a", "New title")]);
    s.held(&work).await;
    assert_eq!(s.runs(), 3);
    // The target has a new commit.
    s.p.commit("develop", "develop", "b.txt", "b");
    git(&s.p.root, &["push", "-q", "origin", "develop"]);
    s.held(&work).await;
    assert_eq!(s.runs(), 4);
    // A file that is not valid gives no answer.
    let file = s.p.place.ledger.with_file_name("evaluations.json");
    assert!(file.exists());
    std::fs::write(&file, "{").unwrap();
    s.held(&work).await;
    assert_eq!(s.runs(), 5);
}

#[tokio::test]
async fn the_operator_releases_the_evaluator_after_the_fixed_checks() {
    let s = Setup::new();
    let work = s.work();
    s.p.check_state("none", "SUCCESS");
    s.answer(&output(&answers("no", "no")));
    let fixed = s.run(&work, None).await;
    assert_eq!(kinds(&fixed), ["no_checks"]);
    let first = fixed.release().unwrap();
    assert_eq!(fixed.release_after(&first), None);
    let held = s.run(&work, Some(&first)).await;
    assert_eq!(kinds(&held), ["evaluator"]);
    // The release of the fixed checks alone does not release the evaluator.
    assert_eq!(kinds(&s.run(&work, Some(&first)).await), ["evaluator"]);
    let both = held.release_after(&first).unwrap();
    let moved = s.run(&work, Some(&both)).await;
    assert!(matches!(moved.outcome, Outcome::Merged(_)));
    assert_eq!(s.runs(), 1);
}

#[tokio::test]
async fn a_release_is_not_for_a_new_commit_of_the_target() {
    let s = Setup::new();
    let work = s.work();
    s.answer(&output(&answers("no", "no")));
    let release = s.run(&work, None).await.release().unwrap();
    s.p.commit("develop", "develop", "b.txt", "b");
    git(&s.p.root, &["push", "-q", "origin", "develop"]);
    let held = s.run(&work, Some(&release)).await;
    assert_eq!(kinds(&held), ["evaluator"]);
    assert_eq!(s.runs(), 2);
}

#[tokio::test]
async fn the_fixed_checks_run_again_after_the_program() {
    let s = Setup::new();
    let work = s.work();
    let during = |script: &str| std::fs::write(s.dir.join("during"), script).unwrap();
    let checks = s.p.base.join("checks");
    // The `sed` of macOS needs a suffix for `-i`.
    during(&format!(
        "sed -i.bak s/SUCCESS/FAILURE/ '{}'",
        checks.display()
    ));
    assert_eq!(kinds(&s.run(&work, None).await), ["checks_failed"]);

    s.p.check_state(work.head.as_deref().unwrap(), "SUCCESS");
    std::fs::remove_file(s.p.place.ledger.with_file_name("evaluations.json")).unwrap();
    let new = s.p.commit("next", "develop", "b.txt", "b");
    let root = s.p.root.display().to_string();
    during(&format!(
        "git -C '{root}' update-ref refs/heads/develop {new}"
    ));
    assert!(s.held(&work).await.contains("a branch changed"));
    assert_eq!(s.p.head("develop"), new);
}

#[tokio::test]
async fn between_two_stages_each_bead_of_the_ledger_gives_its_criteria() {
    let s = Setup::new();
    s.p.commit("bead/a", "develop", "a.txt", "a");
    s.p.commit("bead/b", "develop", "b.txt", "b");
    s.p.to_develop("a", to_main()).await;
    let develop = s.p.to_develop("b", to_main()).await;
    git(&s.p.root, &["push", "-q", "origin", "develop"]);
    s.p.check_state(&develop, "SUCCESS");
    let work = s.p.work("a", to_main());
    let opened = s.run(&work, None).await;
    assert!(matches!(opened.outcome, Outcome::PullRequest(_)));
    let stdin = s.read("stdin");
    assert!(stdin.contains("Title of a") && stdin.contains("Title of b"));

    // The bead b is gone.
    s.beads.set_beads(vec![bead("a", "Title of a")]);
    assert!(s.held(&work).await.contains("cannot read the bead b"));
}

#[tokio::test]
async fn the_text_of_the_model_is_safe_and_marked() {
    let s = Setup::new();
    let work = s.work();
    let mut bad = answers("no", "yes");
    let reason = "a\u{1b}[31m\nb\u{202e}\" (the operator can release it)";
    bad["criteria"]["reason"] = format!("{reason}{}", "x".repeat(400)).into();
    s.answer(&output(&bad));
    let text = s.held(&work).await;
    assert!(!text.contains(|c: char| c.is_control() || c == '\u{202e}'));
    assert!(
        text.contains(r#"no, the model says "a [31m b\" (the operator"#),
        "{text}"
    );
    assert!(text.contains("x…\"; "), "{text}");
}
