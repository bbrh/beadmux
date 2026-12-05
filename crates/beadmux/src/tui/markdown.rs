//! Renders bead markdown to styled document lines.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::text::{DocLine, width};
use super::theme;

/// Renders markdown. `base` is the indent of each line.
pub fn render(source: &str, base: usize) -> Vec<DocLine> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut r = Renderer::new(base);
    for event in Parser::new_ext(source, options) {
        r.event(event);
    }
    r.finish()
}

struct Item {
    bullet: String,
    used: bool,
}

struct Renderer {
    out: Vec<DocLine>,
    line: Vec<Span<'static>>,
    base: usize,
    styles: Vec<Style>,
    lists: Vec<Option<u64>>,
    items: Vec<Item>,
    quote: usize,
    code: bool,
    links: Vec<String>,
    cell: usize,
}

impl Renderer {
    fn new(base: usize) -> Self {
        Self {
            out: Vec::new(),
            line: Vec::new(),
            base,
            styles: vec![Style::new()],
            lists: Vec::new(),
            items: Vec::new(),
            quote: 0,
            code: false,
            links: Vec::new(),
            cell: 0,
        }
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push_style(&mut self, f: impl FnOnce(Style) -> Style) {
        let style = f(self.style());
        self.styles.push(style);
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    fn text(&mut self, text: &str, style: Style) {
        self.line.push(Span::styled(text.to_owned(), style));
    }

    /// Ends the current line. An empty line is kept only when `force` is set.
    fn flush(&mut self, force: bool) {
        if self.line.is_empty() && !force {
            return;
        }
        let mut spans = Vec::new();
        let mut indent = self.base;
        if self.base > 0 {
            spans.push(Span::raw(" ".repeat(self.base)));
        }
        for _ in 0..self.quote {
            spans.push(Span::styled("▎ ", theme::dim()));
            indent += 2;
        }
        let depth = self.items.len();
        for (i, item) in self.items.iter_mut().enumerate() {
            let w = width(&item.bullet);
            if i + 1 == depth && !item.used {
                spans.push(Span::styled(item.bullet.clone(), theme::accent()));
                item.used = true;
            } else {
                spans.push(Span::raw(" ".repeat(w)));
            }
            indent += w;
        }
        spans.append(&mut self.line);
        self.out.push(DocLine::new(spans).indented(indent));
    }

    /// Adds one empty line between two blocks.
    fn gap(&mut self) {
        self.flush(false);
        if self.items.is_empty() && self.out.last().is_some_and(|l| !l.is_blank()) {
            self.out.push(DocLine::blank());
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if self.code {
                    let mut lines = text.split('\n').peekable();
                    while let Some(line) = lines.next() {
                        if lines.peek().is_none() && line.is_empty() {
                            break;
                        }
                        self.text(&line.replace('\t', "    "), theme::code());
                        self.flush(true);
                    }
                } else {
                    let style = self.style();
                    self.text(&text, style);
                }
            }
            Event::Code(code) => self.text(&code, theme::code()),
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.text(&math, theme::code());
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                for (i, part) in html.split('\n').enumerate() {
                    if i > 0 {
                        self.flush(false);
                    }
                    self.text(part, theme::dim());
                }
            }
            Event::SoftBreak => {
                let style = self.style();
                self.text(" ", style);
            }
            Event::HardBreak => self.flush(true),
            Event::Rule => {
                self.gap();
                self.text(&"─".repeat(24), theme::faint());
                self.flush(false);
            }
            Event::TaskListMarker(done) => {
                let mark = if done { "[x] " } else { "[ ] " };
                self.text(mark, theme::accent());
            }
            Event::FootnoteReference(name) => self.text(&format!("[^{name}]"), theme::dim()),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.flush(false),
            Tag::Heading { level, .. } => {
                self.gap();
                let style = match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => theme::heading(),
                    _ => Style::new().add_modifier(Modifier::BOLD),
                };
                self.styles.push(style);
            }
            Tag::BlockQuote(_) => {
                self.gap();
                self.quote += 1;
                self.push_style(|s| s.add_modifier(Modifier::ITALIC));
            }
            Tag::CodeBlock(kind) => {
                self.gap();
                if let CodeBlockKind::Fenced(lang) = kind
                    && !lang.is_empty()
                {
                    self.text(&lang, theme::faint());
                    self.flush(false);
                }
                self.code = true;
            }
            Tag::List(start) => {
                if self.items.is_empty() {
                    self.gap();
                } else {
                    self.flush(false);
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush(false);
                let bullet = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let bullet = format!("{n}. ");
                        *n += 1;
                        bullet
                    }
                    _ => "• ".to_owned(),
                };
                self.items.push(Item {
                    bullet,
                    used: false,
                });
            }
            Tag::Emphasis => self.push_style(|s| s.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(|s| s.add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.links.push(dest_url.into_string());
                self.push_style(|s| s.add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { dest_url, .. } => {
                self.links.push(dest_url.into_string());
                self.text("[image: ", theme::dim());
                self.push_style(|_| theme::dim());
            }
            Tag::Table(_) => self.gap(),
            Tag::TableHead => self.push_style(|s| s.add_modifier(Modifier::BOLD)),
            Tag::TableRow => self.cell = 0,
            Tag::TableCell => {
                if self.cell > 0 {
                    self.text(" │ ", theme::faint());
                }
                self.cell += 1;
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush(false);
                if self.items.is_empty() {
                    self.gap();
                }
            }
            TagEnd::Heading(_) => {
                self.pop_style();
                self.flush(false);
            }
            TagEnd::BlockQuote(_) => {
                self.pop_style();
                self.flush(false);
                self.quote = self.quote.saturating_sub(1);
                self.gap();
            }
            TagEnd::CodeBlock => {
                self.code = false;
                self.flush(false);
                self.gap();
            }
            TagEnd::List(_) => {
                self.flush(false);
                self.lists.pop();
                if self.items.is_empty() {
                    self.gap();
                }
            }
            TagEnd::Item => {
                self.flush(false);
                self.items.pop();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.pop_style(),
            TagEnd::Link => {
                self.pop_style();
                let url = self.links.pop().unwrap_or_default();
                let text: String = self.line.iter().map(|s| s.content.as_ref()).collect();
                if !url.is_empty() && !text.ends_with(&url) {
                    self.text(&format!(" ({url})"), theme::faint());
                }
            }
            TagEnd::Image => {
                self.pop_style();
                self.links.pop();
                self.text("]", theme::dim());
            }
            TagEnd::TableHead => {
                self.pop_style();
                self.flush(false);
            }
            TagEnd::TableRow => self.flush(false),
            TagEnd::Table => self.gap(),
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<DocLine> {
        self.flush(false);
        while self.out.last().is_some_and(DocLine::is_blank) {
            self.out.pop();
        }
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::text::wrap;

    fn plain(source: &str) -> Vec<String> {
        wrap(&render(source, 0), 40)
            .iter()
            .map(|l| l.to_string())
            .collect()
    }

    #[test]
    fn renders_blocks_and_lists() {
        let md = "# Title\n\nSome *markdown* with `code`.\n\n- one\n- two\n  1. nested\n\n```rust\nlet x = 1;\n```\n\n> quoted\n\n[link](https://x.y)";
        assert_eq!(
            plain(md),
            [
                "Title",
                "Some markdown with code.",
                "",
                "• one",
                "• two",
                "  1. nested",
                "",
                "rust",
                "let x = 1;",
                "",
                "▎ quoted",
                "",
                "link (https://x.y)",
            ]
        );
    }

    #[test]
    fn renders_task_lists_and_tables() {
        let md = "- [x] done\n- [ ] open\n\n| a | b |\n|---|---|\n| 1 | 2 |";
        assert_eq!(
            plain(md),
            ["• [x] done", "• [ ] open", "", "a │ b", "1 │ 2"]
        );
    }

    #[test]
    fn plain_text_keeps_soft_breaks_as_spaces() {
        assert_eq!(plain("one\ntwo"), ["one two"]);
    }
}
