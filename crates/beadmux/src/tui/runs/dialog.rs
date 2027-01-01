//! The questions over the runs. Each one keeps the [`Action`] that the
//! operator saw, so an answer never reaches another attempt or another run.

use beadmux_core::course::question::Choice;
use beadmux_core::decisions::clean_line;
use tui_input::Input;
use uuid::Uuid;

use beadmux_core::runs::Confirm;

use super::*;
use crate::tui::app::Reader;
use crate::tui::queue::{QueueForm, Target};
use crate::tui::{keymap, textarea};

/// Something that the operator types.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    PauseReason,
    TakeOverReason,
    /// The note of an answer to this question.
    Note(Uuid, Choice),
}

/// What an action on a delegated run is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// The whole run.
    Run,
    /// The operator takes over only this bead.
    Bead(String),
    /// The operator refuses the proposal, and the run ends.
    Proposal,
}

/// What a row of a menu does.
#[derive(Debug, Clone)]
pub enum Pick {
    /// One request of the run, by its id.
    Item(String),
    /// An action of the run, and the bead that it is about.
    Act(Action, Option<String>),
    Confirm(Action, Reach),
    /// Shows this agent session.
    Show(String),
}

#[derive(Debug, Clone)]
pub struct MenuRow {
    pub label: String,
    /// What the row does.
    pub note: Option<String>,
    pub pick: Pick,
}

#[derive(Debug, Clone)]
pub struct Menu {
    pub title: &'static str,
    /// The lines above the rows.
    pub notes: Vec<String>,
    pub rows: Vec<MenuRow>,
    /// The selected row.
    pub at: usize,
}

/// A question over the window. It is for the selected run.
#[derive(Debug, Clone)]
pub enum Dialog {
    Input(Ask, Action, Input),
    /// A yes or no question.
    Confirm(Action, Reach),
    /// The options of the question of a voyage, and the selected one.
    Choose(Action, Uuid, usize),
    Menu(Menu),
    /// The choices of an approval, before its plan.
    Form(Action, Box<QueueForm>),
    /// The executor makes the plan with this number.
    Reading(Action, u64),
    /// The plan, and its text.
    Plan(Action, Box<Plan>, Reader),
}

impl Dialog {
    /// True while `run` still has each action of the question.
    pub(super) fn is_valid(&self, run: &Run, found: &Found) -> bool {
        match self {
            Self::Input(_, action, _)
            | Self::Confirm(action, _)
            | Self::Choose(action, ..)
            | Self::Form(action, _)
            | Self::Reading(action, _)
            | Self::Plan(action, ..) => run.offers(action),
            Self::Menu(menu) => menu.rows.iter().all(|row| match &row.pick {
                Pick::Item(id) => found.items_of(run).iter().any(|item| item.id == *id),
                // An item can show an action of its session only.
                Pick::Act(action, _) => {
                    let mut items = found.items_of(run).into_iter();
                    run.offers(action) || items.any(|item| item.actions.contains(action))
                }
                Pick::Confirm(action, _) => run.offers(action),
                Pick::Show(name) => {
                    let mut agents = run.agents.iter();
                    agents.any(|agent| agent.is_present && agent.session == *name)
                }
            }),
        }
    }

    pub(super) fn hints(&self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Input(..) => keymap::RUN_INPUT_HINTS,
            Self::Confirm(..) => keymap::RUN_CONFIRM_HINTS,
            Self::Choose(..) | Self::Menu(_) => keymap::RUN_CHOICE_HINTS,
            Self::Form(..) => keymap::QUEUE_APPROVE_HINTS,
            Self::Reading(..) => keymap::RUN_READING_HINTS,
            Self::Plan(..) => keymap::RUN_PLAN_HINTS,
        }
    }
}

/// The question of an action, and its effect.
pub fn confirm_lines(action: &Action, reach: &Reach, run: &Run, found: &Found) -> Vec<String> {
    let step = action.step.as_deref().unwrap_or_default();
    let voyage = found.voyage(&run.id);
    let name = voyage.and_then(|voyage| voyage.step(step));
    let name = clean_line(name.map_or(step, |step| step.def.name.as_str()));
    let session = clean_line(action.session.as_deref().unwrap_or_default());
    let work = crate::cli::runs::work_cell(&run.scope);
    let (question, effect) = match (reach, action.kind) {
        (Reach::Bead(bead), _) => (
            format!("Take the bead {bead} over?"),
            "The run does not touch it again and does not end. The session, the worktree and the \
             claim of the bead stay. A proposal is not ready until you verify the bead."
                .to_owned(),
        ),
        (Reach::Proposal, _) => (
            crate::delegate::REJECT_QUESTION.to_owned(),
            crate::delegate::reject_text(&run.id),
        ),
        (Reach::Run, kind) => {
            let question = match kind {
                ActionKind::Resume if !name.is_empty() => format!("Resume the run at {name}?"),
                ActionKind::Retry => format!("Run {name} one more time?"),
                ActionKind::TakeOver => format!("Continue {work} manually?"),
                ActionKind::Stop => format!("Stop the agent {session}?"),
                ActionKind::Remove if run.source == Source::Queue => {
                    format!("Remove {work} from the queue?")
                }
                ActionKind::Remove => format!("Remove the agent {session}?"),
                kind => format!("{} {work}?", kind.label()),
            };
            (question, format!("This {}.", action.effect))
        }
    };
    vec![format!("{question} y/n"), effect]
}

impl Window {
    /// Starts `action` of `run`: its question, or the command when it needs no
    /// question.
    pub(super) fn begin(&mut self, action: Action, run: &Run) -> Option<Effect> {
        if self.busy.is_some() && !matches!(action.kind, ActionKind::Attach | ActionKind::Inspect) {
            return say(BUSY);
        }
        let is_voyage = run.source == Source::Voyage;
        match action.kind {
            ActionKind::Attach => return action.session.map(Effect::Session),
            ActionKind::Inspect => (self.detail, self.scroll) = (true, 0),
            ActionKind::Recover => return Some(Effect::Report(None)),
            ActionKind::Approve => return Some(Effect::Approve(action)),
            ActionKind::Answer => match &action.question {
                Some(question) => {
                    let question = question.parse().ok()?;
                    self.dialog = Some(Dialog::Choose(action, question, 0));
                }
                None => {
                    let record = action.decision?;
                    return Some(Effect::Record(BeadId::new(record)));
                }
            },
            ActionKind::Pause if is_voyage => {
                self.dialog = Some(Dialog::Input(Ask::PauseReason, action, Input::default()));
            }
            ActionKind::TakeOver if is_voyage => {
                self.dialog = Some(Dialog::Input(Ask::TakeOverReason, action, Input::default()));
            }
            ActionKind::TakeOver => self.dialog = Some(take_over(action, run)),
            _ if action.confirm == Confirm::None => return send(action, Reach::Run, run),
            _ => self.dialog = Some(Dialog::Confirm(action, Reach::Run)),
        }
        None
    }

    pub(super) fn on_dialog_key(
        &mut self,
        dialog: Dialog,
        key: KeyEvent,
        run: &Run,
        found: &Found,
    ) -> Option<Effect> {
        match dialog {
            Dialog::Input(ask, action, mut input) => match key.code {
                KeyCode::Esc => None,
                KeyCode::Enter => {
                    let text = input.value().trim();
                    let text = (!text.is_empty()).then(|| text.to_owned());
                    Some(Effect::Send(Work::Voyage(match ask {
                        Ask::PauseReason => Control::Pause { reason: text },
                        Ask::TakeOverReason => Control::TakeOver { reason: text },
                        Ask::Note(question, choice) => Control::Answer(Decided {
                            question,
                            choice,
                            text,
                        }),
                    })))
                }
                _ => {
                    textarea::edit(&mut input, key);
                    self.dialog = Some(Dialog::Input(ask, action, input));
                    None
                }
            },
            Dialog::Confirm(action, reach) => match key.code {
                KeyCode::Char('y' | 'Y') => send(action, reach, run),
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
                _ => {
                    self.dialog = Some(Dialog::Confirm(action, reach));
                    None
                }
            },
            Dialog::Choose(action, id, at) => {
                self.dialog = match menu_key(key.code, at, Choice::ALL.len()) {
                    MenuKey::Close => None,
                    MenuKey::Take => {
                        let ask = Ask::Note(id, Choice::ALL[at]);
                        Some(Dialog::Input(ask, action, Input::default()))
                    }
                    MenuKey::At(at) => Some(Dialog::Choose(action, id, at)),
                };
                None
            }
            Dialog::Menu(mut menu) => match menu_key(key.code, menu.at, menu.rows.len()) {
                MenuKey::Close => None,
                MenuKey::Take => match menu.rows.swap_remove(menu.at).pick {
                    Pick::Item(id) => self.take_up(found.item(&id)?, run),
                    Pick::Act(action, bead) => match action.kind {
                        ActionKind::Recover => Some(Effect::Report(bead)),
                        _ => self.begin(action, run),
                    },
                    Pick::Confirm(action, reach) => {
                        self.dialog = Some(Dialog::Confirm(action, reach));
                        None
                    }
                    Pick::Show(name) => Some(Effect::Session(name)),
                },
                MenuKey::At(at) => {
                    menu.at = at;
                    self.dialog = Some(Dialog::Menu(menu));
                    None
                }
            },
            // The application has the screen for their keys.
            dialog @ (Dialog::Form(..) | Dialog::Reading(..) | Dialog::Plan(..)) => {
                self.dialog = Some(dialog);
                None
            }
        }
    }
}

enum MenuKey {
    Close,
    Take,
    At(usize),
}

fn menu_key(code: KeyCode, at: usize, rows: usize) -> MenuKey {
    let last = rows.saturating_sub(1);
    match code {
        KeyCode::Esc | KeyCode::Char('q') => MenuKey::Close,
        KeyCode::Enter => MenuKey::Take,
        KeyCode::Down | KeyCode::Char('j') => MenuKey::At((at + 1).min(last)),
        KeyCode::Up | KeyCode::Char('k') => MenuKey::At(at.saturating_sub(1)),
        KeyCode::Home | KeyCode::Char('g') => MenuKey::At(0),
        KeyCode::End | KeyCode::Char('G') => MenuKey::At(last),
        _ => MenuKey::At(at),
    }
}

/// A delegated run can give up one bead, its proposal or all its work.
fn take_over(action: Action, run: &Run) -> Dialog {
    let row = |label: String, note: &str, reach| MenuRow {
        label,
        note: Some(note.to_owned()),
        pick: Pick::Confirm(action.clone(), reach),
    };
    let mut rows = vec![row("the whole run".to_owned(), action.effect, Reach::Run)];
    rows.extend(run.work.iter().map(|work| {
        let note = "the run does not touch this bead again, and it does not end";
        let label = format!("only {}", work.bead);
        row(label, note, Reach::Bead(work.bead.clone()))
    }));
    let combined = run.combined.as_ref();
    if combined.is_some_and(|combined| combined.run == run.id) {
        let note = "refuses the proposal and ends the run. Nothing goes away";
        rows.push(row("reject the proposal".to_owned(), note, Reach::Proposal));
    }
    match rows.len() {
        1 => Dialog::Confirm(action, Reach::Run),
        _ => Dialog::Menu(Menu {
            title: " Continue manually ",
            notes: Vec::new(),
            rows,
            at: 0,
        }),
    }
}

/// The command of an action after its question.
fn send(action: Action, reach: Reach, run: &Run) -> Option<Effect> {
    let Action {
        kind,
        attempt,
        step,
        ..
    } = &action;
    let (kind, attempt) = (*kind, attempt.clone());
    if action.session.is_some() {
        return Some(Effect::Agent(action));
    }
    match (run.source, kind) {
        (Source::Voyage, ActionKind::Resume) => {
            Some(Effect::Send(Work::Voyage(Control::Resume { attempt })))
        }
        (Source::Voyage, ActionKind::Retry) => Some(Effect::Send(Work::Voyage(Control::Retry {
            navpoint: step.clone()?,
            attempt,
        }))),
        (Source::Queue, _) => {
            let target = Target {
                run: run.id.clone(),
                bead: run.scope.beads.first()?.id.clone(),
            };
            Some(Effect::Queue(match kind {
                ActionKind::Pause => Change::SetRunPaused(target, true),
                ActionKind::Resume => Change::SetRunPaused(target, false),
                ActionKind::Remove => Change::Remove(target),
                _ => return None,
            }))
        }
        (Source::Delegated, _) => Some(Effect::Send(Work::Team(match (reach, kind) {
            (Reach::Bead(bead), _) => TeamChange::TakeBead(bead),
            (Reach::Proposal, _) => TeamChange::Reject,
            (Reach::Run, ActionKind::Pause) => TeamChange::Pause,
            (Reach::Run, ActionKind::Resume) => TeamChange::Resume,
            (Reach::Run, ActionKind::TakeOver) => TeamChange::HandOff,
            _ => return None,
        }))),
        _ => None,
    }
}
