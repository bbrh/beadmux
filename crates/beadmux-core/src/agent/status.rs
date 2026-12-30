//! Pane rules and the status precedence (ARCHITECTURE 8.6).
//!
//! The functions here do not read the clock. The caller gives the time, so
//! tests are deterministic.

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::agent::def::{AgentDef, PaneRule};
use crate::agent::hook::{HookRecord, HookStatus};
use crate::session::model::{AgentStatus, TmuxState};

/// The time after the start during which no signal gives `Starting`.
pub const STARTING_PERIOD: TimeDelta = TimeDelta::seconds(30);
/// The time after which a `running` hook with no `Running` pane match gives `Idle`.
pub const RUNNING_STALE_AFTER: TimeDelta = TimeDelta::seconds(10);
/// The longest time that an idle pane gives `Starting` for a run with a start
/// prompt. In a trial with a slow sandbox, Codex started the turn 137 seconds
/// after its start.
pub const START_PROMPT_LIMIT: TimeDelta = TimeDelta::minutes(5);
/// A tracker follows the run from its start when its first capture comes
/// before this time. No turn ends so early.
const FOLLOW_FROM: TimeDelta = TimeDelta::seconds(3);
/// A longer time between two captures can hide a complete turn.
const FOLLOW_GAP: TimeDelta = TimeDelta::seconds(10);

/// The status that a pane rule gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneStatus {
    /// The agent works on a turn.
    Running,
    /// The agent waits for the operator.
    Waiting,
    /// The agent waits for a new prompt.
    Idle,
}

impl From<PaneStatus> for AgentStatus {
    fn from(status: PaneStatus) -> Self {
        match status {
            PaneStatus::Running => AgentStatus::Running,
            PaneStatus::Waiting => AgentStatus::Waiting,
            PaneStatus::Idle => AgentStatus::Idle,
        }
    }
}

/// Removes ANSI escape sequences (CSI, OSC, DCS and others) and control
/// characters other than newline and tab.
pub fn strip_ansi(text: &str) -> String {
    const ESC: char = '\u{1b}';
    const BEL: char = '\u{7}';
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // Skips a string sequence that ends with ST (`ESC \`) or, when `bel` is
    // true, with BEL.
    let skip_string = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>, bel: bool| {
        while let Some(c) = chars.next() {
            if bel && c == BEL {
                break;
            }
            if c == ESC {
                if chars.peek() == Some(&'\\') {
                    chars.next();
                }
                break;
            }
        }
    };
    while let Some(c) = chars.next() {
        match c {
            ESC => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']') => skip_string(&mut chars, true),
                Some('P' | 'X' | '^' | '_') => skip_string(&mut chars, false),
                // An intermediate byte, for example `ESC ( B`, takes one more character.
                Some('\u{20}'..='\u{2f}') => {
                    chars.next();
                }
                Some(_) | None => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn skip_csi(chars: &mut impl Iterator<Item = char>) {
    for c in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            break;
        }
    }
}

/// Applies the pane rules of `def` to a pane capture. The function removes
/// ANSI codes first. Each rule looks at the last N lines that are not empty,
/// and matching ignores case. The first rule that matches gives the status.
pub fn detect_pane_status(def: &AgentDef, text: &str) -> Option<AgentStatus> {
    let plain = strip_ansi(text).to_lowercase();
    let lines = filled_lines(&plain);
    def.pane_rules
        .iter()
        .find(|rule| rule_matches(rule, &lines, rule.last_lines.unwrap_or(def.pane.last_lines)))
        .map(|rule| rule.status.into())
}

/// Tells if a pane capture shows a dialog, so that `Enter` could select an
/// option of it (ARCHITECTURE 8.8). A `Waiting` rule of `def` must match. The
/// order of the rules has no effect, because the text of an answer can also
/// match a `Running` rule.
///
/// The text of an answer can match a `Waiting` rule too, for example "Would
/// you like to proceed?". For an agent with hooks, a last line that matches
/// an `Idle` rule shows the input line, so the pane has no dialog. An agent
/// without hooks gets its status from the pane, and OpenCode keeps its last
/// line below a dialog. For such an agent, each `Waiting` match is a dialog.
pub fn shows_dialog(def: &AgentDef, text: &str) -> bool {
    let plain = strip_ansi(text).to_lowercase();
    let lines = filled_lines(&plain);
    let matches = |status: PaneStatus, last_lines: Option<usize>| {
        def.pane_rules
            .iter()
            .filter(|rule| rule.status == status)
            .any(|rule| {
                let count = last_lines.or(rule.last_lines);
                rule_matches(rule, &lines, count.unwrap_or(def.pane.last_lines))
            })
    };
    let input_line = !def.hooks.is_empty() && matches(PaneStatus::Idle, Some(1));
    matches(PaneStatus::Waiting, None) && !input_line
}

/// Tells if a pane capture shows an agent without a conversation
/// ([`crate::agent::def::StartScreenDef`]). `false` for an agent without this
/// definition.
fn shows_start_screen(def: &AgentDef, text: &str) -> bool {
    let Some(screen) = &def.start_screen else {
        return false;
    };
    let plain = strip_ansi(text).to_lowercase();
    let prefix = screen.input_prefix.to_lowercase();
    let contains = |p: &String| plain.contains(&p.to_lowercase());
    screen.contains_all.iter().all(contains)
        && plain.lines().filter(|l| l.starts_with(&prefix)).count() == 1
}

/// The lines of `text` that are not empty.
fn filled_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect()
}

/// Applies one rule to the last `count` lines. The lines are in lower case.
fn rule_matches(rule: &PaneRule, lines: &[&str], count: usize) -> bool {
    let region = lines[lines.len().saturating_sub(count)..].join("\n");
    let contains = |p: &String| region.contains(&p.to_lowercase());
    let any = rule.contains_any.is_empty() || rule.contains_any.iter().any(contains);
    any && rule.contains_all.iter().all(contains)
}

/// The pane input of one [`StatusTracker::observe`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneSample {
    /// No pane capture in this tick. The tracker keeps the last result.
    NotCaptured,
    /// A pane capture, with the result of [`detect_pane_status`].
    Captured(Option<AgentStatus>),
    /// A pane capture that gives `Idle` and shows no conversation: the agent
    /// did not submit a prompt yet.
    StartScreen,
}

impl PaneSample {
    /// The sample of the pane capture `text`.
    pub fn of(def: &AgentDef, text: &str) -> Self {
        match detect_pane_status(def, text) {
            Some(AgentStatus::Idle) if shows_start_screen(def, text) => Self::StartScreen,
            status => Self::Captured(status),
        }
    }
}

/// The input of one [`StatusTracker::observe`] call.
#[derive(Debug, Clone, Copy)]
pub struct Observation<'a> {
    /// The tmux state of the session.
    pub tmux: TmuxState,
    /// The hook record of the session, if a file exists.
    pub hook: Option<&'a HookRecord>,
    /// The pane capture of this tick.
    pub pane: PaneSample,
    /// The current time.
    pub now: DateTime<Utc>,
}

/// Calculates the status of one agent session from tmux, the hook record and
/// pane captures. The rules, in order:
///
/// 1. tmux: no session or a dead pane gives `Exited`.
/// 2. A hook record of the current run gives its status, with three
///    corrections that use a pane capture made after the record:
///    a pane `Waiting` gives `Waiting`; a pane `Running` changes a hook
///    `waiting` to `Running` (the operator answered a prompt and the tool
///    runs); a hook `running` without a pane `Running` match for 10 seconds
///    gives `Idle`. A hook `exited` counts as no record, because tmux decides
///    the exit.
/// 3. Without a hook record, the last pane match gives the status. For a run
///    with a start prompt ([`StatusTracker::with_start_prompt`]), a pane
///    `Idle` before the first `Running` gives `Starting`, for at most 5
///    minutes. This needs a proof: the pane shows no conversation, or the
///    tracker follows the run from its start. Without a proof, the turn can
///    be at its end already, and the status is `Idle`.
/// 4. `Starting` during the first 30 seconds.
/// 5. `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusTracker {
    run_started_at: DateTime<Utc>,
    current: Option<AgentStatus>,
    last_pane: Option<AgentStatus>,
    last_capture_at: Option<DateTime<Utc>>,
    last_running_at: Option<DateTime<Utc>>,
    /// The run got a start prompt that its agent submits with a delay.
    start_prompt: bool,
    /// The captures follow the run from its start without a long gap.
    follows: bool,
    /// The last capture shows no conversation.
    start_screen: bool,
    /// The run start, or the last dialog. The agent can wait for the answer
    /// of a start dialog before it submits the prompt.
    submit_from: DateTime<Utc>,
}

impl StatusTracker {
    /// Makes a tracker for a run that started at `run_started_at`. A hook
    /// record older than this time belongs to an old run and is ignored.
    pub fn new(run_started_at: DateTime<Utc>) -> Self {
        Self {
            run_started_at,
            current: None,
            last_pane: None,
            last_capture_at: None,
            last_running_at: None,
            start_prompt: false,
            follows: true,
            start_screen: false,
            submit_from: run_started_at,
        }
    }

    /// Sets if the run got a start prompt and its agent can show an idle pane
    /// before it submits the prompt.
    pub fn with_start_prompt(mut self, start_prompt: bool) -> Self {
        self.start_prompt = start_prompt;
        self
    }

    /// The start time of the run.
    pub fn run_started_at(&self) -> DateTime<Utc> {
        self.run_started_at
    }

    /// The last calculated status.
    pub fn status(&self) -> Option<AgentStatus> {
        self.current
    }

    /// Returns true when the next tick must capture the pane: the pane is
    /// alive, and there is no hook record of the current run or its status is
    /// `running` or `waiting`.
    pub fn needs_pane(&self, tmux: TmuxState, hook: Option<&HookRecord>) -> bool {
        tmux == TmuxState::Alive
            && self
                .current_hook(hook)
                .is_none_or(|h| matches!(h.status, HookStatus::Running | HookStatus::Waiting))
    }

    /// Applies one observation. Returns the new status only when it changed.
    /// The first call always returns a status.
    pub fn observe(&mut self, obs: Observation<'_>) -> Option<AgentStatus> {
        let capture = match obs.pane {
            PaneSample::NotCaptured => None,
            PaneSample::Captured(status) => Some(status),
            PaneSample::StartScreen => Some(Some(AgentStatus::Idle)),
        };
        if let Some(status) = capture {
            self.follows &= match self.last_capture_at {
                Some(last) => obs.now - last <= FOLLOW_GAP,
                None => obs.now - self.run_started_at <= FOLLOW_FROM,
            };
            self.start_screen = obs.pane == PaneSample::StartScreen;
            self.last_pane = status;
            self.last_capture_at = Some(obs.now);
            match status {
                Some(AgentStatus::Running) => self.last_running_at = Some(obs.now),
                Some(AgentStatus::Waiting) => self.submit_from = obs.now,
                _ => {}
            }
        }
        let next = self.calculate(obs.tmux, obs.hook, obs.now);
        if self.current == Some(next) {
            None
        } else {
            self.current = Some(next);
            Some(next)
        }
    }

    fn current_hook<'a>(&self, hook: Option<&'a HookRecord>) -> Option<&'a HookRecord> {
        hook.filter(|h| h.at >= self.run_started_at && h.status != HookStatus::Exited)
    }

    fn calculate(
        &self,
        tmux: TmuxState,
        hook: Option<&HookRecord>,
        now: DateTime<Utc>,
    ) -> AgentStatus {
        match tmux {
            TmuxState::Missing => return AgentStatus::Exited { code: None },
            TmuxState::Dead { code } => return AgentStatus::Exited { code },
            TmuxState::Alive => {}
        }
        if let Some(hook) = self.current_hook(hook) {
            return match (hook.status, self.pane_since(hook.at)) {
                (_, Some(AgentStatus::Waiting)) => AgentStatus::Waiting,
                (HookStatus::Waiting, Some(AgentStatus::Running)) => AgentStatus::Running,
                (HookStatus::Running, _) if self.running_is_stale(hook.at, now) => {
                    AgentStatus::Idle
                }
                (status, _) => status.to_agent_status(),
            };
        }
        match self.last_pane {
            Some(AgentStatus::Idle) if self.prompt_is_pending(hook, now) => AgentStatus::Starting,
            Some(status) => status,
            None if now - self.run_started_at < STARTING_PERIOD => AgentStatus::Starting,
            None => AgentStatus::Unknown,
        }
    }

    /// True when the agent did not start the turn of its start prompt yet.
    /// A hook record of the run, also `exited`, shows that the agent worked.
    fn prompt_is_pending(&self, hook: Option<&HookRecord>, now: DateTime<Utc>) -> bool {
        self.start_prompt
            && self.last_running_at.is_none()
            && hook.is_none_or(|h| h.at < self.run_started_at)
            && now - self.submit_from < START_PROMPT_LIMIT
            && (self.start_screen || self.follows)
    }

    /// The last pane match, when the capture is not older than `at`.
    fn pane_since(&self, at: DateTime<Utc>) -> Option<AgentStatus> {
        match self.last_capture_at {
            Some(captured) if captured >= at => self.last_pane,
            _ => None,
        }
    }

    /// True when no capture matched `Running` since the hook write or the
    /// last `Running` match, a later capture exists, and 10 seconds passed.
    fn running_is_stale(&self, hook_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        let since = self.last_running_at.map_or(hook_at, |t| t.max(hook_at));
        self.last_capture_at.is_some_and(|t| t > since) && now - since >= RUNNING_STALE_AFTER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{WaitEnd, WaitState};
    use chrono::TimeZone;
    use std::path::Path;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/panes");

    fn pane(name: &str) -> String {
        std::fs::read_to_string(Path::new(FIXTURES).join(name)).unwrap()
    }

    fn claude() -> AgentDef {
        AgentDef::builtin("claude").unwrap().unwrap()
    }

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap() + TimeDelta::seconds(secs)
    }

    fn hook(status: HookStatus, at: i64) -> HookRecord {
        HookRecord {
            status,
            event: "Test".to_string(),
            at: t(at),
            agent_session_id: None,
            background: false,
        }
    }

    fn obs<'a>(
        tmux: TmuxState,
        hook: Option<&'a HookRecord>,
        pane: PaneSample,
        now: i64,
    ) -> Observation<'a> {
        Observation {
            tmux,
            hook,
            pane,
            now: t(now),
        }
    }

    use AgentStatus::{Idle, Running, Starting, Unknown, Waiting};
    use PaneSample::{Captured, NotCaptured, StartScreen};
    use TmuxState::Alive;

    #[test]
    fn strip_ansi_removes_escape_sequences() {
        assert_eq!(strip_ansi("\u{1b}[1;31mred\u{1b}[0m"), "red");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}text"), "text");
        assert_eq!(
            strip_ansi("\u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{1b}\\"),
            "link"
        );
        assert_eq!(strip_ansi("\u{1b}(Bplain\r\n\tx\u{7}"), "plain\n\tx");
        assert_eq!(strip_ansi("\u{9b}2Jgone"), "gone");
        assert_eq!(strip_ansi("● ünïcode ❯"), "● ünïcode ❯");
        let stripped = strip_ansi(&pane("idle.ans"));
        assert!(!stripped.contains('\u{1b}'));
        assert!(
            !stripped.contains("data"),
            "DCS content stays: {stripped:?}"
        );
        assert!(stripped.starts_with("● Done. The tests pass.\n"));
    }

    #[test]
    fn pane_fixtures() {
        let def = claude();
        let cases = [
            ("idle.txt", Some(Idle)),
            ("idle.ans", Some(Idle)),
            ("running.txt", Some(Running)),
            ("running.ans", Some(Running)),
            ("running_with_question_text.txt", Some(Running)),
            ("permission_prompt.txt", Some(Waiting)),
            ("ask_user_question.txt", Some(Waiting)),
            ("trust_folder.txt", Some(Waiting)),
            ("trust_folder_old.txt", Some(Waiting)),
            ("exited.txt", None),
        ];
        for (name, expected) in cases {
            assert_eq!(detect_pane_status(&def, &pane(name)), expected, "{name}");
        }
    }

    #[test]
    fn pane_fixtures_of_codex_and_opencode() {
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let cases = [
            ("codex/idle.txt", Some(Idle)),
            ("codex/idle.ans", Some(Idle)),
            ("codex/running.txt", Some(Running)),
            ("codex/approval.txt", Some(Waiting)),
            ("codex/trust_folder.txt", Some(Waiting)),
            ("codex/restricted_folder.txt", Some(Waiting)),
            ("codex/restricted_folder_narrow.txt", Some(Waiting)),
            ("codex/restricted_quoted_reply.txt", Some(Idle)),
            ("codex/hooks_review.txt", Some(Waiting)),
            ("codex/update_prompt.txt", Some(Waiting)),
            // Claude Code panes do not match the Codex rules.
            ("exited.txt", None),
            ("permission_prompt.txt", None),
        ];
        for (name, expected) in cases {
            assert_eq!(detect_pane_status(&codex, &pane(name)), expected, "{name}");
        }
        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        let cases = [
            ("opencode/start_screen.txt", Some(Idle)),
            ("opencode/idle.txt", Some(Idle)),
            ("opencode/idle.ans", Some(Idle)),
            ("opencode/idle_after_error.txt", Some(Idle)),
            ("opencode/running.txt", Some(Running)),
            ("opencode/running_tool_output.txt", Some(Running)),
            ("opencode/update_prompt_running.txt", Some(Running)),
            ("opencode/permission.txt", Some(Waiting)),
            ("opencode/update_prompt.txt", Some(Waiting)),
            ("opencode/update_prompt_idle.txt", Some(Waiting)),
            ("opencode/exited.txt", None),
        ];
        for (name, expected) in cases {
            assert_eq!(
                detect_pane_status(&opencode, &pane(name)),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn a_dialog_shows_in_a_pane_and_the_text_of_an_answer_is_no_dialog() {
        let claude = claude();
        for name in [
            "permission_prompt.txt",
            "ask_user_question.txt",
            "trust_folder.txt",
            "trust_folder_old.txt",
        ] {
            assert!(shows_dialog(&claude, &pane(name)), "{name}");
        }
        for name in ["idle.txt", "idle.ans", "exited.txt"] {
            assert!(!shows_dialog(&claude, &pane(name)), "{name}");
        }

        // The question is the text of an answer: the input line is below it.
        let idle = pane("idle.txt");
        let question = idle.replace("⏺ Red.", "⏺ Would you like to proceed?");
        assert_ne!(question, idle);
        assert_eq!(detect_pane_status(&claude, &question), Some(Waiting));
        assert!(!shows_dialog(&claude, &question));
        // A suggestion of the agent in the input line changes nothing.
        let suggestion = question.replace("❯\u{a0}\n", "❯\u{a0}yes, continue with the tests\n");
        assert_ne!(suggestion, question);
        assert!(!shows_dialog(&claude, &suggestion));
        // Without the mode line, the pane is not clear.
        let unclear = question.replace("⏸ manual mode on · ? for shortcuts", "my status line");
        assert_ne!(unclear, question);
        assert!(shows_dialog(&claude, &unclear));
        let no_question = unclear.replace("Would you like to proceed?", "Red.");
        assert!(!shows_dialog(&claude, &no_question));

        // An answer with the text of a Running rule does not hide a dialog.
        let dialog = pane("permission_prompt.txt");
        let quoted = dialog.replace("touch proof.txt\n╌", "echo esc to interrupt\n╌");
        assert_ne!(quoted, dialog);
        assert_eq!(detect_pane_status(&claude, &quoted), Some(Running));
        assert!(shows_dialog(&claude, &quoted));
    }

    #[test]
    fn the_key_line_of_a_claude_menu_shows_a_dialog() {
        let claude = claude();
        let menu = "⏺ Red.\n\n Select model\n\n ❯ 1. Default\n   2. Other\n\n \
                    Enter to confirm · Esc to exit\n\n";
        assert_eq!(detect_pane_status(&claude, menu), Some(Waiting));
        assert!(shows_dialog(&claude, menu));
        // Only the last line counts.
        let idle = pane("idle.txt").replace("⏺ Red.", "⏺ Press Esc to cancel.");
        assert_eq!(detect_pane_status(&claude, &idle), Some(Idle));
        assert!(!shows_dialog(&claude, &idle));
    }

    #[test]
    fn a_dialog_shows_in_the_panes_of_codex_and_opencode() {
        let cases = [
            ("codex", "idle.txt", false),
            ("codex", "idle.ans", false),
            ("codex", "restricted_quoted_reply.txt", false),
            ("codex", "approval.txt", true),
            ("codex", "trust_folder.txt", true),
            ("codex", "restricted_folder.txt", true),
            ("codex", "hooks_review.txt", true),
            ("codex", "update_prompt.txt", true),
            ("opencode", "start_screen.txt", false),
            ("opencode", "idle.txt", false),
            ("opencode", "idle_after_error.txt", false),
            ("opencode", "permission.txt", true),
            ("opencode", "update_prompt.txt", true),
            // The last line of an idle pane stays below this dialog.
            ("opencode", "update_prompt_idle.txt", true),
        ];
        for (id, name, expected) in cases {
            let def = AgentDef::builtin(id).unwrap().unwrap();
            let text = pane(&format!("{id}/{name}"));
            assert_eq!(shows_dialog(&def, &text), expected, "{id}/{name}");
        }
    }

    #[test]
    fn restricted_folder_dialog_of_codex_ends_a_wait_with_waiting() {
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let dialog = pane("codex/restricted_folder.txt");
        // The operator moved the selection to choice 2.
        let moved = dialog
            .replace("› 1. Open", "  1. Open")
            .replace("  2. Back", "› 2. Back");
        assert_ne!(moved, dialog);
        for text in [&dialog, &moved] {
            // Codex shows its idle screen before the dialog.
            let mut tracker = StatusTracker::new(t(0));
            let idle = detect_pane_status(&codex, &pane("codex/idle.txt"));
            tracker.observe(obs(Alive, None, Captured(idle), 1));
            assert_eq!(tracker.status(), Some(Idle));
            let status = tracker.observe(obs(
                Alive,
                None,
                Captured(detect_pane_status(&codex, text)),
                2,
            ));
            assert_eq!(status, Some(Waiting));
            let end = WaitState::default().observe(Waiting, std::time::Instant::now());
            assert_eq!(end, Some(WaitEnd::Waiting));
        }

        // A turn that quotes the dialog keeps Running.
        let running = pane("codex/restricted_quoted_reply.txt").replace(
            "  Worked for 8s • 23:23",
            "• Working (7s • esc to interrupt)",
        );
        assert_eq!(detect_pane_status(&codex, &running), Some(Running));
    }

    #[test]
    fn rules_look_only_at_the_last_lines() {
        let def = claude();
        let mut text = String::from("Do you want to proceed?\n");
        for i in 0..20 {
            text.push_str(&format!("line {i}\n\n"));
        }
        assert_eq!(detect_pane_status(&def, &text), None);
        text.push_str("ENTER TO SELECT · ↑/↓ to navigate\n");
        assert_eq!(detect_pane_status(&def, &text), Some(Waiting));
    }

    #[test]
    fn contains_all_and_rule_region() {
        let def = AgentDef::from_toml(
            r#"
            id = "t"
            name = "T"
            command = "t"
            [launch]
            session_id_args = ["{uuid}"]
            resume_args = ["{uuid}"]
            [[pane_rules]]
            status = "waiting"
            contains_all = ["question", "select"]
            last_lines = 2
            "#,
        )
        .unwrap();
        assert_eq!(
            detect_pane_status(&def, "question\nselect\n"),
            Some(Waiting)
        );
        assert_eq!(detect_pane_status(&def, "question\nnothing\n"), None);
        assert_eq!(detect_pane_status(&def, "question\nx\nselect\n"), None);
    }

    #[test]
    fn tmux_exit_comes_first() {
        let mut tracker = StatusTracker::new(t(0));
        let running = hook(HookStatus::Running, 1);
        let dead = TmuxState::Dead { code: Some(1) };
        assert_eq!(
            tracker.observe(obs(dead, Some(&running), Captured(Some(Running)), 2)),
            Some(AgentStatus::Exited { code: Some(1) })
        );
        assert_eq!(
            tracker.observe(obs(TmuxState::Missing, Some(&running), NotCaptured, 3)),
            Some(AgentStatus::Exited { code: None })
        );
        assert!(!tracker.needs_pane(TmuxState::Missing, None));
    }

    #[test]
    fn starting_then_unknown_without_signals() {
        let mut tracker = StatusTracker::new(t(0));
        assert_eq!(
            tracker.observe(obs(Alive, None, NotCaptured, 0)),
            Some(Starting)
        );
        assert_eq!(tracker.observe(obs(Alive, None, Captured(None), 10)), None);
        assert_eq!(tracker.observe(obs(Alive, None, NotCaptured, 29)), None);
        assert_eq!(
            tracker.observe(obs(Alive, None, NotCaptured, 30)),
            Some(Unknown)
        );
        assert_eq!(tracker.status(), Some(Unknown));
    }

    #[test]
    fn pane_status_without_hook_record() {
        let mut tracker = StatusTracker::new(t(0));
        assert!(tracker.needs_pane(Alive, None));
        assert_eq!(
            tracker.observe(obs(Alive, None, Captured(Some(Running)), 2)),
            Some(Running)
        );
        // The last capture stays valid between captures.
        assert_eq!(tracker.observe(obs(Alive, None, NotCaptured, 3)), None);
        assert_eq!(
            tracker.observe(obs(Alive, None, Captured(Some(Idle)), 4)),
            Some(Idle)
        );
    }

    #[test]
    fn old_hook_record_is_ignored() {
        let mut tracker = StatusTracker::new(t(100));
        let old = hook(HookStatus::Waiting, 50);
        assert_eq!(
            tracker.observe(obs(Alive, Some(&old), NotCaptured, 101)),
            Some(Starting)
        );
        assert!(tracker.needs_pane(Alive, Some(&old)));
    }

    #[test]
    fn exited_hook_counts_as_no_record() {
        let mut tracker = StatusTracker::new(t(0));
        let ended = hook(HookStatus::Exited, 5);
        assert_eq!(
            tracker.observe(obs(Alive, Some(&ended), Captured(Some(Idle)), 6)),
            Some(Idle)
        );
    }

    #[test]
    fn hook_status_wins_over_pane() {
        let mut tracker = StatusTracker::new(t(0));
        let idle = hook(HookStatus::Idle, 5);
        assert!(!tracker.needs_pane(Alive, Some(&idle)));
        assert_eq!(
            tracker.observe(obs(Alive, Some(&idle), Captured(Some(Running)), 6)),
            Some(Idle)
        );
    }

    #[test]
    fn pane_waiting_wins_over_hook() {
        let mut tracker = StatusTracker::new(t(0));
        let running = hook(HookStatus::Running, 5);
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), NotCaptured, 5)),
            Some(Running)
        );
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), Captured(Some(Waiting)), 6)),
            Some(Waiting)
        );
        // A newer hook record makes the old capture invalid.
        let idle = hook(HookStatus::Idle, 8);
        assert_eq!(
            tracker.observe(obs(Alive, Some(&idle), NotCaptured, 8)),
            Some(Idle)
        );
    }

    #[test]
    fn pane_running_ends_a_hook_waiting() {
        let mut tracker = StatusTracker::new(t(0));
        let waiting = hook(HookStatus::Waiting, 5);
        assert!(tracker.needs_pane(Alive, Some(&waiting)));
        assert_eq!(
            tracker.observe(obs(Alive, Some(&waiting), Captured(Some(Waiting)), 6)),
            Some(Waiting)
        );
        assert_eq!(
            tracker.observe(obs(Alive, Some(&waiting), Captured(Some(Running)), 8)),
            Some(Running)
        );
    }

    #[test]
    fn hook_running_without_pane_running_becomes_idle() {
        let mut tracker = StatusTracker::new(t(0));
        let running = hook(HookStatus::Running, 10);
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), Captured(Some(Running)), 11)),
            Some(Running)
        );
        // The operator pressed Esc: no hook fires, the pane shows no hint.
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), Captured(None), 13)),
            None
        );
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), Captured(None), 20)),
            None
        );
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), Captured(None), 21)),
            Some(Idle)
        );
        // A new running hook resets the period.
        let again = hook(HookStatus::Running, 30);
        assert_eq!(
            tracker.observe(obs(Alive, Some(&again), NotCaptured, 30)),
            Some(Running)
        );
        assert_eq!(
            tracker.observe(obs(Alive, Some(&again), Captured(None), 39)),
            None
        );
        assert_eq!(
            tracker.observe(obs(Alive, Some(&again), Captured(None), 40)),
            Some(Idle)
        );
    }

    #[test]
    fn hook_running_stays_running_without_captures() {
        let mut tracker = StatusTracker::new(t(0));
        let running = hook(HookStatus::Running, 10);
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), NotCaptured, 10)),
            Some(Running)
        );
        assert_eq!(
            tracker.observe(obs(Alive, Some(&running), NotCaptured, 60)),
            None
        );
    }

    /// The Codex screen before the submission of the start prompt: the
    /// capture of an idle pane without its conversation. It is not a capture.
    fn codex_start_screen() -> String {
        let idle = pane("codex/idle.txt");
        let (header, rest) = idle.split_once("› List the files").unwrap();
        let (_, input) = rest.split_once("› Ask Codex").unwrap();
        format!("{header}› Ask Codex{input}")
    }

    /// The Codex screen between the submission and the turn.
    fn codex_submitted() -> String {
        codex_start_screen().replace("› Ask Codex", "› Work on t.1.\n\n\n› Ask Codex")
    }

    fn prompted() -> StatusTracker {
        StatusTracker::new(t(0)).with_start_prompt(true)
    }

    fn sample(text: &str) -> PaneSample {
        PaneSample::of(&AgentDef::builtin("codex").unwrap().unwrap(), text)
    }

    /// Gives captures to `tracker` and returns the status after each one.
    fn statuses(tracker: &mut StatusTracker, captures: &[(i64, PaneSample)]) -> Vec<AgentStatus> {
        captures
            .iter()
            .map(|(at, pane)| {
                tracker.observe(obs(Alive, None, *pane, *at));
                tracker.status().unwrap()
            })
            .collect()
    }

    #[test]
    fn only_a_codex_pane_without_a_conversation_is_a_start_screen() {
        assert_eq!(sample(&codex_start_screen()), StartScreen);
        for text in [
            codex_submitted(),
            pane("codex/idle.txt"),
            pane("codex/idle.ans"),
            pane("codex/restricted_quoted_reply.txt"),
            // The header is not visible: the conversation is long.
            codex_start_screen().replace(">_ OpenAI Codex", ""),
        ] {
            assert_eq!(sample(&text), Captured(Some(Idle)), "{text}");
        }
        let running = sample(&pane("codex/running.txt"));
        assert_eq!(running, Captured(Some(Running)));
        let dialog = sample(&pane("codex/restricted_folder.txt"));
        assert_eq!(dialog, Captured(Some(Waiting)));
        // Another agent has no start screen.
        let text = pane("opencode/start_screen.txt");
        let opencode = AgentDef::builtin("opencode").unwrap().unwrap();
        assert_eq!(PaneSample::of(&opencode, &text), Captured(Some(Idle)));
    }

    #[test]
    fn a_start_prompt_gives_starting_until_the_first_turn() {
        let (start, submitted) = (sample(&codex_start_screen()), sample(&codex_submitted()));
        let mut captures: Vec<_> = (1..77).map(|at| (at, start)).collect();
        captures.extend((77..137).map(|at| (at, submitted)));
        let got = statuses(&mut prompted(), &captures);
        assert!(got.iter().all(|status| *status == Starting), "{got:?}");

        let mut tracker = prompted();
        statuses(&mut tracker, &captures);
        let turn = [(137, Captured(Some(Running))), (138, submitted)];
        assert_eq!(statuses(&mut tracker, &turn), [Running, Idle]);
        // `/clear` shows the start screen again.
        assert_eq!(statuses(&mut tracker, &[(139, start)]), [Idle]);
    }

    #[test]
    fn a_run_without_a_start_prompt_is_idle_on_the_start_screen() {
        let mut tracker = StatusTracker::new(t(0));
        assert_eq!(statuses(&mut tracker, &[(1, StartScreen)]), [Idle]);
    }

    #[test]
    fn a_new_tracker_gives_starting_only_without_a_conversation() {
        let idle = Captured(Some(Idle));
        assert_eq!(
            statuses(&mut prompted(), &[(60, StartScreen), (61, idle)]),
            [Starting, Idle]
        );
        // The turn can be at its end already.
        assert_eq!(statuses(&mut prompted(), &[(4, idle)]), [Idle]);
        assert_eq!(statuses(&mut prompted(), &[(3, idle)]), [Starting]);
        // A long gap can hide a turn.
        let gap = [(1, idle), (11, idle), (22, idle), (23, idle)];
        assert_eq!(
            statuses(&mut prompted(), &gap),
            [Starting, Starting, Idle, Idle]
        );
    }

    #[test]
    fn starting_before_the_first_turn_has_a_time_limit() {
        for pane in [StartScreen, Captured(Some(Idle))] {
            let captures: Vec<_> = (1..=300).map(|at| (at, pane)).collect();
            let got = statuses(&mut prompted(), &captures);
            assert_eq!(got[298], Starting, "{pane:?}");
            assert_eq!(got[299], Idle, "{pane:?}");
        }
    }

    #[test]
    fn a_start_dialog_starts_the_time_limit_again() {
        let mut captures = vec![(1, StartScreen)];
        captures.extend((2..=600).map(|at| (at, Captured(Some(Waiting)))));
        captures.extend((601..=900).map(|at| (at, StartScreen)));
        let got = statuses(&mut prompted(), &captures);
        assert_eq!((got[0], got[1], got[599]), (Starting, Waiting, Waiting));
        assert_eq!((got[600], got[898], got[899]), (Starting, Starting, Idle));
    }

    #[test]
    fn a_hook_record_of_the_run_ends_the_wait_for_the_start_prompt() {
        let ended = hook(HookStatus::Exited, 2);
        let mut tracker = prompted();
        tracker.observe(obs(Alive, Some(&ended), StartScreen, 3));
        assert_eq!(tracker.status(), Some(Idle));
        let old = hook(HookStatus::Exited, -5);
        let mut tracker = prompted();
        tracker.observe(obs(Alive, Some(&old), StartScreen, 3));
        assert_eq!(tracker.status(), Some(Starting));
    }

    #[test]
    fn a_wait_does_not_end_before_the_start_prompt() {
        let start = std::time::Instant::now();
        let mut tracker = prompted();
        let mut wait = WaitState::default();
        let mut tick = |at: i64, pane| {
            tracker.observe(obs(Alive, None, pane, at));
            let now = start + std::time::Duration::from_secs(at.unsigned_abs());
            wait.observe(tracker.status().unwrap(), now)
        };
        for at in 20..90 {
            assert_eq!(tick(at, StartScreen), None, "{at}");
        }
        assert_eq!(tick(90, Captured(Some(Running))), None);
        assert_eq!(tick(91, Captured(Some(Idle))), Some(WaitEnd::Idle));
    }
}
