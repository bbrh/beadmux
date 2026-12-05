//! The Details view of a pull request row and of the title row of the pull
//! request section (ARCHITECTURE 8.16).

use beadmux_core::config::PrScope;
use beadmux_core::pr_list::{Checks, OpenPullRequest, ReviewDecision};
use ratatui::style::Style;
use ratatui::text::Span;

use super::app::{App, review_key};
use super::text::{self, DocLine};
use super::theme;

/// The width of the field names.
const NAME: usize = 9;

/// The name of the scope in the section title.
pub fn scope_label(scope: PrScope) -> &'static str {
    match scope {
        PrScope::Mine => "mine",
        PrScope::All => "all authors",
        PrScope::Off => "off",
    }
}

/// `2 open`, or `none open`.
pub fn open_count(count: usize) -> String {
    match count {
        0 => "none open".to_owned(),
        n => format!("{n} open"),
    }
}

/// The glyph and the style of the checks of a pull request.
pub fn checks_glyph(checks: Option<Checks>) -> (char, Style) {
    match checks {
        Some(Checks::Passing) => ('✓', Style::new().fg(theme::GREEN)),
        Some(Checks::Failing) => ('✕', Style::new().fg(theme::RED)),
        Some(Checks::Pending) => ('◌', Style::new().fg(theme::AMBER)),
        None => ('·', theme::faint()),
    }
}

fn field(name: &str, value: Vec<Span<'static>>) -> DocLine {
    let mut spans = vec![Span::styled(text::pad(name, NAME), theme::faint())];
    spans.extend(value);
    DocLine::new(spans).indented(NAME)
}

fn heading(out: &mut Vec<DocLine>, title: &str) {
    out.push(DocLine::blank());
    out.push(DocLine::new(vec![Span::styled(
        title.to_owned(),
        theme::heading(),
    )]));
}

fn line(text: &str, style: Style) -> DocLine {
    DocLine::new(vec![Span::styled(text.to_owned(), style)])
}

/// The document of one pull request.
pub fn pr_document(app: &App, pr: &OpenPullRequest) -> Vec<DocLine> {
    let mut out = vec![DocLine::new(vec![
        Span::styled(format!("#{}", pr.number), theme::accent_bold()),
        Span::raw(" "),
        Span::raw(pr.title.clone()),
    ])];
    let state = if pr.draft {
        Span::styled("draft", theme::dim())
    } else {
        Span::raw("open")
    };
    out.push(field("state", vec![state]));
    let review = match pr.review {
        Some(ReviewDecision::Approved) => Span::styled("approved", Style::new().fg(theme::GREEN)),
        Some(ReviewDecision::ChangesRequested) => {
            Span::styled("changes requested", Style::new().fg(theme::RED))
        }
        Some(ReviewDecision::ReviewRequired) => Span::raw("review required"),
        None => Span::styled("no review rule", theme::dim()),
    };
    out.push(field("review", vec![review]));
    let (glyph, style) = checks_glyph(pr.checks);
    let checks = match pr.checks {
        Some(Checks::Passing) => "passing",
        Some(Checks::Failing) => "failing",
        Some(Checks::Pending) => "pending",
        None => "none",
    };
    out.push(field(
        "checks",
        vec![Span::styled(format!("{glyph} {checks}"), style)],
    ));
    let author = if pr.author.is_empty() {
        "unknown"
    } else {
        &pr.author
    };
    out.push(field("author", vec![Span::raw(author.to_owned())]));
    let mut branch = vec![
        Span::styled(pr.head.clone(), theme::accent()),
        Span::styled(" → ", theme::faint()),
        Span::raw(pr.base.clone()),
    ];
    if pr.cross_repository {
        branch.push(Span::styled("  (fork)", theme::dim()));
    }
    out.push(field("branch", branch));
    if let Some(id) = app.prs.bead_of(pr.number) {
        let title = app
            .tree
            .as_ref()
            .and_then(|t| t.bead(id))
            .map(|b| b.title.clone())
            .unwrap_or_default();
        out.push(field(
            "bead",
            vec![
                Span::styled(id.to_string(), theme::dim()),
                Span::raw(format!("  {title}")),
            ],
        ));
    }
    out.push(field(
        "updated",
        vec![Span::styled(
            format!("{} ago", text::coarse_age(app.clock - pr.updated_at)),
            theme::dim(),
        )],
    ));
    out.push(field("url", vec![Span::raw(pr.url.clone())]));
    let reviews = app.sessions_of(&review_key(pr.number));
    let live = reviews.iter().filter(|view| view.is_live()).count();
    let reviews = match reviews.len() {
        0 => Span::styled("none. Press s to start a review agent.", theme::dim()),
        1 if live == 1 => Span::raw("1 agent, live"),
        1 => Span::raw("1 agent, exited"),
        n => Span::raw(format!("{n} agents, {live} live")),
    };
    out.push(field("reviews", vec![reviews]));
    out
}

/// The document of the title row: the scope, the count and the state of
/// the last load.
pub fn list_document(app: &App) -> Vec<DocLine> {
    let prs = &app.prs;
    let mut out = vec![DocLine::new(vec![Span::styled(
        "Pull requests",
        theme::accent_bold(),
    )])];
    let scope = match prs.scope {
        PrScope::Mine => "your open pull requests (gh pr list --author @me)",
        PrScope::All => "the open pull requests of all authors",
        PrScope::Off => "off",
    };
    out.push(field("shows", vec![Span::raw(scope)]));
    let count = match &prs.list {
        Some(list) => Span::raw(open_count(list.len())),
        None if prs.loading => Span::styled("loading…", theme::faint()),
        None => Span::styled("not loaded", theme::dim()),
    };
    out.push(field("count", vec![count]));
    let linked = prs
        .all()
        .iter()
        .filter(|pr| prs.bead_of(pr.number).is_some())
        .count();
    out.push(field(
        "beads",
        vec![Span::raw(format!(
            "{linked} with a bead, also as a row below the bead"
        ))],
    ));
    if let Some(error) = &prs.error {
        heading(&mut out, "Last error");
        out.push(line(error, theme::error()));
    }
    heading(&mut out, "Keys");
    for text in [
        "s t    start a review agent on the selected pull request",
        "M      show your pull requests or those of all authors",
        "h l    hide or show the rows of the section",
        "R      load the beads and the pull requests again",
    ] {
        out.push(line(text, theme::dim()));
    }
    out
}
