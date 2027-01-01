//! The Details view document of one bead, or of the project section.
//! `update` uses it to limit the scroll, and the view draws it.

use beadmux_beads::{Bead, BeadId, BeadStatus, BeadTree, DepKind};
use chrono::{DateTime, Utc};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::promotion;

use super::app::{App, LoadedDetail, PROJECT_ID, PrItem};
use super::mark::AgentMark;
use super::runs;
use super::text::{self, DocLine};
use super::{markdown, pr_details, summary, theme};

/// The wrapped lines of the Details view of the selected row: a pull
/// request, the title row of the pull request section, or the row of
/// [`App::selected_id`].
pub fn selected_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let document = if app.pr_title_selected() {
        pr_details::list_document(app)
    } else if let Some(pr) = app.selected_pr() {
        match pr {
            PrItem::Open(pr) => pr_details::pr_document(app, pr),
            PrItem::Gone(gone) => pr_details::gone_document(app, gone),
        }
    } else if let Some(id) = app.selected_id() {
        return lines(app, id, width);
    } else {
        Vec::new()
    };
    text::wrap(&document, usize::from(width))
}

/// The wrapped lines of the Details view. The project section shows the
/// project summary.
pub fn lines(app: &App, id: &BeadId, width: u16) -> Vec<Line<'static>> {
    let document = if *id == PROJECT_ID {
        summary::document(app)
    } else {
        document(app, id)
    };
    text::wrap(&document, usize::from(width))
}

/// One linked bead in the dependency lists.
struct Link {
    label: &'static str,
    id: BeadId,
    title: String,
    status: Option<BeadStatus>,
    priority: Option<u8>,
    blocked: bool,
}

fn document(app: &App, id: &BeadId) -> Vec<DocLine> {
    let Some(tree) = &app.tree else {
        return Vec::new();
    };
    let Some(bead) = tree.bead(id) else {
        return Vec::new();
    };
    let entry = app.details.get(id);
    let loaded: Option<&LoadedDetail> = entry
        .and_then(|e| e.data.as_ref())
        .and_then(|d| d.as_ref().ok())
        .map(AsRef::as_ref);
    let mut out = Vec::new();
    meta(&mut out, bead, loaded, tree);
    promotion(&mut out, app, bead, tree);
    out.extend(runs::bead_section(app, id));
    if let Some(Some(Err(error))) = entry.map(|e| e.data.as_ref()) {
        out.push(DocLine::new(vec![Span::styled(
            format!("Cannot load the details: {error}"),
            theme::error(),
        )]));
    }
    let detail = loaded.map(|l| &l.detail);
    let sections = [
        (
            "Description",
            detail.map_or(&bead.description, |d| &d.description),
        ),
        ("Design", detail.map_or(&bead.design, |d| &d.design)),
        (
            "Acceptance criteria",
            detail.map_or(&bead.acceptance_criteria, |d| &d.acceptance_criteria),
        ),
        ("Notes", detail.map_or(&bead.notes, |d| &d.notes)),
    ];
    for (title, body) in sections {
        let Some(body) = body.as_deref().filter(|b| !b.trim().is_empty()) else {
            continue;
        };
        heading(&mut out, title);
        out.extend(markdown::render(body, 0));
    }
    let (deps, dependents) = links(bead, loaded, tree);
    if !deps.is_empty() {
        heading(&mut out, "Dependencies");
        out.extend(deps.iter().map(link_line));
    }
    if !dependents.is_empty() {
        heading(&mut out, "Dependents");
        out.extend(dependents.iter().map(link_line));
    }
    comments(&mut out, bead, entry.is_some_and(|e| e.loading), loaded);
    out
}

fn meta(
    out: &mut Vec<DocLine>,
    bead: &Bead,
    loaded: Option<&LoadedDetail>,
    tree: &BeadTree<AgentMark>,
) {
    let detail = loaded.map(|l| &l.detail);
    let status = detail.map_or(bead.status, |d| d.status);
    let blocked = tree.is_blocked(&bead.id);
    let priority = detail.map_or(bead.priority, |d| d.priority);
    let issue_type = detail.map_or(bead.issue_type.as_str(), |d| d.issue_type.as_str());
    let assignee = detail.map_or(bead.assignee.as_deref(), |d| d.assignee.as_deref());
    let (glyph, style) = theme::bead_status(status, blocked);
    let sep = || Span::styled(" · ", theme::faint());
    out.push(DocLine::new(vec![
        Span::styled(bead.id.to_string(), theme::accent_bold()),
        sep(),
        Span::raw(issue_type.to_owned()),
        sep(),
        Span::styled(
            format!("{glyph} {}", theme::bead_status_label(status, blocked)),
            style,
        ),
        sep(),
        Span::styled(format!("P{priority}"), theme::priority(priority)),
        sep(),
        match assignee {
            Some(a) => Span::raw(a.to_owned()),
            None => Span::styled("unassigned", theme::dim()),
        },
    ]));
    let labels = detail.map_or(&bead.labels, |d| &d.labels);
    if !labels.is_empty() {
        out.push(field("labels", vec![Span::raw(labels.join(", "))]));
    }
    if let Some(parent) = tree.parent(&bead.id) {
        let title = tree
            .bead(parent)
            .map(|b| b.title.clone())
            .unwrap_or_default();
        out.push(field(
            "parent",
            vec![
                Span::styled(parent.to_string(), theme::dim()),
                Span::raw(format!("  {title}")),
            ],
        ));
    }
    let mut times = vec![
        Span::styled("created ", theme::faint()),
        Span::styled(time(bead.created_at), theme::dim()),
        Span::styled("  updated ", theme::faint()),
        Span::styled(
            time(detail.map_or(bead.updated_at, |d| d.updated_at)),
            theme::dim(),
        ),
    ];
    if let Some(closed) = detail.map_or(bead.closed_at, |d| d.closed_at) {
        times.push(Span::styled("  closed ", theme::faint()));
        times.push(Span::styled(time(closed), theme::dim()));
    }
    out.push(DocLine::new(times));
    let reason = detail.map_or(&bead.close_reason, |d| &d.close_reason);
    if let Some(reason) = reason.as_deref().filter(|r| !r.is_empty()) {
        out.push(field("reason", vec![Span::raw(reason.to_owned())]));
    }
}

/// The last stage and the feature branch, when the bead or an ancestor has
/// them.
fn promotion(out: &mut Vec<DocLine>, app: &App, bead: &Bead, tree: &BeadTree<AgentMark>) {
    let ancestors = tree.ancestors(&bead.id);
    let chain = std::iter::once(bead).chain(ancestors.into_iter().filter_map(|id| tree.bead(id)));
    for row in promotion::rows(&app.project.promote, chain) {
        let style = if row.error {
            theme::error()
        } else {
            Style::new()
        };
        let mut value = vec![Span::styled(row.text, style)];
        if let Some(from) = row.from {
            value.push(Span::styled(format!("  from {from}"), theme::dim()));
        }
        // `finish at` is longer than the other labels.
        value.insert(0, Span::raw(if row.label.len() > 7 { " " } else { "" }));
        out.push(field(row.label, value));
    }
}

fn field(name: &str, mut value: Vec<Span<'static>>) -> DocLine {
    let mut spans = vec![Span::styled(text::pad(name, 8), theme::faint())];
    spans.append(&mut value);
    DocLine::new(spans).indented(8)
}

fn heading(out: &mut Vec<DocLine>, title: &str) {
    out.push(DocLine::blank());
    out.push(DocLine::new(vec![Span::styled(
        title.to_owned(),
        theme::heading(),
    )]));
}

fn time(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M").to_string()
}

fn links(
    bead: &Bead,
    loaded: Option<&LoadedDetail>,
    tree: &BeadTree<AgentMark>,
) -> (Vec<Link>, Vec<Link>) {
    let from_tree = |label, id: &BeadId| {
        let other = tree.bead(id);
        Link {
            label,
            id: id.clone(),
            title: other.map(|b| b.title.clone()).unwrap_or_default(),
            status: other.map(|b| b.status),
            priority: other.map(|b| b.priority),
            blocked: tree.is_blocked(id),
        }
    };
    let mut deps: Vec<Link> = match loaded {
        Some(l) => l
            .detail
            .dependencies
            .iter()
            .filter(|d| d.kind != DepKind::ParentChild)
            .map(|d| Link {
                label: dep_label(d.kind),
                id: d.id.clone(),
                title: d.title.clone(),
                status: Some(d.status),
                priority: Some(d.priority),
                blocked: tree.is_blocked(&d.id),
            })
            .collect(),
        None => Vec::new(),
    };
    for dep in bead
        .deps()
        .iter()
        .filter(|d| d.issue_id == bead.id && d.kind != DepKind::ParentChild)
    {
        if !deps.iter().any(|l| l.id == dep.depends_on_id) {
            deps.push(from_tree(dep_label(dep.kind), &dep.depends_on_id));
        }
    }
    let mut dependents: Vec<Link> = match loaded {
        Some(l) => l
            .detail
            .dependents
            .iter()
            .filter(|d| d.kind != DepKind::ParentChild)
            .map(|d| Link {
                label: dependent_label(d.kind),
                id: d.id.clone(),
                title: d.title.clone(),
                status: Some(d.status),
                priority: Some(d.priority),
                blocked: tree.is_blocked(&d.id),
            })
            .collect(),
        None => Vec::new(),
    };
    for other in tree.beads() {
        for dep in other.deps() {
            let points_here = dep.depends_on_id == bead.id && dep.issue_id == other.id;
            if points_here
                && dep.kind != DepKind::ParentChild
                && !dependents.iter().any(|l| l.id == other.id)
            {
                dependents.push(from_tree(dependent_label(dep.kind), &other.id));
            }
        }
    }
    (deps, dependents)
}

fn dep_label(kind: DepKind) -> &'static str {
    match kind {
        DepKind::Blocks => "blocked by",
        DepKind::ParentChild => "parent",
        DepKind::Related => "related",
        DepKind::DiscoveredFrom => "found in",
        DepKind::Tracks => "tracks",
        DepKind::Other => "other",
    }
}

fn dependent_label(kind: DepKind) -> &'static str {
    match kind {
        DepKind::Blocks => "blocks",
        DepKind::ParentChild => "child",
        DepKind::Related => "related",
        DepKind::DiscoveredFrom => "found",
        DepKind::Tracks => "tracked by",
        DepKind::Other => "other",
    }
}

fn link_line(link: &Link) -> DocLine {
    let (glyph, style) = match link.status {
        Some(status) => theme::bead_status(status, link.blocked),
        None => ('·', theme::dim()),
    };
    let mut spans = vec![
        Span::styled(text::pad(link.label, 11), theme::dim()),
        Span::styled(format!("{glyph} "), style),
    ];
    if let Some(p) = link.priority {
        spans.push(Span::styled(format!("P{p} "), theme::priority(p)));
    }
    spans.push(Span::styled(link.id.to_string(), theme::dim()));
    if !link.title.is_empty() {
        spans.push(Span::raw(format!("  {}", link.title)));
    }
    DocLine::new(spans).indented(13)
}

fn comments(out: &mut Vec<DocLine>, bead: &Bead, loading: bool, loaded: Option<&LoadedDetail>) {
    let count = loaded.map_or(bead.comment_count, |l| l.detail.comment_count);
    let Some(loaded) = loaded else {
        if loading {
            out.push(DocLine::blank());
            out.push(DocLine::new(vec![Span::styled(
                "Loading the dependencies and comments…",
                theme::faint(),
            )]));
        } else if count > 0 {
            heading(out, &format!("Comments ({count})"));
        }
        return;
    };
    match &loaded.comments {
        Err(error) => {
            heading(out, "Comments");
            out.push(DocLine::new(vec![Span::styled(
                format!("Cannot load the comments: {error}"),
                theme::error(),
            )]));
        }
        Ok(list) if list.is_empty() => {}
        Ok(list) => {
            heading(out, &format!("Comments ({})", list.len()));
            for (i, comment) in list.iter().enumerate() {
                if i > 0 {
                    out.push(DocLine::blank());
                }
                let author = if comment.author.is_empty() {
                    "unknown"
                } else {
                    &comment.author
                };
                out.push(DocLine::new(vec![
                    Span::styled(author.to_owned(), Style::new().add_modifier(Modifier::BOLD)),
                    Span::styled(format!(" · {}", time(comment.created_at)), theme::dim()),
                ]));
                out.extend(markdown::render(&comment.text, 2));
            }
        }
    }
}
