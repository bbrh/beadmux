//! The voyages (`W`, ARCHITECTURE 9.18): the list, the steps and the history
//! of one voyage, and its controls.
//!
//! This module holds the state, the keys and the text. The text comes from
//! [`Voyage::status`], as that of `bdm course status`. To open the window or
//! to read it sends no command: only the keys of the controls do.

use beadmux_beads::BeadId;
use beadmux_core::course::control::Decided;
use beadmux_core::course::question::{Choice, Place, Question};
use beadmux_core::course::runner::{Outcome as Ended, State, Voyage};
use beadmux_core::course::status::{Fleet, Need, Phase, Status, StepState, Verdict};
use beadmux_core::decisions::clean_line;
use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use tui_input::Input;
use uuid::Uuid;

use super::app::{App, Level};
use super::text::DocLine;
use super::{keymap, textarea, theme};
use crate::cli::course::Control;

/// The columns of a label.
const LABEL: usize = 10;

/// A command of the operator on the voyage `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub id: String,
    pub control: Control,
}

/// A message from the executor.
#[derive(Debug, Clone)]
pub enum Event {
    Fleet(Result<Fleet, String>),
    /// The end of a command: the message for the operator.
    Done {
        id: String,
        result: Result<String, String>,
    },
}

/// Something that the operator types.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    PauseReason,
    TakeOverReason,
    /// The note of an answer.
    Note(Uuid, Choice),
}

/// A question over the window. It is for one voyage.
#[derive(Debug, Clone)]
pub enum Dialog {
    Input(Ask, Input),
    /// Resume at the navpoint with this id.
    Resume(String),
    /// Run this navpoint one more time.
    Retry(String),
    /// The options of a question, and the selected one.
    Choose(Uuid, usize),
}

/// The window.
#[derive(Debug, Clone, Default)]
pub struct Window {
    /// The id of the selected voyage. `None`: the first one.
    pub selected: Option<String>,
    /// True: the steps and the history of the selected voyage.
    pub detail: bool,
    pub scroll: usize,
    pub dialog: Option<Dialog>,
    /// A command on this voyage runs.
    pub busy: Option<String>,
}

/// What a key asks from the application.
#[derive(Debug)]
pub enum Effect {
    Close,
    Send(Control),
    Say(Level, String),
    Session(String),
    Inbox(BeadId),
    Edit,
    Copy { text: String, label: &'static str },
}

/// The voyages in the order of the list: those that need the operator, those
/// that are open, then the others. Each group has the newest first.
pub fn ordered(fleet: &Fleet) -> Vec<(&Voyage, Status)> {
    let mut rows: Vec<_> = fleet.voyages.iter().map(|v| (v, v.status())).collect();
    rows.sort_by_key(|(_, status)| match (status.need, status.phase) {
        (Some(need), _) if need.is_attention() => 0,
        (Some(_), _) => 1,
        (None, Phase::Running | Phase::Waiting) => 2,
        (None, _) => 3,
    });
    rows
}

impl Window {
    /// The place of the selected voyage in the list.
    pub fn index(&self, rows: &[(&Voyage, Status)]) -> usize {
        let selected = self.selected.as_deref();
        let at = rows
            .iter()
            .position(|(v, _)| Some(v.start.id.as_str()) == selected);
        at.unwrap_or_default()
    }

    /// The active input, for a paste.
    pub fn input(&mut self) -> Option<&mut Input> {
        match &mut self.dialog {
            Some(Dialog::Input(_, input)) => Some(input),
            _ => None,
        }
    }

    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        match &self.dialog {
            Some(Dialog::Input(..)) => keymap::VOYAGE_INPUT_HINTS,
            Some(Dialog::Resume(_) | Dialog::Retry(_)) => keymap::VOYAGE_CONFIRM_HINTS,
            Some(Dialog::Choose(..)) => keymap::VOYAGE_CHOICE_HINTS,
            None if self.detail => keymap::VOYAGE_HINTS,
            None => keymap::VOYAGE_LIST_HINTS,
        }
    }

    /// The voyages changed. A question about an old state closes. Returns the
    /// message for the operator.
    pub fn sync(&mut self, fleet: &Fleet) -> Option<String> {
        let rows = ordered(fleet);
        // The selection stays on its voyage when the order changes.
        if self.selected.is_none() {
            self.selected = rows.first().map(|(v, _)| v.start.id.clone());
        }
        let voyage = rows.get(self.index(&rows)).map(|(voyage, _)| *voyage);
        let is_present = match (&self.dialog, voyage) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(Dialog::Resume(step)), Some(v)) => v.progress.current == *step,
            (Some(Dialog::Retry(step)), Some(v)) => failed_step(v) == Some(step.as_str()),
            (Some(Dialog::Choose(id, _) | Dialog::Input(Ask::Note(id, _), _)), Some(v)) => {
                open_question(v).is_some_and(|question| question.id == *id)
            }
            (Some(Dialog::Input(..)), Some(v)) => v.progress.is_active() || is_held(v),
        };
        (!is_present).then(|| {
            self.dialog = None;
            "The voyage changed, so bdm sent nothing.".to_owned()
        })
    }

    /// A key of the window. `max` is the largest first line and `page` the
    /// height of a page.
    pub fn on_key(
        &mut self,
        key: KeyEvent,
        fleet: Option<&Fleet>,
        max: usize,
        page: usize,
    ) -> Option<Effect> {
        let rows = fleet.map(ordered).unwrap_or_default();
        let at = self.index(&rows);
        let voyage = rows.get(at).map(|(voyage, _)| *voyage);
        if let Some(dialog) = self.dialog.take() {
            return self.on_dialog_key(dialog, key, voyage);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let scroll = self.scroll;
        let scrolled = match key.code {
            KeyCode::PageDown => Some(scroll + page),
            KeyCode::PageUp => Some(scroll.saturating_sub(page)),
            KeyCode::Char('d') if ctrl => Some(scroll + page),
            KeyCode::Char('u') if ctrl => Some(scroll.saturating_sub(page)),
            KeyCode::Down | KeyCode::Char('j') if self.detail => Some(scroll + 1),
            KeyCode::Up | KeyCode::Char('k') if self.detail => Some(scroll.saturating_sub(1)),
            KeyCode::Home | KeyCode::Char('g') if self.detail => Some(0),
            KeyCode::End | KeyCode::Char('G') if self.detail => Some(max),
            _ => None,
        };
        if let Some(scroll) = scrolled {
            self.scroll = scroll.min(max);
            return None;
        }
        if ctrl {
            return None;
        }
        let last = rows.len().saturating_sub(1);
        let to = match key.code {
            KeyCode::Down | KeyCode::Char('j') => Some((at + 1).min(last)),
            KeyCode::Up | KeyCode::Char('k') => Some(at.saturating_sub(1)),
            KeyCode::Home | KeyCode::Char('g') => Some(0),
            KeyCode::End | KeyCode::Char('G') => Some(last),
            _ => None,
        };
        if let Some(to) = to {
            self.selected = rows.get(to).map(|(voyage, _)| voyage.start.id.clone());
            return None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') if self.detail => {
                (self.detail, self.scroll) = (false, 0);
                None
            }
            KeyCode::Esc | KeyCode::Char('q' | 'W') => Some(Effect::Close),
            code => self.on_voyage_key(code, voyage?),
        }
    }

    fn on_voyage_key(&mut self, code: KeyCode, voyage: &Voyage) -> Option<Effect> {
        let say = |text: String| Some(Effect::Say(Level::Info, text));
        let status = voyage.status();
        let is_control = matches!(code, KeyCode::Char('p' | 'r' | 'R' | 'a' | 'T' | 'e'));
        if self.busy.is_some() && is_control {
            return say("The last command still runs. Press the key again.".into());
        }
        // The question is for this voyage, also when the order changes.
        self.selected = Some(status.id.clone());
        match code {
            KeyCode::Enter if !self.detail => (self.detail, self.scroll) = (true, 0),
            KeyCode::Char('p' | 'T') if !voyage.progress.is_active() && !is_held(voyage) => {
                return say(format!("{} is {}.", status.id, status.label()));
            }
            KeyCode::Char('p') if voyage.hold.is_some() => {
                return say(format!("{} has a pause already.", status.id));
            }
            KeyCode::Char('p') => {
                self.dialog = Some(Dialog::Input(Ask::PauseReason, Input::default()));
            }
            KeyCode::Char('T') => {
                self.dialog = Some(Dialog::Input(Ask::TakeOverReason, Input::default()));
            }
            KeyCode::Char('r') if open_question(voyage).is_some() => {
                return say("It has an open question. Press a to answer it.".into());
            }
            KeyCode::Char('r') if voyage.hold.is_some() || status.need.is_some() => {
                if status.need == Some(Need::Dialog) && voyage.hold.is_none() {
                    return say(format!("Resume cannot help: {}.", status.next));
                }
                self.dialog = Some(Dialog::Resume(voyage.progress.current.clone()));
            }
            KeyCode::Char('r') => {
                return say(format!("{} is {}.", status.id, status.label()));
            }
            KeyCode::Char('R') => match failed_step(voyage) {
                Some(step) => self.dialog = Some(Dialog::Retry(step.to_owned())),
                None => return say("Only the action that failed last can run again.".into()),
            },
            KeyCode::Char('a') => {
                if let Some(question) = open_question(voyage) {
                    self.dialog = Some(Dialog::Choose(question.id, 0));
                } else {
                    return match (status.need, status.decision) {
                        // The answer of a dialog is a key in its session.
                        (Some(Need::Dialog), _) => status.session.map(Effect::Session),
                        (Some(Need::Decision), Some(record)) => {
                            Some(Effect::Inbox(BeadId::new(record)))
                        }
                        _ => say("The voyage has no open question.".into()),
                    };
                }
            }
            KeyCode::Char('e') => match voyage.plan_problem() {
                None => return Some(Effect::Edit),
                Some(problem) => return say(format!("The steps cannot change: {problem}.")),
            },
            KeyCode::Char('s') => {
                return match status.session {
                    Some(session) => Some(Effect::Session(session)),
                    None => say("No attempt of this voyage has a session.".into()),
                };
            }
            KeyCode::Char('i') => {
                return match status.decision {
                    Some(record) => Some(Effect::Inbox(BeadId::new(record))),
                    None => say("The voyage has no decision in the inbox.".into()),
                };
            }
            KeyCode::Char('y') => {
                let last = voyage.progress.attempts.last();
                let evidence = last.and_then(|attempt| attempt.evidence.first().cloned());
                let found = [
                    (status.pull_request, "the pull request"),
                    (evidence, "the evidence of the last attempt"),
                    (status.tests, "the test result"),
                ];
                let mut found = found.into_iter();
                return match found.find_map(|(text, label)| Some((text?, label))) {
                    Some((text, label)) => Some(Effect::Copy { text, label }),
                    None => say("The voyage has no pull request and no evidence.".into()),
                };
            }
            _ => {}
        }
        None
    }

    fn on_dialog_key(
        &mut self,
        dialog: Dialog,
        key: KeyEvent,
        voyage: Option<&Voyage>,
    ) -> Option<Effect> {
        let voyage = voyage?;
        let yes = matches!(key.code, KeyCode::Char('y' | 'Y'));
        let no = matches!(key.code, KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc);
        match dialog {
            Dialog::Input(ask, input) => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => {
                    let text = input.value().trim();
                    let text = (!text.is_empty()).then(|| text.to_owned());
                    Some(Effect::Send(match ask {
                        Ask::PauseReason => Control::Pause { reason: text },
                        Ask::TakeOverReason => Control::TakeOver { reason: text },
                        Ask::Note(question, choice) => Control::Answer(Decided {
                            question,
                            choice,
                            text,
                        }),
                    }))
                }
                _ => {
                    let mut input = input;
                    textarea::edit(&mut input, key);
                    self.dialog = Some(Dialog::Input(ask, input));
                    None
                }
            },
            Dialog::Resume(_) if yes => Some(Effect::Send(Control::Resume)),
            Dialog::Retry(navpoint) if yes => Some(Effect::Send(Control::Retry { navpoint })),
            Dialog::Choose(id, at) => {
                let last = Choice::ALL.len() - 1;
                self.dialog = match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => None,
                    KeyCode::Enter => open_question(voyage)
                        .map(|_| Dialog::Input(Ask::Note(id, Choice::ALL[at]), Input::default())),
                    KeyCode::Down | KeyCode::Char('j') => {
                        Some(Dialog::Choose(id, (at + 1).min(last)))
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        Some(Dialog::Choose(id, at.saturating_sub(1)))
                    }
                    _ => Some(Dialog::Choose(id, at)),
                };
                None
            }
            _ if no => None,
            dialog => {
                self.dialog = Some(dialog);
                None
            }
        }
    }
}

/// The operator can still command a voyage in these states.
fn is_held(voyage: &Voyage) -> bool {
    matches!(
        voyage.progress.state,
        State::Paused | State::Decision | State::Interrupted
    )
}

/// The question that has its answer here and not in the inbox.
fn open_question(voyage: &Voyage) -> Option<&Question> {
    let question = voyage.progress.question.as_ref()?;
    let is_here = matches!(question.place, Place::Voyage | Place::Pending);
    (voyage.progress.state == State::Decision && is_here && question.answer.is_none())
        .then_some(question)
}

/// The navpoint that a retry can run again.
fn failed_step(voyage: &Voyage) -> Option<&str> {
    let p = &voyage.progress;
    let last = p.attempts.last()?;
    let is_failure = matches!(
        last.outcome,
        Some(Ended::Failed(..) | Ended::Rejected(_) | Ended::Held(_))
    );
    let is_stopped = matches!(
        p.state,
        State::Failed | State::Decision | State::Interrupted
    );
    (is_failure && is_stopped && p.outstanding.is_none()).then_some(last.navpoint.as_str())
}

fn style_of(status: &Status) -> Style {
    match (status.need, status.phase) {
        (Some(_), _) => theme::work(),
        (None, Phase::Failed) => theme::error(),
        (None, Phase::Completed | Phase::HandedOff) => theme::dim(),
        (None, Phase::Running | Phase::Waiting) => theme::accent(),
    }
}

fn plain(text: impl Into<String>, style: Style, indent: usize) -> DocLine {
    let text = format!("{}{}", " ".repeat(indent), text.into());
    DocLine::new(vec![Span::styled(text, style)]).indented(indent)
}

fn heading(text: &str) -> [DocLine; 2] {
    [DocLine::blank(), plain(text, theme::heading(), 0)]
}

/// A value with its label and the key that opens it.
fn field(label: &str, value: &str, style: Style, key: Option<&str>) -> DocLine {
    let mut spans = vec![
        Span::styled(super::text::pad(label, LABEL), theme::dim()),
        Span::styled(clean_line(value), style),
    ];
    if let Some(key) = key {
        spans.push(Span::styled(format!("  {key}"), theme::accent()));
    }
    DocLine::new(spans).indented(LABEL)
}

fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// `Step 2 of 4 · Implement · attempt 2`.
fn place(status: &Status) -> String {
    let name = clean_line(&status.navpoint);
    let (step, steps) = (status.step, status.steps);
    format!(
        "step {step} of {steps} · {name} · attempt {}",
        status.attempt
    )
}

/// The rows of the list, each with its lines.
pub fn list(rows: &[(&Voyage, Status)], selected: usize) -> Vec<Vec<DocLine>> {
    let rows = rows.iter().enumerate();
    rows.map(|(at, (_, status))| {
        let active = at == selected;
        let name = if active {
            theme::accent_bold()
        } else {
            Style::new()
        };
        let mut head = vec![
            Span::styled(if active { "› " } else { "  " }, theme::accent_bold()),
            Span::styled(clean_line(status.issue.as_deref().unwrap_or("?")), name),
            Span::raw(format!("  {}  ", clean_line(&status.course))),
            Span::styled(status.label(), style_of(status)),
        ];
        if status.simulation {
            head.push(Span::styled("  simulation", theme::faint()));
        }
        let mut lines = vec![DocLine::new(head).indented(4)];
        lines.push(plain(place(status), theme::dim(), 4));
        if let Some(reason) = &status.reason {
            lines.push(plain(clean_line(reason), theme::dim(), 4));
        }
        let is_open = matches!(status.phase, Phase::Running | Phase::Waiting);
        if let Some(text) = status.milestone().filter(|_| is_open) {
            lines.push(plain(clean_line(&text), theme::dim(), 4));
        }
        lines
    })
    .collect()
}

/// The status, the steps and the history of one voyage.
pub fn detail(voyage: &Voyage) -> Vec<DocLine> {
    let status = voyage.status();
    let p = &voyage.progress;
    let mut out = Vec::new();
    let issue = status.issue.as_deref().unwrap_or("?");
    out.push(field("Issue", issue, theme::accent(), None));
    out.push(field("Course", &status.course, Style::new(), None));
    let kind = if status.simulation {
        ", a simulation"
    } else {
        ""
    };
    let voyage_text = format!("{}{kind}", status.id);
    out.push(field("Voyage", &voyage_text, theme::dim(), None));
    out.push(field("State", status.label(), style_of(&status), None));
    out.push(field("Now", &place(&status), Style::new(), None));
    if let Some(reason) = &status.reason {
        out.push(field("Reason", reason, Style::new(), None));
    }
    out.push(field("Next", &status.next, Style::new(), None));
    if let Some(text) = status.milestone() {
        out.push(field("Result", &text, Style::new(), None));
    }
    let links = [
        ("Branch", &p.branch, None),
        ("Session", &status.session, Some("s")),
        ("Decision", &status.decision, Some("i")),
        ("Tests", &status.tests, None),
        ("CI", &status.ci, None),
        ("PR", &status.pull_request, Some("y copies it")),
    ];
    for (label, value, key) in links {
        if let Some(value) = value {
            out.push(field(label, value, Style::new(), key));
        }
    }
    let question = p.question.as_ref();
    if let Some(question) = question.filter(|_| status.need == Some(Need::Decision)) {
        out.extend(heading("Question"));
        out.push(plain(clean_line(&question.text), Style::new(), 2));
        for item in &question.evidence {
            out.push(plain(
                format!("evidence: {}", clean_line(item)),
                theme::dim(),
                2,
            ));
        }
    }

    out.extend(heading("Steps"));
    for (at, step) in voyage.steps().iter().enumerate() {
        let (glyph, style, note) = match step.state {
            StepState::Done => ("✓", theme::dim(), ""),
            StepState::Current => ("›", theme::accent_bold(), " · now"),
            StepState::Again => ("↻", Style::new(), " · runs again"),
            StepState::Ahead => ("○", Style::new(), ""),
        };
        let attempts = match step.attempts {
            0 => String::new(),
            1 => " · 1 attempt".to_owned(),
            n => format!(" · {n} attempts"),
        };
        let name = clean_line(&step.name);
        out.push(DocLine::new(vec![
            Span::styled(format!("  {glyph} "), style),
            Span::styled(format!("{}. {name}", at + 1), style),
            Span::styled(format!("{attempts}{note}"), theme::dim()),
        ]));
    }

    out.extend(heading("Attempts, the newest first"));
    let past = voyage.past();
    if past.is_empty() {
        out.push(plain("No attempt yet.", theme::dim(), 2));
    }
    for attempt in past.iter().rev() {
        let style = match attempt.verdict {
            Verdict::Passed => theme::dim(),
            Verdict::Open | Verdict::Waiting => theme::accent(),
            Verdict::Dialog => theme::work(),
            Verdict::Defect | Verdict::Trouble | Verdict::Held | Verdict::Rejected => {
                theme::error()
            }
        };
        let mut head = vec![
            Span::raw(format!(
                "  {} #{} ",
                clean_line(&attempt.name),
                attempt.number
            )),
            Span::styled(attempt.verdict.label(), style),
        ];
        if let Some(then) = &attempt.then {
            head.push(Span::raw(format!(" → {}", clean_line(then))));
        }
        let at = time(attempt.finished_at.unwrap_or(attempt.started_at));
        head.push(Span::styled(format!("  {at}"), theme::faint()));
        out.push(DocLine::new(head).indented(4));
        if let Some(text) = &attempt.text {
            out.push(plain(clean_line(text), Style::new(), 4));
        }
        for item in &attempt.evidence {
            out.push(plain(
                format!("evidence: {}", clean_line(item)),
                theme::dim(),
                4,
            ));
        }
    }

    if !p.plans.is_empty() {
        out.extend(heading("Changes of the steps"));
    }
    for change in &p.plans {
        let mut text = format!("{} by {}", time(change.at), clean_line(&change.by));
        for scope in &change.authorized {
            text.push_str(&format!("; permitted: {}", clean_line(&scope.to_string())));
        }
        out.push(plain(text, theme::dim(), 2));
    }
    out
}

/// The voyage of a bead in its details: an open one, else the last one.
pub fn bead_section(app: &App, id: &BeadId) -> Vec<DocLine> {
    let Some(Ok(fleet)) = &app.voyages else {
        return Vec::new();
    };
    let rows = ordered(fleet);
    let mut own = rows
        .iter()
        .filter(|(_, s)| s.issue.as_deref() == Some(id.as_str()));
    let Some((_, status)) = own.next() else {
        return Vec::new();
    };
    let mut out = heading("Voyage").to_vec();
    out.push(DocLine::new(vec![
        Span::raw(format!("{} · ", clean_line(&status.course))),
        Span::styled(status.label(), style_of(status)),
        Span::styled(format!(" · {}", place(status)), theme::dim()),
        Span::styled("  W", theme::accent()),
    ]));
    if let Some(reason) = &status.reason {
        out.push(plain(clean_line(reason), Style::new(), 0));
    }
    match status.milestone() {
        Some(text) => out.push(plain(clean_line(&text), theme::dim(), 0)),
        None => out.push(plain(
            format!("Next: {}", clean_line(&status.next)),
            theme::dim(),
            0,
        )),
    }
    out
}

/// The open voyages in the Activity view. It does not call for the operator:
/// a dialog and a decision are in the line of the decisions.
pub fn activity_line(app: &App) -> Option<Line<'static>> {
    let Some(Ok(fleet)) = &app.voyages else {
        return None;
    };
    let status = fleet.voyages.iter().map(Voyage::status);
    let (mut running, mut waiting) = (0, 0);
    for status in status {
        match status.phase {
            Phase::Running => running += 1,
            Phase::Waiting => waiting += 1,
            Phase::Completed | Phase::Failed | Phase::HandedOff => {}
        }
    }
    (running + waiting > 0).then(|| {
        Line::from(vec![
            Span::styled("Voyages", theme::heading()),
            Span::styled(
                format!(" · {running} running · {waiting} waiting"),
                theme::dim(),
            ),
            Span::styled("  W", theme::accent()),
            Span::styled(" opens the list", theme::dim()),
        ])
    })
}

#[cfg(test)]
mod tests;
