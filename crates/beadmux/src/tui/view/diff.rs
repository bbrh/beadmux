//! Draws the diff view of the right panel (ARCHITECTURE 8.19): one title
//! line with the file at the top of the view, then the diff lines.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::tui::app::{App, DiffStatus};
use crate::tui::diff::counts;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

pub fn render(app: &App, status: &DiffStatus<'_>, area: Rect, buf: &mut Buffer) {
    let body = Rect {
        y: area.y.saturating_add(1),
        height: area.height.saturating_sub(1),
        ..area
    };
    let mut title = vec![Span::styled("diff", theme::accent_bold())];
    let message = |text: &str, style: Style| {
        let line = DocLine::new(vec![Span::styled(text.to_owned(), style)]);
        text::wrap(&[line], usize::from(body.width))
    };
    let mut hidden = 0;
    let lines = match status {
        DiffStatus::NoHead => message(
            "The head commit of the branch is not known: the worktree has another branch or no commit.",
            theme::dim(),
        ),
        DiffStatus::Loading => message("Loading the diff…", theme::faint()),
        DiffStatus::Failed(error) => {
            message(&format!("Cannot load the diff: {error}"), theme::error())
        }
        DiffStatus::Ready(doc) if doc.files.is_empty() => message("No changes.", theme::dim()),
        DiffStatus::Ready(doc) => {
            let scroll = app.diff_scroll();
            if let Some(index) = doc.file_at(scroll)
                && let Some(file) = doc.files.get(index)
            {
                let sep = || Span::styled(" · ", theme::faint());
                title.push(sep());
                title.push(Span::styled(
                    format!("{}/{}", index + 1, doc.files.len()),
                    theme::dim(),
                ));
                title.push(sep());
                title.push(Span::raw(file.path.clone()));
                title.push(Span::raw("  "));
                title.extend(counts(file.added, file.removed, file.binary));
                if file.hidden > 0 {
                    title.push(sep());
                    title.push(Span::styled(
                        format!("hidden characters: {}", file.hidden),
                        theme::error(),
                    ));
                }
            }
            let height = usize::from(body.height);
            hidden = doc.total().saturating_sub(scroll + height);
            doc.lines(scroll, height)
        }
    };
    buf.set_line(
        area.x,
        area.y,
        &super::fit(Line::from(title), area.width),
        area.width,
    );
    for (y, line) in (body.y..body.bottom()).zip(&lines) {
        buf.set_line(body.x, y, line, body.width);
    }
    super::more(hidden, area, buf);
}
