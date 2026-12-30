//! Converts the `vt100` screen of a pane mirror to styled text
//! (ARCHITECTURE 8.7).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};

/// Returns one line for each row of the screen. Each cell gives one
/// character, and an empty cell gives a space, so a line has the width of
/// the screen. The second cell of a wide character gives nothing.
pub fn screen_text(screen: &vt100::Screen) -> Text<'static> {
    let (rows, cols) = screen.size();
    let mut lines = Vec::with_capacity(usize::from(rows.get()));
    for row in 0..rows.get() {
        let mut spans = Vec::new();
        let mut text = String::new();
        let mut style = None;
        for col in 0..cols.get() {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let cell_style = cell_style(cell);
            if style != Some(cell_style) {
                if let Some(style) = style {
                    spans.push(Span::styled(std::mem::take(&mut text), style));
                }
                style = Some(cell_style);
            }
            match cell.contents() {
                "" => text.push(' '),
                contents => text.push_str(contents),
            }
        }
        if let Some(style) = style {
            spans.push(Span::styled(text, style));
        }
        lines.push(Line::from(spans));
    }
    Text::from(lines)
}

fn cell_style(cell: &vt100::Cell) -> Style {
    let mut style = Style::default();
    if let Some(fg) = color(cell.fgcolor()) {
        style = style.fg(fg);
    }
    if let Some(bg) = color(cell.bgcolor()) {
        style = style.bg(bg);
    }
    for (on, modifier) in [
        (cell.bold(), Modifier::BOLD),
        (cell.dim(), Modifier::DIM),
        (cell.italic(), Modifier::ITALIC),
        (cell.underline(), Modifier::UNDERLINED),
        (cell.inverse(), Modifier::REVERSED),
    ] {
        if on {
            style = style.add_modifier(modifier);
        }
    }
    style
}

/// The ratatui color of a terminal color. The 16 basic colors get their
/// names, as from the ANSI conversion of a capture.
fn color(color: vt100::Color) -> Option<Color> {
    const BASIC: [Color; 16] = [
        Color::Black,
        Color::Red,
        Color::Green,
        Color::Yellow,
        Color::Blue,
        Color::Magenta,
        Color::Cyan,
        Color::Gray,
        Color::DarkGray,
        Color::LightRed,
        Color::LightGreen,
        Color::LightYellow,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightCyan,
        Color::White,
    ];
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(index) => Some(
            BASIC
                .get(usize::from(index))
                .copied()
                .unwrap_or(Color::Indexed(index)),
        ),
        vt100::Color::Rgb(r, g, b) => Some(Color::Rgb(r, g, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU16;
    use std::path::PathBuf;
    use std::time::Duration;

    use beadmux_core::runtime::{CaptureRequest, CursorStyle, PaneCursor, Runtime, RuntimeOptions};
    use beadmux_core::{AgentConfig, AgentRegistry, Config, LockProgram, Paths};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use crate::tui::exec::to_text;

    /// Draws a test screen after the first input line, then waits.
    const AGENT: &str = r#"#!/bin/sh
echo ready
IFS= read -r line
printf '\033[1;31mbold red\033[0m \033[32mgreen\033[0m \033[38;5;200mpink\033[0m\n'
printf '\033[48;2;10;20;30m rgb \033[0m \033[7minverse\033[0m \033[4munder\033[0m \033[3mit\033[0m\n'
printf '漢字 wide | é ok\n'
printf '\033[2mdim\033[0m \033[95mbright\033[0m\n'
printf '\033[8;5H\033[33mX at 8,5\033[0m\033[10;3H'
sleep 30
"#;

    /// Kills the tmux server of the test at the end.
    struct Server(String);

    impl Drop for Server {
        fn drop(&mut self) {
            let tmux = |args: &[&str]| {
                std::process::Command::new("tmux")
                    .args(["-L", &self.0])
                    .args(args)
                    .env_remove("TMUX")
                    .stderr(std::process::Stdio::null())
                    .output()
            };
            // tmux keeps its socket file after `kill-server`.
            let path = tmux(&["display-message", "-p", "#{socket_path}"])
                .ok()
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .map(|path| path.trim().to_owned())
                .filter(|path| !path.is_empty());
            let _ = tmux(&["kill-server"]);
            if let Some(path) = path {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Draws text into a buffer. The 16 basic colors get one form, because
    /// `38;5;1` and `31` show the same color.
    fn draw(text: &Text<'_>, width: u16, height: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        for (y, line) in (0..height).zip(&text.lines) {
            buf.set_line(0, y, line, width);
        }
        let basic = |color: Color| match color {
            Color::Indexed(index) if index < 16 => {
                super::color(vt100::Color::Idx(index)).unwrap_or(color)
            }
            other => other,
        };
        for cell in &mut buf.content {
            cell.fg = basic(cell.fg);
            cell.bg = basic(cell.bg);
        }
        buf
    }

    #[tokio::test]
    async fn a_mirror_frame_matches_a_capture_frame_of_the_same_pane() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        let root = base.join("project");
        let workspace = root.join(".beads");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let agent = base.join("agent.sh");
        beadmux_testutil::write_executable(&agent, AGENT);
        let mut config = Config::default();
        config.agents.insert(
            "claude".to_owned(),
            AgentConfig {
                command: Some(agent.display().to_string()),
                ..AgentConfig::default()
            },
        );
        let socket = format!("bdm-test-{}-screen", std::process::id());
        let _server = Server(socket.clone());
        let tmux = beadmux_tmux::Tmux::new(socket.clone()).with_config_file("/dev/null");
        let options = RuntimeOptions {
            tmux_socket: socket,
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            project_root: root,
            workspace,
            monitor_interval: Duration::from_secs(1),
            gh: base.join("no-gh"),
            lock_program: Some(LockProgram::Bubblewrap(beadmux_testutil::fake_bwrap(&base))),
        };
        let paths = Paths::new(base.join("config"), base.join("data"));
        let agents = AgentRegistry::builtin().expect("agents");
        let runtime = Runtime::open_with_tmux(paths, config, agents, options, tmux)
            .await
            .expect("open runtime");
        let (width, height) = (40, 12);
        let view = runtime
            .start_project_session((width, height), false)
            .await
            .expect("start");
        let name = view.session.name;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut mirror = loop {
            let captured = runtime.capture(&name, CaptureRequest::default()).await;
            if captured.is_ok_and(|text| text.contains("ready")) {
                break runtime.mirror_pane(&name).await.expect("mirror");
            }
            assert!(tokio::time::Instant::now() < deadline, "no start");
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        runtime.send_literal(&name, "go").await.expect("literal");
        runtime.send_keys(&name, &["Enter"]).await.expect("Enter");
        while !(mirror.screen().contents().contains("X at 8,5") && mirror.cursor().y == 9) {
            tokio::time::timeout_at(deadline, mirror.changed())
                .await
                .expect("the test screen in time")
                .expect("a change of the mirror");
        }
        let request = CaptureRequest {
            ansi: true,
            scrollback: 0,
        };
        let (raw, state) = runtime
            .capture_with_state(&name, request)
            .await
            .expect("capture");

        let mirrored = draw(&screen_text(mirror.screen()), width, height);
        let captured = draw(&to_text(&raw), width, height);
        for y in 0..height {
            for x in 0..width {
                assert_eq!(
                    mirrored[(x, y)],
                    captured[(x, y)],
                    "the cell at x {x}, y {y}\nmirror:\n{}\ncapture:\n{}",
                    mirror.screen().contents(),
                    beadmux_core::strip_ansi(&raw)
                );
            }
        }
        // tmux before 3.6 does not tell the style.
        let style = state.cursor.style.or(Some(CursorStyle::Default));
        assert_eq!(
            mirror.cursor(),
            PaneCursor {
                style,
                ..state.cursor
            }
        );
        assert_eq!((state.cursor.x, state.cursor.y), (2, 9));
        // The test screen has the styles that the comparison must see. Row
        // 1 is the echo of the input.
        let cell = |x, y| &mirrored[(x, y)];
        assert_eq!(cell(0, 2).fg, Color::Red);
        assert!(cell(0, 2).modifier.contains(Modifier::BOLD));
        assert_eq!(cell(15, 2).fg, Color::Indexed(200));
        assert_eq!(cell(1, 3).bg, Color::Rgb(10, 20, 30));
        assert!(cell(6, 3).modifier.contains(Modifier::REVERSED));
        assert_eq!(cell(0, 4).symbol(), "漢");
        assert_eq!(cell(2, 4).symbol(), "字");
        assert!(cell(0, 5).modifier.contains(Modifier::DIM));
        assert_eq!(cell(4, 5).fg, Color::LightMagenta);
        assert_eq!(cell(4, 7).fg, Color::Yellow);
    }

    fn screen(bytes: &[u8], rows: u16, cols: u16) -> vt100::Parser {
        let mut parser = vt100::Parser::new(
            NonZeroU16::new(rows).expect("rows"),
            NonZeroU16::new(cols).expect("cols"),
            0,
        );
        parser.process(bytes);
        parser
    }

    #[test]
    fn rows_keep_the_width_the_colors_and_the_wide_characters() {
        let parser = screen(
            "\x1b[1;31mred\x1b[0m 漢\r\n\x1b[48;5;200mx".as_bytes(),
            3,
            8,
        );
        let text = screen_text(parser.screen());
        assert_eq!(text.lines.len(), 3);
        assert_eq!(text.lines[0].to_string(), "red 漢  ");
        assert_eq!(text.lines[0].width(), 8);
        assert_eq!(
            text.lines[0].spans[0].style,
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        );
        assert_eq!(text.lines[1].spans[0].content, "x");
        assert_eq!(
            text.lines[1].spans[0].style,
            Style::default().bg(Color::Indexed(200))
        );
        assert_eq!(text.lines[2].to_string(), " ".repeat(8));
    }

    #[test]
    fn colors() {
        assert_eq!(color(vt100::Color::Default), None);
        assert_eq!(color(vt100::Color::Idx(7)), Some(Color::Gray));
        assert_eq!(color(vt100::Color::Idx(9)), Some(Color::LightRed));
        assert_eq!(color(vt100::Color::Idx(16)), Some(Color::Indexed(16)));
        assert_eq!(color(vt100::Color::Rgb(1, 2, 3)), Some(Color::Rgb(1, 2, 3)));
    }
}
