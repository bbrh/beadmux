//! The status bar: key hints or a message on the left, the number of
//! picked beads, of the runs that need the operator and the tool health on the
//! right. The first hint is the next action on the selected work.

use beadmux_beads::BeadStatus;
use beadmux_core::runtime::SessionView;
use beadmux_core::{AgentStatus, WorktreeState};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::context::ToolState;
use crate::tui::app::{
    App, BeadForm, FormField, Level, Overlay, StartField, StartForm, StartView, Work,
};
use crate::tui::keymap;
use crate::tui::runs::Found;
use crate::tui::text;
use crate::tui::theme;

/// On a narrower screen, the number of the runs that need the operator shows
/// without its words, so that some hints fit.
const SHORT_WIDTH: u16 = 70;

pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let mut health = health(app, true);
    // The keys of a window come before the number of the runs that wait.
    if app.overlay.is_some() && app.flash.is_none() {
        let set = hint_set(app);
        let all = hints(app, &set, usize::MAX).width();
        if all + health.width() + 2 > usize::from(area.width) {
            health = self::health(app, false);
        }
    }
    let health_width = u16::try_from(health.width()).unwrap_or(0);
    let left_width = usize::from(area.width.saturating_sub(health_width + 2));
    if let Some(focus) = &app.focus {
        let left = focus_line(app, &focus.name, left_width);
        buf.set_line(area.x, area.y, &left, area.width);
        let x = area.right().saturating_sub(health_width);
        buf.set_line(x, area.y, &health, health_width);
        return;
    }
    let left = match &app.flash {
        Some(flash) => {
            let (prefix, style) = match flash.level {
                Level::Info => ("", Style::new()),
                Level::Warn => ("! ", Style::new().fg(theme::AMBER)),
                Level::Error => ("✕ ", theme::error()),
            };
            let text = text::truncate(&format!("{prefix}{}", flash.text), left_width);
            Line::styled(text, style)
        }
        None => hints(app, &hint_set(app), left_width),
    };
    buf.set_line(area.x, area.y, &left, area.width);
    let x = area.right().saturating_sub(health_width);
    buf.set_line(x, area.y, &health, health_width);
}

/// The status line of the live focus: where the keys go, the exit key and
/// the current message.
fn focus_line(app: &App, name: &str, width: usize) -> Line<'static> {
    let mut spans = vec![
        Span::styled("Keys go to ", theme::dim()),
        Span::styled(name.to_owned(), theme::accent()),
        Span::styled(" · ", theme::faint()),
        Span::styled(app.exit_key.label(), theme::accent_bold()),
        Span::styled(" returns", theme::dim()),
    ];
    if let Some((_, label)) = app.full_screen_hint() {
        spans.push(Span::styled(" · ", theme::faint()));
        spans.push(Span::styled(
            app.full_screen_key.label(),
            theme::accent_bold(),
        ));
        spans.push(Span::styled(format!(" {label}"), theme::dim()));
    }
    if let Some(flash) = &app.flash {
        let style = match flash.level {
            Level::Info => theme::dim(),
            Level::Warn => Style::new().fg(theme::AMBER),
            Level::Error => theme::error(),
        };
        spans.push(Span::styled(" · ", theme::faint()));
        spans.push(Span::styled(flash.text.clone(), style));
    }
    super::fit(Line::from(spans), u16::try_from(width).unwrap_or(u16::MAX))
}

/// The hints of the status bar.
struct Hints {
    set: Vec<(&'static str, &'static str)>,
    /// A hint that stays at the end, also when the others do not fit.
    last: Option<(&'static str, &'static str)>,
}

impl Hints {
    fn of(set: &[(&'static str, &'static str)]) -> Self {
        Self {
            set: set.to_vec(),
            last: None,
        }
    }
}

/// The hints of the start window.
fn start_hints(form: &StartForm, screen: Rect) -> Vec<(&'static str, &'static str)> {
    let set = match &form.view {
        StartView::Reading { .. } => return keymap::START_READING_HINTS.to_vec(),
        StartView::Starting(_) => return keymap::START_RUNS_HINTS.to_vec(),
        StartView::Question(question) => {
            let back = ("n", "back to the form");
            return match question.text.at_end(screen) {
                true => vec![("y", question.yes_hint()), ("j k", "scroll"), back],
                false => vec![("j k", "scroll to the end"), back],
            };
        }
        StartView::Form => match form.field {
            StartField::Branch => keymap::START_BRANCH_HINTS,
            StartField::Model => keymap::START_MODEL_HINTS,
            StartField::Task | StartField::Complexity => keymap::START_TASK_HINTS,
            StartField::Workflow => keymap::START_STEPS_HINTS,
            _ if form.types() => keymap::START_TEXT_HINTS,
            _ => keymap::START_CHOICE_HINTS,
        },
    };
    let enter = match form.work {
        Work::Agent if form.queues() => keymap::START_QUEUE_HINT,
        Work::Agent => return set.to_vec(),
        Work::Workflow | Work::Step | Work::Coordinated => keymap::START_PLAN_HINT,
    };
    let set = set.iter().copied();
    set.map(|hint| if hint.0 == enter.0 { enter } else { hint })
        .collect()
}

/// The hints for the open dialog, else for the selected bead and its agent.
fn hint_set(app: &App) -> Hints {
    let set = match app.overlay {
        Some(Overlay::Filter(_)) => keymap::FILTER_HINTS,
        Some(Overlay::CloseReason { ref beads, .. }) if beads.skipped().is_some() => {
            keymap::REASON_PICKED_HINTS
        }
        Some(Overlay::CloseReason { .. }) => keymap::REASON_HINTS,
        Some(Overlay::Rename(_)) => keymap::RENAME_HINTS,
        Some(Overlay::Folders(_)) => keymap::FOLDERS_HINTS,
        Some(Overlay::Paths(ref window)) if window.outside().is_empty() => keymap::DISMISS_HINTS,
        Some(Overlay::Paths(_)) => keymap::PATHS_HINTS,
        Some(Overlay::Decisions(ref inbox)) if inbox.prompt.is_some() => {
            keymap::DECISION_PROMPT_HINTS
        }
        Some(Overlay::Decisions(_)) => keymap::DECISIONS_HINTS,
        Some(Overlay::Course(ref window)) => return keep_last(window.hints().to_vec()),
        Some(Overlay::Runs(ref window)) => {
            let hints = window.hints(app.runs.as_ref(), app.queue.record.paused);
            return keep_last(hints);
        }
        Some(Overlay::Capacity(_)) => keymap::CAPACITY_HINTS,
        Some(Overlay::StatusMenu { .. }) => keymap::STATUS_HINTS,
        Some(Overlay::StartForm(ref form)) => return keep_last(start_hints(form, app.screen)),
        Some(Overlay::Delegate(ref window)) => {
            // With the recovery keys, the hints are long. The last hint tells
            // how to leave the window or the question.
            let mut set = window.hints();
            let last = if window.has_recovery() {
                set.pop()
            } else {
                None
            };
            return Hints { set, last };
        }
        Some(Overlay::TerminalMenu { .. }) => {
            let mut set = keymap::TERMINAL_MENU_HINTS.to_vec();
            if app.window.is_some() {
                set.insert(2, keymap::TERMINAL_WINDOW_HINT);
            }
            return Hints { set, last: None };
        }
        Some(Overlay::PrMenu { .. }) => keymap::PR_MENU_HINTS,
        Some(Overlay::ConfirmPr { .. }) => keymap::CONFIRM_PR_HINTS,
        Some(Overlay::BeadForm(ref form)) => return form_hints(form),
        Some(Overlay::ConfirmStop { .. }) => keymap::CONFIRM_STOP_HINTS,
        Some(Overlay::ConfirmUnlock { .. }) => keymap::CONFIRM_UNLOCK_HINTS,
        Some(Overlay::ConfirmRootPull(_)) => keymap::CONFIRM_ROOT_PULL_HINTS,
        Some(Overlay::ConfirmStopTerminal { .. }) => keymap::CONFIRM_STOP_TERMINAL_HINTS,
        Some(Overlay::ConfirmRemove { .. }) => keymap::CONFIRM_REMOVE_HINTS,
        Some(Overlay::ConfirmForget { .. }) => keymap::CONFIRM_FORGET_HINTS,
        Some(Overlay::ConfirmStart { .. }) => keymap::CONFIRM_START_HINTS,
        Some(Overlay::ConfirmQuit) => keymap::CONFIRM_QUIT_HINTS,
        Some(Overlay::Help { all, .. }) => {
            let mut set = keymap::HELP_HINTS.to_vec();
            for hint in set.iter_mut().filter(|(key, _)| all && *key == "tab") {
                hint.1 = "fewer keys";
            }
            return keep_last(set);
        }
        Some(Overlay::Error { .. }) => keymap::DISMISS_HINTS,
        Some(Overlay::History(ref browser)) => browser.hints(),
        None => {
            let mut hints = bead_hints(app);
            // The way back to the two panels, before `q quit` or at the end.
            if let Some(hint) = app.full_screen_hint().filter(|_| app.full_screen) {
                let at = hints.set.iter().position(|(key, _)| *key == "q");
                hints.set.insert(at.unwrap_or(hints.set.len()), hint);
            }
            return hints;
        }
    };
    Hints::of(set)
}

/// The hints of the Queue row.
fn queue_hints(app: &App) -> Hints {
    let mut set = keymap::QUEUE_ROW_HINTS.to_vec();
    if !app.one_panel() {
        set.retain(|(key, _)| *key != "tab");
    }
    Hints {
        set,
        last: Some(keymap::HELP_HINT),
    }
}

/// Hints whose last one, `esc`, stays also on a narrow screen.
fn keep_last(mut set: Vec<(&'static str, &'static str)>) -> Hints {
    let last = set.pop();
    Hints { set, last }
}

/// The hints of the active field, then the hints of `⏎` and `esc`.
fn form_hints(form: &BeadForm) -> Hints {
    let mut set = match form.field {
        FormField::Title | FormField::Assignee | FormField::Feature | FormField::Labels => {
            keymap::FORM_LINE_HINTS
        }
        FormField::Description | FormField::Design | FormField::Acceptance | FormField::Notes => {
            keymap::FORM_TEXT_HINTS
        }
        FormField::Type => keymap::FORM_TYPE_HINTS,
        FormField::Status => keymap::FORM_STATUS_HINTS,
        FormField::Priority => keymap::FORM_PRIORITY_HINTS,
        FormField::Parent | FormField::Promote => keymap::FORM_PARENT_HINTS,
        FormField::Paths => keymap::FORM_PATHS_HINTS,
    }
    .to_vec();
    set.push(match form.target {
        Some(_) => keymap::FORM_SAVE_HINT,
        None => keymap::FORM_CREATE_HINT,
    });
    set.push(keymap::FORM_CANCEL_HINT);
    Hints { set, last: None }
}

/// The next action on the selected work: the first hint without a dialog.
pub fn next_hint(app: &App) -> Option<(&'static str, &'static str)> {
    bead_hints(app).set.first().copied()
}

fn bead_hints(app: &App) -> Hints {
    if app.diff_view.is_some() {
        return Hints {
            set: keymap::DIFF_HINTS.to_vec(),
            last: Some(keymap::HELP_HINT),
        };
    }
    if app.activity_selected() {
        return Hints {
            set: if app.activity.focus {
                keymap::ACTIVITY_HINTS
            } else {
                keymap::ACTIVITY_ROW_HINTS
            }
            .to_vec(),
            last: Some(keymap::HELP_HINT),
        };
    }
    if app.queue_selected() {
        return queue_hints(app);
    }
    if app.deployments_selected() {
        let mut set = if app.deployments.focus {
            keymap::DEPLOYMENTS_HINTS
        } else {
            keymap::DEPLOYMENTS_ROW_HINTS
        }
        .to_vec();
        if app.deployments.focus && app.highlighted_deployment().is_none() {
            set.retain(|(key, _)| !["⏎", "y"].contains(key));
        }
        if !app.one_panel() {
            set.retain(|(key, _)| *key != "tab");
        }
        return Hints {
            set,
            last: Some(keymap::HELP_HINT),
        };
    }
    if app.picked_count() > 0 {
        let mut set = keymap::PICKED_HINTS.to_vec();
        if app.pr_section_selected() {
            set[0] = ("space", "hide or show");
        } else if !app.bead_row_selected() {
            // `space` picks only the bead of a bead row.
            set.remove(0);
        }
        return Hints {
            set,
            last: Some(keymap::HELP_HINT),
        };
    }
    let pr_row = app.pr_section_selected() || app.selected_pr().is_some();
    if pr_row && app.selected_session().is_none() {
        let mut set = keymap::PR_HINTS.to_vec();
        if !app.pr_section_selected() {
            set.retain(|(key, _)| *key != "space");
        }
        if app.diff_target().is_none() {
            set.retain(|(key, _)| *key != "d");
        }
        if !app.one_panel() {
            set.retain(|(key, _)| *key != "tab");
        }
        return Hints {
            set,
            last: Some(keymap::HELP_HINT),
        };
    }
    let closed = app
        .selected_bead()
        .is_some_and(|b| b.status == BeadStatus::Closed);
    let session = app.selected_session();
    let mut set = match session {
        None if app.selected_terminal().is_some() => keymap::TERMINAL_HINTS.to_vec(),
        Some(view) if view.is_live() => keymap::LIVE_HINTS.to_vec(),
        Some(_) => keymap::EXITED_HINTS.to_vec(),
        None if app.title_selected() => keymap::PROJECT_TITLE_HINTS.to_vec(),
        None if app.project_selected() => keymap::PROJECT_START_HINTS.to_vec(),
        None if closed => keymap::CLOSED_HINTS.to_vec(),
        None if app.selected_bead().is_none() => keymap::NO_ROW_HINTS.to_vec(),
        None => keymap::BEAD_HINTS.to_vec(),
    };
    match session {
        Some(view) if !view.is_live() && view.session.worktree.is_some() => {
            set.insert(1, keymap::REMOVE_WORKTREE_HINT);
        }
        Some(view) if !view.is_live() => set.insert(1, keymap::REMOVE_HINT),
        _ => {}
    }
    if app.can_unlock() {
        set.insert(set.len().min(2), keymap::UNLOCK_HINT);
    }
    let found = app.runs.as_ref().zip(app.selected_bead());
    // The commits of a review worktree are the commits of the pull request.
    if !pr_row && let Some(view) = session.filter(|view| has_unmerged_commits(view)) {
        // A workflow and a coordinated run publish their work themselves.
        let is_owned = found.is_some_and(|(found, bead)| found.owns_work(bead.id.as_str()));
        let at = match view.status {
            _ if is_owned || app.work_sent(view) => set.len(),
            AgentStatus::Exited { .. } => 0,
            AgentStatus::Idle => 1,
            _ => set.len(),
        };
        set.insert(at, keymap::PULL_REQUEST_HINT);
    }
    if app.project_selected() || pr_row {
        // The project section and a pull request are not beads.
        set.retain(|(key, _)| *key != "C");
    }
    if let Some(label) = found.and_then(|(found, bead)| found.need_text(bead.id.as_str())) {
        set.retain(|(key, _)| *key != "W");
        set.insert(0, ("W", label));
    }
    // Each project session has its own row, so it needs no `[ ]`.
    if !app.project_selected() && app.session_position().is_some_and(|(_, count)| count > 1) {
        let at = set.len().min(3);
        set.insert(at, keymap::SESSIONS_HINT);
    }
    Hints {
        set,
        last: Some(keymap::HELP_HINT),
    }
}

/// True when the last worktree check found commits of the session branch
/// that are not in the base branch.
fn has_unmerged_commits(view: &SessionView) -> bool {
    matches!(&view.worktree_state, Some(WorktreeState::Known(counts)) if counts.unmerged_commits > 0)
}

/// The hints that fit in `width` columns, as `key label` pairs. The
/// configured key replaces [`keymap::FULL_SCREEN_KEY`].
fn hints(app: &App, hints: &Hints, width: usize) -> Line<'static> {
    let full_screen_key = app.full_screen_key.label();
    let shown = |(key, label): (&'static str, &'static str)| {
        if key == keymap::FULL_SCREEN_KEY {
            (full_screen_key.clone(), label)
        } else {
            (key.to_owned(), label)
        }
    };
    let hint_width = |hint: &(&'static str, &'static str)| {
        let (key, label) = shown(*hint);
        text::width(&key) + 1 + text::width(label)
    };
    let reserved = hints.last.as_ref().map_or(0, |h| hint_width(h) + 2);
    let mut spans = Vec::new();
    let mut used = 0;
    for hint in &hints.set {
        let gap = if spans.is_empty() { 0 } else { 2 };
        let w = gap + hint_width(hint);
        if used + w + reserved > width {
            break;
        }
        used += w;
        push_hint(&mut spans, shown(*hint));
    }
    if let Some(last) = hints.last
        && used + reserved <= width
    {
        push_hint(&mut spans, shown(last));
    }
    Line::from(spans)
}

fn push_hint(spans: &mut Vec<Span<'static>>, (key, label): (String, &str)) {
    if !spans.is_empty() {
        spans.push(Span::raw("  "));
    }
    spans.push(Span::styled(key, theme::accent()));
    spans.push(Span::styled(format!(" {label}"), theme::dim()));
}

/// The right side of the status bar: the number of picked beads, when
/// some beads are picked, the number of runs and questions that need the
/// operator, then the tool health. An action applies to all
/// picked beads, also to those that are not on the screen, so the number
/// shows at all times.
fn health(app: &App, with_needs: bool) -> Line<'static> {
    let bd = match (&app.beads_error, &app.tools.bd) {
        (Some(_), _) => ('!', theme::error()),
        (None, state) => tool_glyph(state),
    };
    let tmux = match (&app.tmux, &app.tools.tmux) {
        (Err(_), ToolState::Ok(_)) => ('!', Style::new().fg(theme::AMBER)),
        (_, state) => tool_glyph(state),
    };
    let mut spans = Vec::new();
    let picked = app.picked_count();
    if picked > 0 {
        let text = format!("{} {picked} picked", theme::PICKED_GLYPH);
        spans.push(Span::styled(text, theme::picked()));
        spans.push(Span::raw("  "));
    }
    let needs = app.runs.as_ref().map_or(0, Found::needs);
    if with_needs && needs > 0 {
        spans.push(Span::styled("i", theme::accent()));
        let text = match (app.screen.width < SHORT_WIDTH, needs) {
            (true, _) => format!(" {needs}  "),
            (false, 1) => " 1 needs you  ".to_owned(),
            (false, _) => format!(" {needs} need you  "),
        };
        spans.push(Span::styled(text, theme::work()));
    }
    spans.extend([
        Span::styled("bd ", theme::dim()),
        Span::styled(bd.0.to_string(), bd.1),
        Span::styled("  tmux ", theme::dim()),
        Span::styled(tmux.0.to_string(), tmux.1),
    ]);
    Line::from(spans)
}

fn tool_glyph(state: &ToolState) -> (char, Style) {
    match state {
        ToolState::Ok(_) => ('✓', Style::new().fg(theme::GREEN)),
        ToolState::Missing(_) => ('✕', theme::error()),
        ToolState::Error(_) => ('!', Style::new().fg(theme::AMBER)),
    }
}
