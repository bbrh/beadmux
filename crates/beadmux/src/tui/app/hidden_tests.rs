//! The hidden characters of untrusted text on the screen (ARCHITECTURE 9.2):
//! no view shows them, the diff view and the bead form tell them.

use beadmux_beads::Bead;
use beadmux_core::diff::split;
use beadmux_core::{NORMAL, SAMPLES};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;

use super::*;
use crate::tui::testutil::{beads, key, loaded, open_prs, press, select, type_text, with_prs};
use crate::tui::view;

const BEAD: &str = "bdtest-hkd.2";

/// The text of the screen, one line for each row, without the cells that a
/// wide character covers.
fn screen(app: &App) -> String {
    let mut buf = Buffer::empty(app.screen);
    view::draw(app, app.screen, &mut buf);
    let mut out = String::new();
    for row in buf.content.chunks(usize::from(app.screen.width)) {
        let mut covered = 0;
        for cell in row {
            if covered > 0 {
                covered -= 1;
                continue;
            }
            out.push_str(cell.symbol());
            covered = crate::tui::text::width(cell.symbol()).saturating_sub(1);
        }
        out.push('\n');
    }
    out
}

/// The app with `text` in the texts of the selected bead.
fn with_text(text: &str) -> App {
    let mut app = loaded(150, 40);
    let mut list = beads();
    let bead: &mut Bead = list.iter_mut().find(|b| b.id.as_str() == BEAD).unwrap();
    bead.title = format!("T1 {text}");
    bead.description = Some(format!("D1 {text}\n\n- D2 {text}\n\n```\nD3 {text}\n```"));
    bead.notes = Some(format!("N1 {text}"));
    bead.assignee = Some(format!("A1 {text}"));
    bead.labels = vec![format!("L1 {text}")];
    update(&mut app, Msg::BeadsLoaded(Ok(list)));
    select(&mut app, BEAD);
    app
}

/// Checks that the screen has `clean` after each mark, and none of the
/// `raw` characters.
fn check(app: &App, view: &str, marks: &[&str], raw: Option<char>, clean: &str) {
    let screen = screen(app);
    for mark in marks {
        let expected = format!("{mark} {clean}");
        assert!(
            screen.contains(&expected),
            "{view} {raw:?}: no {expected:?}\n{screen}"
        );
    }
    if let Some(raw) = raw {
        assert!(!screen.contains(raw), "{view} {raw:?}\n{screen}");
    }
}

/// Each view with bead text, a pull request and the status bar.
fn check_views(text: &str, raw: Option<char>, clean: &str) {
    let mut app = with_text(text);
    update(&mut app, key(KeyCode::Tab));
    let marks = ["T1", "D1", "D2", "D3", "N1", "A1", "L1"];
    check(&app, "details", &marks, raw, clean);
    press(&mut app, 't');
    assert!(app.overlay.is_some());
    check(&app, "start window", &["T1"], raw, clean);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'e');
    // The one-line fields of the right column scroll a long text.
    check(&app, "form", &["T1", "D1", "N1"], raw, clean);
    update(&mut app, key(KeyCode::Esc));
    update(&mut app, Msg::ActionFailed(format!("E1 {text}")));
    check(&app, "status bar", &["E1"], raw, clean);

    let mut app = with_prs(240, 40);
    let mut prs = open_prs();
    prs[0].title = format!("P1 {text}");
    let scope = beadmux_core::config::PrScope::Mine;
    update(
        &mut app,
        Msg::PullRequests {
            scope,
            result: Ok(prs),
        },
    );
    check(&app, "pull requests", &["P1"], raw, clean);
}

#[test]
fn no_view_shows_a_hidden_character() {
    for c in SAMPLES {
        // A line separator is a space.
        let separator = matches!(c, '\u{2028}' | '\u{2029}');
        let raw = if separator {
            format!("x{c}y")
        } else {
            // A joiner between two visible characters is a part of the text.
            format!("x{c} y{c}")
        };
        check_views(&raw, Some(c), "x y");
    }
}

#[test]
fn normal_text_stays_in_each_view() {
    check_views(NORMAL, None, NORMAL);
}

#[test]
fn a_copy_has_no_hidden_character() {
    let mut app = with_text("x\u{e0041}\u{200d} y");
    update(&mut app, key(KeyCode::Tab));
    let rows: Vec<String> = screen(&app).lines().map(str::to_owned).collect();
    let row = rows.iter().position(|row| row.contains("D1 x")).unwrap();
    let start = rows[row].split("D1 x").next().unwrap().chars().count();
    let mouse = |kind, column: usize| {
        Msg::Mouse(MouseEvent {
            kind,
            column: u16::try_from(column).unwrap(),
            row: u16::try_from(row).unwrap(),
            modifiers: KeyModifiers::NONE,
        })
    };
    let left = MouseButton::Left;
    update(&mut app, mouse(MouseEventKind::Down(left), start));
    update(&mut app, mouse(MouseEventKind::Drag(left), start + 5));
    let cmds = update(&mut app, mouse(MouseEventKind::Up(left), start + 5));
    let copied = cmds.iter().find_map(|cmd| match cmd {
        Cmd::Copy { text, .. } => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(copied, Some("D1 x y"));
}

fn edit_of(cmds: &[Cmd]) -> Option<beadmux_beads::BeadEdit> {
    cmds.iter().find_map(|cmd| match cmd {
        Cmd::Bead(BeadAction::Edit { edit, .. }) => Some((**edit).clone()),
        _ => None,
    })
}

#[test]
fn the_edit_form_tells_the_hidden_characters_and_a_save_keeps_them() {
    let notice = "Hidden characters, a save keeps them:";
    for c in SAMPLES {
        let text = format!("x{c}y");
        let mut app = with_text(&text);
        press(&mut app, 'e');
        let shown = screen(&app);
        let fields = "Title 1, Description 3, Notes 1, Assignee 1, Labels 1";
        assert!(
            shown.contains(&format!("{notice} {fields}")),
            "{c:?}\n{shown}"
        );
        let cmds = update(&mut app, key(KeyCode::Enter));
        assert_eq!(edit_of(&cmds), None, "{c:?}: a save without a change");

        press(&mut app, 'e');
        type_text(&mut app, "z");
        let edit = edit_of(&update(&mut app, key(KeyCode::Enter))).unwrap();
        let expected = beadmux_beads::BeadEdit {
            title: Some(format!("T1 {text}z")),
            ..beadmux_beads::BeadEdit::default()
        };
        assert_eq!(edit, expected, "{c:?}: the raw text stays");
    }
    let mut app = with_text(NORMAL);
    press(&mut app, 'e');
    assert!(!screen(&app).contains("Hidden characters"));
}

#[test]
fn the_diff_view_shows_each_hidden_character() {
    let diff = |text: &str| {
        let mut app = with_prs(150, 40);
        press(&mut app, 'g');
        while app.selected_pr().map(PrItem::number) != Some(7) {
            press(&mut app, 'j');
        }
        let patch = format!("diff --git a/a.rs b/a.rs\n@@ -1 +1 @@\n-old\n+{text}");
        update(
            &mut app,
            Msg::DiffLoaded {
                target: DiffTarget::Pr(7),
                head: format!("{:040x}", 7),
                result: Ok(split(&patch)),
            },
        );
        press(&mut app, 'd');
        screen(&app)
    };
    for c in SAMPLES {
        let shown = diff(&format!("is{c}ok"));
        let expected = format!("+is{}ok", c.escape_unicode());
        assert!(shown.contains(&expected), "{c:?}\n{shown}");
        assert!(shown.contains("hidden characters: 1"), "{c:?}\n{shown}");
        assert!(!shown.contains(c), "{c:?}\n{shown}");
    }
    let shown = diff(NORMAL);
    assert!(shown.contains(&format!("+{NORMAL}")), "{shown}");
    assert!(!shown.contains("hidden characters"), "{shown}");
}
