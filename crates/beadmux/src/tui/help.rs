//! The help overlay: the next action on the selected work, the keys in groups,
//! the search, and the gray keys that do nothing now. At first it has only the
//! keys of each day ([`keymap::EVERYDAY`]). `tab` and a search show all keys.
//! `update` and the view use the same functions, so the scroll limit agrees
//! with the drawn dialog.

use beadmux_beads::{Bead, BeadStatus};
use beadmux_core::AgentStatus;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{App, PrItem, review_key};
use super::keymap::{self, HelpGroup, When};
use super::text::{self, DocLine};
use super::theme;
use super::view::next_hint;

/// The largest width of the help dialog, with its border.
pub const MAX_WIDTH: u16 = 72;

/// The text of the empty search line.
pub const SEARCH_HINT: &str = "Type a key or a word. Gray keys do nothing now.";

/// The letters of an old name that the search needs. Fewer letters are also
/// the start of other words.
const OLD_NAME_START: usize = 4;

/// The width of the help dialog on a screen.
pub fn width(screen: Rect) -> u16 {
    MAX_WIDTH.min(screen.width.saturating_sub(4))
}

/// The number of help lines that the dialog shows at one time. The search
/// line and the rule below it use 2 more rows. The dialog stays above the
/// status bar, so its hints stay on the screen.
pub fn visible_rows(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(9))
}

/// The largest scroll position of the help.
pub fn max_scroll(app: &App, query: &str, all: bool) -> usize {
    build(app, query, all)
        .lines
        .len()
        .saturating_sub(visible_rows(app.screen))
}

/// The help for a query.
pub struct Help {
    /// The lines, wrapped to the inner width of the dialog.
    pub lines: Vec<Line<'static>>,
    /// The number of key rows that match the query. `None` without a query.
    pub matches: Option<usize>,
    /// The first line of the first key row that matches the query.
    pub first_match: Option<usize>,
}

/// The help lines. Without `all` and without a query, they have only the
/// keys of each day. A query grays out the rows that do not match it, and
/// marks the matched text. A key that does nothing now is gray also
/// without a query.
pub fn build(app: &App, query: &str, all: bool) -> Help {
    let words: Vec<Vec<char>> = query
        .split_whitespace()
        .map(|w| w.chars().collect())
        .collect();
    let exit_key = app.exit_key.label();
    let full_screen_key = app.full_screen_key.label();
    let key_of = |key: &str| match key {
        keymap::EXIT_KEY => exit_key.clone(),
        keymap::FULL_SCREEN_KEY => full_screen_key.clone(),
        _ => key.to_owned(),
    };
    let all_groups = || keymap::EVERYDAY.iter().chain(keymap::MORE);
    let key_width = all_groups()
        .flat_map(|(_, rows)| rows.iter())
        .map(|(key, _, _)| text::width(&key_of(key)))
        .max()
        .unwrap_or(0)
        + 2;
    let inner = usize::from(width(app.screen).saturating_sub(4));
    let mut help = Help {
        lines: Vec::new(),
        matches: (!words.is_empty()).then_some(0),
        first_match: None,
    };
    help.lines
        .extend(text::wrap(next_line(app).as_slice(), inner));
    let is_short = !all && words.is_empty();
    let groups: Vec<&HelpGroup> = match is_short {
        true => keymap::EVERYDAY.iter().collect(),
        false => all_groups().collect(),
    };
    for &(title, rows) in groups {
        help.lines.push(Line::default());
        let found = rows
            .iter()
            .any(|(key, action, _)| matches(&words, &key_of(key), action));
        let style = if found {
            theme::heading()
        } else {
            theme::faint()
        };
        help.lines.push(Line::styled(title, style));
        for &(key, action, when) in rows {
            let key = key_of(key);
            let hit = matches(&words, &key, action);
            let (key_style, action_style) = match (hit, usable(app, when)) {
                (false, _) => (theme::faint(), theme::faint()),
                (true, true) => (theme::accent(), Style::new()),
                (true, false) => (theme::dim(), theme::dim()),
            };
            let marked: &[Vec<char>] = if hit { &words } else { &[] };
            let mut spans = mark(&key, marked, true, key_style);
            let padding = key_width.saturating_sub(text::width(&key));
            spans.push(Span::styled(" ".repeat(padding), key_style));
            spans.extend(mark(action, marked, false, action_style));
            if hit && let Some(count) = help.matches.as_mut() {
                *count += 1;
                help.first_match.get_or_insert(help.lines.len());
            }
            let row = DocLine::new(spans).indented(key_width);
            help.lines.extend(text::wrap(&[row], inner));
        }
    }
    if is_short {
        let count = all_groups().map(|(_, rows)| rows.len()).sum::<usize>();
        let more = DocLine::new(vec![
            Span::styled(text::pad("tab", key_width), theme::accent()),
            Span::styled(
                format!("Show all {count} keys. A search finds them too."),
                theme::dim(),
            ),
        ]);
        help.lines.push(Line::default());
        help.lines
            .extend(text::wrap(&[more.indented(key_width)], inner));
    }
    let legend = legend(key_width);
    help.lines.push(Line::default());
    help.lines.extend(text::wrap(&legend, inner));
    help
}

/// The next action on the selected work, as the first hint of the status bar.
fn next_line(app: &App) -> Option<DocLine> {
    let (key, label) = next_hint(app)?;
    let mut spans = vec![
        Span::styled("Next: ", theme::dim()),
        Span::styled(key, theme::accent_bold()),
        Span::raw(format!(" {label}")),
    ];
    let bead = app.selected_bead().filter(|_| app.picked_count() == 0);
    spans.extend(bead.map(|bead| Span::styled(format!(" · {}", bead.id), theme::dim())));
    Some(DocLine::new(spans))
}

/// The lines that explain the glyphs of the tree.
fn legend(key_width: usize) -> Vec<DocLine> {
    let agent = |status: AgentStatus, label: &'static str| {
        [
            Span::styled(status.glyph().to_string(), theme::agent(status)),
            Span::styled(format!(" {label}  "), theme::dim()),
        ]
    };
    let mut agents = vec![Span::styled(text::pad("Agents", key_width), theme::dim())];
    agents.extend(agent(AgentStatus::Running, "running"));
    agents.extend(agent(AgentStatus::Waiting, "waits"));
    agents.extend(agent(AgentStatus::Idle, "idle"));
    agents.extend(agent(AgentStatus::Starting, "starting"));
    agents.extend(agent(AgentStatus::Exited { code: None }, "exited"));
    let bead = |status: BeadStatus, blocked: bool| {
        let (glyph, style) = theme::bead_status(status, blocked);
        [
            Span::styled(glyph.to_string(), style),
            Span::styled(
                format!(" {}  ", theme::bead_status_label(status, blocked)),
                theme::dim(),
            ),
        ]
    };
    let mut beads = vec![Span::styled(text::pad("Beads", key_width), theme::dim())];
    beads.extend(bead(BeadStatus::Open, false));
    beads.extend(bead(BeadStatus::InProgress, false));
    beads.extend(bead(BeadStatus::Open, true));
    beads.extend(bead(BeadStatus::Deferred, false));
    beads.extend(bead(BeadStatus::Closed, false));
    let worktree = vec![
        Span::styled(text::pad("Worktree", key_width), theme::dim()),
        Span::styled(theme::WORK_GLYPH.to_string(), theme::work()),
        Span::styled(" changes or commits that are not merged", theme::dim()),
    ];
    let root = vec![
        Span::styled(text::pad("Root", key_width), theme::dim()),
        Span::styled(theme::WORK_GLYPH.to_string(), theme::work()),
        Span::styled(
            " the project root changed during the project session",
            theme::dim(),
        ),
    ];
    let push = vec![
        Span::styled(text::pad("Push", key_width), theme::dim()),
        Span::styled(theme::PUSH_GLYPH.to_string(), theme::push(0)),
        Span::styled(
            " bdm pushes the branch and opens the pull request",
            theme::dim(),
        ),
    ];
    let sent = vec![
        Span::styled(text::pad("Sent", key_width), theme::dim()),
        Span::styled(theme::SENT_GLYPH.to_string(), theme::sent()),
        Span::styled(
            " open pull requests have all the work of the worktrees",
            theme::dim(),
        ),
    ];
    let picked = vec![
        Span::styled(text::pad("Picked", key_width), theme::dim()),
        Span::styled(theme::PICKED_GLYPH.to_string(), theme::picked()),
        Span::styled(" the bead is one of the picked beads", theme::dim()),
    ];
    [agents, beads, picked, worktree, root, push, sent]
        .into_iter()
        .map(|spans| DocLine::new(spans).indented(key_width))
        .collect()
}

/// True when the key of the condition does something now.
fn usable(app: &App, when: When) -> bool {
    let tmux = app.tmux.is_ok();
    let bead = app.selected_bead();
    let session = app.selected_session();
    let picked = app.picked_count() > 0;
    let row_start = || {
        app.agent_row_key()
            .is_some_and(|id| !app.starting.contains(&id))
    };
    // The bead keys apply to the picked beads, else to the selected bead.
    let any_target = |closed: bool| {
        let is = |b: &Bead| (b.status == BeadStatus::Closed) == closed;
        if app.picked_count() > 0 {
            app.picked_beads().into_iter().any(is)
        } else {
            bead.is_some_and(is)
        }
    };
    match when {
        When::Always => true,
        When::Bead => bead.is_some(),
        When::OpenBead => any_target(false),
        When::ClosedBead => any_target(true),
        When::BeadOrPicked => bead.is_some() || app.picked_count() > 0,
        When::BeadRow => app.bead_row_selected(),
        When::Picked => app.picked_count() > 0,
        When::Start => tmux && row_start(),
        // With picked beads, `t` applies to them and not to the row.
        When::StartWindow if picked => {
            let beads = app.picked_beads();
            tmux && beads.iter().any(|bead| !app.start_skips(&bead.id))
        }
        When::StartWindow => tmux && row_start(),
        When::Review => {
            tmux && !picked
                && app
                    .selected_pr()
                    .and_then(PrItem::open)
                    .is_some_and(|pr| !app.starting.contains(&review_key(pr.number)))
        }
        When::Tmux => tmux,
        When::Pane => {
            tmux && (app.selected_terminal().is_some() || session.is_some_and(|s| s.is_live()))
        }
        When::Exited => tmux && session.is_some_and(|s| !s.is_live()),
        When::Unlock => tmux && app.can_unlock(),
        When::RootPull => app.root_pull.is_some(),
        When::PullRequest => session
            .and_then(|s| s.session.worktree.as_ref())
            .is_some_and(|tree| !app.pushing(&tree.branch)),
        When::TwoAgents => app.session_position().is_some_and(|(_, count)| count > 1),
        When::Waiting => app
            .sessions
            .iter()
            .any(|s| s.status == AgentStatus::Waiting),
        When::Views => app.one_panel() || app.has_views(),
        When::Wide => !app.one_panel(),
        When::FullScreen => app.full_screen_hint().is_some(),
        When::PrList => app.pr_list_on(),
        When::PrSection => app.pr_section_selected(),
        When::LastPane => app.last_pane().is_some(),
        When::Diff => app.diff_view.is_some() || app.diff_target().is_some(),
        When::DiffOpen => app.diff_view.is_some(),
        When::Activity => app.activity_selected(),
        When::ActivityRow => app.activity_selected() && !app.activity.focus,
        When::ActivityFocus => app.activity.focus,
        When::QueueRow => app.queue_selected(),
        When::DeploymentsRow => app.deployments_selected() && !app.deployments.focus,
        When::DeploymentsFocus => app.deployments.focus,
        When::DeploymentsHeading => app.deployments.focus && app.deployments_heading(),
        When::DeploymentsItem => app.deployments.focus && app.highlighted_deployment().is_some(),
        When::Paths => session.is_some_and(|s| s.session.paths.is_some()),
        When::Rename => tmux && (app.selected_terminal().is_some() || session.is_some()),
    }
}

/// True when each word of the query matches the key or the action.
fn matches(words: &[Vec<char>], key: &str, action: &str) -> bool {
    words.iter().all(|word| {
        !find(key, word, true).is_empty()
            || !find(action, word, false).is_empty()
            || renamed(word).any(|new| !find(action, &new, false).is_empty())
    })
}

/// The present words for an old name. The start of the name is sufficient, as
/// for each other word.
fn renamed(word: &[char]) -> impl Iterator<Item = Vec<char>> {
    let word: String = word.iter().copied().map(fold).collect();
    let word = word.strip_suffix('s').unwrap_or(&word).to_owned();
    let names = keymap::OLD_NAMES.iter();
    names
        .filter(move |(old, _)| word.len() >= OLD_NAME_START && old.starts_with(&word))
        .map(|(_, new)| new.chars().collect())
}

/// The character ranges of `text` that match `word`. A word of one
/// character matches only a full key of the key column, with the same
/// case, because `s` and `S` are different keys. A longer word matches
/// each part of the text, in upper or lower case.
fn find(text: &str, word: &[char], is_key: bool) -> Vec<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if let [single] = word {
        if !is_key {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut start = 0;
        for token in chars.split(|c| c.is_whitespace()) {
            if token == [*single] {
                found.push((start, start + 1));
            }
            start += token.len() + 1;
        }
        return found;
    }
    if word.is_empty() || word.len() > chars.len() {
        return Vec::new();
    }
    let folded: Vec<char> = chars.iter().copied().map(fold).collect();
    let word: Vec<char> = word.iter().copied().map(fold).collect();
    folded
        .windows(word.len())
        .enumerate()
        .filter(|(_, window)| *window == word.as_slice())
        .map(|(start, _)| (start, start + word.len()))
        .collect()
}

/// A character in lower case, for a search that ignores the case.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// The spans of a text. The parts that match a word get the search style.
fn mark(text: &str, words: &[Vec<char>], is_key: bool, style: Style) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let mut hit = vec![false; chars.len()];
    for word in words {
        let new = renamed(word).filter(|_| !is_key);
        for word in new.chain([word.clone()]) {
            for (start, end) in find(text, &word, is_key) {
                hit[start..end].fill(true);
            }
        }
    }
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut run_hit = false;
    for (&c, &h) in chars.iter().zip(&hit) {
        if h != run_hit && !run.is_empty() {
            spans.push(styled_run(std::mem::take(&mut run), run_hit, style));
        }
        run_hit = h;
        run.push(c);
    }
    if !run.is_empty() {
        spans.push(styled_run(run, run_hit, style));
    }
    spans
}

fn styled_run(run: String, hit: bool, style: Style) -> Span<'static> {
    if hit {
        Span::styled(run, style.patch(theme::search_hit()))
    } else {
        Span::styled(run, style)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ratatui::style::{Color, Modifier};

    use beadmux_core::BaseBranch;
    use crossterm::event::KeyCode;

    use super::*;
    use crate::tui::app::{Msg, update};
    use crate::tui::testutil::{
        extra_session, key, loaded, press, select, session, sessions, terminals,
    };

    fn chars(word: &str) -> Vec<char> {
        word.chars().collect()
    }

    /// The color of the key on the help row with the action.
    fn key_color(app: &App, query: &str, action: &str) -> Option<Color> {
        let help = build(app, query, true);
        let line = help.lines.iter().find(|l| l.to_string().contains(action))?;
        line.spans.first()?.style.fg
    }

    #[test]
    fn one_character_matches_only_a_full_key_with_the_same_case() {
        assert_eq!(find("s", &chars("s"), true), [(0, 1)]);
        assert!(find("S", &chars("s"), true).is_empty());
        assert!(find("space", &chars("s"), true).is_empty());
        assert!(find("Start", &chars("s"), false).is_empty());
        assert_eq!(find("j k  ↓ ↑", &chars("k"), true), [(2, 3)]);
        assert_eq!(find("j k  ↓ ↑", &chars("↑"), true), [(7, 8)]);
    }

    #[test]
    fn a_longer_word_matches_each_part_in_upper_or_lower_case() {
        assert_eq!(find("Start the agent", &chars("ST"), false), [(0, 2)]);
        assert_eq!(find("PgUp PgDn", &chars("pg"), true), [(0, 2), (5, 7)]);
        assert!(find("tab", &chars("tabs"), true).is_empty());
    }

    #[test]
    fn the_query_grays_out_the_rows_that_do_not_match() {
        let app = loaded(110, 30);
        let all = build(&app, "", true);
        assert_eq!(all.matches, None);
        assert_eq!(all.first_match, None);
        let found = build(&app, "worktree", true);
        assert_eq!(found.matches, Some(2), "T and D");
        assert_eq!(found.lines.len(), all.lines.len(), "the rows stay");
        let first = found.first_match.unwrap();
        assert!(
            found.lines[first]
                .to_string()
                .contains("the exited agent and its worktree")
        );
        assert_eq!(
            key_color(&app, "worktree", "a terminal in the project root"),
            Some(theme::ACCENT)
        );
        assert_eq!(
            key_color(&app, "worktree", "Remove the exited agent"),
            Some(theme::DIM),
            "a match that does nothing now"
        );
        assert_eq!(
            key_color(&app, "worktree", "Claim the bead"),
            Some(theme::FAINT)
        );
        assert_eq!(build(&app, "stop agent", true).matches, Some(2));
        assert_eq!(build(&app, "x", true).matches, Some(2), "Agents and Runs");
        assert_eq!(build(&app, "  ", true).matches, None, "spaces are no query");
        let none = build(&app, "zzz", true);
        assert_eq!((none.matches, none.first_match), (Some(0), None));
    }

    #[test]
    fn the_matched_text_has_the_search_style() {
        let app = loaded(110, 30);
        let help = build(&app, "TREE", true);
        let hits: Vec<String> = help
            .lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .filter(|s| s.style.add_modifier.contains(Modifier::UNDERLINED))
            .map(|s| s.content.to_string())
            .collect();
        assert!(!hits.is_empty());
        assert!(
            hits.iter().all(|h| h.eq_ignore_ascii_case("tree")),
            "{hits:?}"
        );
    }

    /// The row of `t`.
    const START: &str = "Start work on the bead";

    #[test]
    fn keys_that_do_nothing_now_are_gray() {
        let mut app = loaded(110, 30);
        let color = |app: &App, action: &str| key_color(app, "", action);
        select(&mut app, "bdtest-k2m.1");
        assert_eq!(color(&app, "Stop the agent"), Some(theme::DIM));
        assert_eq!(color(&app, "Resume the exited"), Some(theme::DIM));
        assert_eq!(color(&app, "Previous or next agent"), Some(theme::DIM));
        assert_eq!(color(&app, "Reopen a closed bead"), Some(theme::DIM));
        assert_eq!(color(&app, "Claim the bead"), Some(theme::ACCENT));
        assert_eq!(color(&app, START), Some(theme::ACCENT));
        assert_eq!(
            color(&app, "Next or previous agent"),
            Some(theme::ACCENT),
            "the agent on bdtest-hkd.1 waits"
        );

        select(&mut app, "bdtest-hkd.2");
        assert_eq!(color(&app, "Stop the agent"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Focus the agent"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Resume the exited"), Some(theme::DIM));

        let exited = extra_session("bdtest-k2m.1", AgentStatus::Exited { code: Some(0) }, 2);
        let sessions = vec![session("bdtest-hkd.2", AgentStatus::Running), exited];
        update(&mut app, Msg::Sessions(Arc::new(sessions)));
        select(&mut app, "bdtest-k2m.1");
        assert_eq!(color(&app, "Resume the exited"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Remove the exited agent"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Stop the agent"), Some(theme::DIM));
        assert_eq!(
            color(&app, "Next or previous agent"),
            Some(theme::DIM),
            "no agent waits"
        );
        // An exited agent without a worktree, for example a project session.
        let exited = session("bdtest-k2m.1", AgentStatus::Exited { code: Some(0) });
        update(&mut app, Msg::Sessions(Arc::new(vec![exited])));
        assert_eq!(color(&app, "Remove the exited agent"), Some(theme::ACCENT));

        press(&mut app, 'a');
        select(&mut app, "bdtest-a91");
        assert_eq!(color(&app, "Reopen a closed bead"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Claim the bead"), Some(theme::DIM));

        press(&mut app, 'g');
        assert!(app.title_selected());
        assert_eq!(color(&app, "Edit the bead"), Some(theme::DIM));
        assert_eq!(color(&app, "Collapse or expand a bead"), Some(theme::DIM));
        assert_eq!(color(&app, START), Some(theme::ACCENT));

        app.tmux = Err("tmux is not installed.".to_owned());
        assert_eq!(color(&app, START), Some(theme::DIM));
        assert_eq!(color(&app, "without a bead"), Some(theme::DIM));
        assert_eq!(color(&app, "Create a new bead"), Some(theme::ACCENT));
    }

    #[test]
    fn the_start_key_follows_the_picked_beads() {
        let mut app = loaded(110, 30);
        let color = |app: &App, action: &str| key_color(app, "", action);
        select(&mut app, "bdtest-k2m.1");
        assert_eq!(color(&app, START), Some(theme::ACCENT));

        // The picked bead has a live agent: `t` starts nothing.
        select(&mut app, "bdtest-hkd.2");
        press(&mut app, ' ');
        assert_eq!(color(&app, START), Some(theme::DIM));
        assert_eq!(
            color(&app, "on the bead in the project root"),
            Some(theme::ACCENT),
            "w applies to the selected row"
        );

        select(&mut app, "bdtest-k2m.1");
        press(&mut app, ' ');
        assert_eq!(color(&app, START), Some(theme::ACCENT));
        app.tmux = Err("tmux is not installed.".to_owned());
        assert_eq!(color(&app, START), Some(theme::DIM));
    }

    #[test]
    fn activity_gives_the_last_pane_key_its_color() {
        let color = |app: &App| key_color(app, "", "Go back to the last agent");
        let mut app = loaded(110, 30);
        press(&mut app, 'k');
        press(&mut app, 'k');
        assert!(app.activity_selected());
        press(&mut app, 'j');
        assert_eq!(color(&app), Some(theme::DIM), "a move by rows");
        press(&mut app, 'k');
        update(&mut app, key(KeyCode::Tab));
        assert_eq!(color(&app), Some(theme::DIM), "no other entry");
        press(&mut app, 'j');
        assert_eq!(color(&app), Some(theme::ACCENT));
    }

    #[test]
    fn terminal_keys_and_the_pull_request_key_follow_their_handlers() {
        let mut app = loaded(110, 30);
        let color = |app: &App, action: &str| key_color(app, "", action);
        update(&mut app, Msg::Terminals(terminals()));
        select(&mut app, "bdtest-hkd.1");
        assert_eq!(color(&app, "Focus the agent"), Some(theme::ACCENT));
        assert_eq!(
            color(&app, "Push the branch"),
            Some(theme::DIM),
            "no worktree"
        );

        select(&mut app, "bdtest-hkd.2");
        // The session row of the agent, then the first terminal row.
        press(&mut app, 'j');
        press(&mut app, 'j');
        assert!(app.selected_terminal().is_some());
        assert_eq!(color(&app, "Focus the agent"), Some(theme::ACCENT));
        assert_eq!(color(&app, "End the focus"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Attach full screen"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Stop the agent"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Change the panel view"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Start a terminal"), Some(theme::ACCENT));
        assert_eq!(color(&app, "Push the branch"), Some(theme::DIM));

        let mut list = (*sessions()).clone();
        list.push(extra_session("bdtest-hkd.2", AgentStatus::Idle, 2));
        update(&mut app, Msg::Sessions(Arc::new(list)));
        select(&mut app, "bdtest-hkd.2");
        press(&mut app, ']');
        assert_eq!(color(&app, "Push the branch"), Some(theme::ACCENT));
        app.tmux = Err("tmux is not installed.".to_owned());
        assert_eq!(color(&app, "Focus the agent"), Some(theme::DIM));
        assert_eq!(
            color(&app, "Push the branch"),
            Some(theme::ACCENT),
            "u needs no tmux"
        );

        // While the pull request job of the branch runs, `u` does nothing.
        press(&mut app, 'u');
        let main = BaseBranch {
            name: "main".to_owned(),
            local: true,
            remote: true,
        };
        let bases = Msg::PrBases {
            bead: "bdtest-hkd.2".into(),
            name: "bdm-bdtest-hkd_2-2".to_owned(),
            branch: "bead/bdtest-hkd.2-2".to_owned(),
            result: Ok(vec![main]),
        };
        update(&mut app, bases);
        update(&mut app, key(KeyCode::Enter));
        assert!(app.pushing("bead/bdtest-hkd.2-2"));
        assert_eq!(color(&app, "Push the branch"), Some(theme::DIM));
    }
}
