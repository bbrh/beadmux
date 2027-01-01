//! The Details view of a pull request row and of the title row of the pull
//! request section (ARCHITECTURE 8.16), and of a pull request that is not
//! in the list and has review agents (8.17).

use beadmux_core::config::PrScope;
use beadmux_core::pr_list::{Checks, OpenPullRequest, ReviewDecision};
use ratatui::style::Style;
use ratatui::text::Span;

use super::app::{App, DiffTarget, GonePr, review_key};
use super::diff::counts;
use super::text::{self, DocLine};
use super::theme;

/// The title of a pull request that is not in the list.
pub const NOT_LISTED: &str = "not in the list";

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
        Some(Checks::NonePassed) => ('–', theme::dim()),
        None => ('·', theme::faint()),
    }
}

/// The checks of a pull request with their glyph, and the style.
pub fn checks_text(checks: Option<Checks>) -> (String, Style) {
    let (glyph, style) = checks_glyph(checks);
    let text = match checks {
        Some(Checks::Passing) => "passing",
        Some(Checks::Failing) => "failing",
        Some(Checks::Pending) => "pending",
        Some(Checks::NonePassed) => "none passed, all skipped",
        None => "none",
    };
    (format!("{glyph} {text}"), style)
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
    let (checks, style) = checks_text(pr.checks);
    out.push(field("checks", vec![Span::styled(checks, style)]));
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
        out.push(bead_field(app, id.as_str()));
    }
    out.push(field(
        "updated",
        vec![Span::styled(
            format!("{} ago", text::coarse_age(app.clock - pr.updated_at)),
            theme::dim(),
        )],
    ));
    out.push(field("url", vec![Span::raw(pr.url.clone())]));
    out.push(reviews_field(app, pr.number));
    files(&mut out, app, pr.number);
    out
}

/// The Files section: the files of the diff of the pull request with the
/// lines that it adds and removes.
fn files(out: &mut Vec<DocLine>, app: &App, number: u64) {
    let entry = app.diff_entry(&DiffTarget::Pr(number));
    let files = match entry.and_then(|entry| entry.data.as_ref()) {
        None => {
            if entry.is_some_and(|entry| entry.loading) {
                out.push(DocLine::blank());
                out.push(line("Loading the files…", theme::faint()));
            }
            return;
        }
        Some(Err(error)) => {
            heading(out, "Files");
            out.push(line(
                &format!("Cannot load the diff: {error}"),
                theme::error(),
            ));
            return;
        }
        Some(Ok(files)) => files,
    };
    heading(out, &format!("Files ({})", files.len()));
    if files.is_empty() {
        out.push(line("No changes.", theme::dim()));
        return;
    }
    let texts: Vec<String> = files
        .iter()
        .map(|file| {
            let spans = counts(file.added, file.removed, file.binary);
            spans.iter().map(|span| span.content.as_ref()).collect()
        })
        .collect();
    let width = texts.iter().map(|t| text::width(t)).max().unwrap_or(0);
    for (file, shown) in files.iter().zip(&texts) {
        let mut spans = counts(file.added, file.removed, file.binary);
        let gap = width - text::width(shown) + 2;
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::raw(file.path.clone()));
        out.push(DocLine::new(spans).indented(width + 2));
    }
    out.push(DocLine::blank());
    out.push(line("Press d to show the diff.", theme::dim()));
}

/// The document of a pull request that is not in the list: the data of
/// its review session record and its review agents.
pub fn gone_document(app: &App, pr: GonePr<'_>) -> Vec<DocLine> {
    let mut out = vec![
        DocLine::new(vec![
            Span::styled(format!("#{}", pr.number), theme::accent_bold()),
            Span::raw(" "),
            Span::styled(NOT_LISTED, theme::dim()),
        ]),
        field(
            "state",
            vec![Span::styled(
                "not in the list: closed, or not in the scope of the list",
                theme::dim(),
            )],
        ),
    ];
    if !pr.bead.is_empty() {
        out.push(bead_field(app, pr.bead));
    }
    out.push(field("url", vec![Span::raw(pr.url.to_owned())]));
    out.push(reviews_field(app, pr.number));
    out.push(DocLine::blank());
    out.push(line(
        "The row stays until the review sessions are gone. D removes an exited review agent and its worktree.",
        theme::dim(),
    ));
    out
}

/// The bead of a pull request: the id and the title.
fn bead_field(app: &App, id: &str) -> DocLine {
    let title = app
        .tree
        .as_ref()
        .and_then(|t| t.bead(&id.into()))
        .map(|b| b.title.clone())
        .unwrap_or_default();
    field(
        "bead",
        vec![
            Span::styled(id.to_owned(), theme::dim()),
            Span::raw(format!("  {title}")),
        ],
    )
}

/// The review agents of the pull request `number`: the count and the live
/// count.
fn reviews_field(app: &App, number: u64) -> DocLine {
    let reviews = app.sessions_of(&review_key(number));
    let live = reviews.iter().filter(|view| view.is_live()).count();
    let reviews = match reviews.len() {
        0 => Span::styled("none. Press t to start a review agent.", theme::dim()),
        1 if live == 1 => Span::raw("1 agent, live"),
        1 => Span::raw("1 agent, exited"),
        n => Span::raw(format!("{n} agents, {live} live")),
    };
    field("reviews", vec![reviews])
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
    let gone = app.gone_prs().len();
    if gone > 0 {
        let text = match gone {
            1 => "1 pull request with review agents is not in the list".to_owned(),
            n => format!("{n} pull requests with review agents are not in the list"),
        };
        out.push(field("reviews", vec![Span::raw(text)]));
    }
    if let Some(error) = &prs.error {
        heading(&mut out, "Last error");
        out.push(line(error, theme::error()));
    }
    if let Some(reason) = &prs.unavailable {
        heading(&mut out, "Not available");
        out.push(line(reason, theme::dim()));
    }
    heading(&mut out, "Keys");
    for text in [
        "s t    start a review agent on the selected pull request",
        "d      show the diff of the selected pull request",
        "M      show your pull requests or those of all authors",
        "h l    hide or show the rows of the section",
        "R      load the beads and the pull requests again",
    ] {
        out.push(line(text, theme::dim()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::testutil;
    use super::*;

    #[test]
    fn the_details_tell_that_no_check_passed() {
        let app = testutil::with_prs(110, 24);
        let mut pr = testutil::open_prs().remove(0);
        let mut text = |checks| {
            pr.checks = checks;
            let lines = pr_document(&app, &pr);
            let spans = lines.iter().flat_map(|line| &line.spans);
            spans.map(|span| span.content.as_ref()).collect::<String>()
        };
        assert!(text(Some(Checks::NonePassed)).contains("– none passed, all skipped"));
        assert!(text(Some(Checks::Passing)).contains("✓ passing"));
    }
}
