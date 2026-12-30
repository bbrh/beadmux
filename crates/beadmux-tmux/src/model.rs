use std::fmt;
use std::path::PathBuf;

/// The user option that holds the bead id.
pub const OPTION_BEAD: &str = "@bdm_bead";
/// The user option that holds the canonical path of the workspace.
pub const OPTION_PROJECT: &str = "@bdm_project";
/// The user option that holds the agent definition id.
pub const OPTION_AGENT: &str = "@bdm_agent";
/// The user option that marks a terminal: a shell session for the user
/// in the tmux server of `bdm`. The value is the hash of the workspace path,
/// so it never contains [`FIELD_SEPARATOR`].
pub const OPTION_TERMINAL: &str = "@bdm_terminal";
/// The user option that holds the directory where the program of the
/// session started.
pub const OPTION_WORKDIR: &str = "@bdm_workdir";
/// The user option that holds the custom name of a terminal: the name that
/// the operator gave it. An empty value is no custom name.
pub const OPTION_CUSTOM_NAME: &str = "@bdm_custom_name";

/// Returns the session name for a bead: `bdm-` and the bead id.
///
/// Each character that is not an ASCII letter, a digit, `-` or `_` becomes
/// `_`. tmux changes `.` and `:` itself and expands `#` in names, so the
/// result is a name that tmux keeps unchanged. Two bead ids that differ only
/// in these characters give the same name. The user option `@bdm_bead` keeps
/// the real id.
pub fn session_name_for(bead_id: &str) -> String {
    let mut name = String::with_capacity(bead_id.len() + 4);
    name.push_str("bdm-");
    name.extend(
        bead_id
            .chars()
            .map(|c| if is_name_char(c) { c } else { '_' }),
    );
    name
}

/// Returns true if this crate accepts the session name.
///
/// A valid name is not empty and has only ASCII letters, digits, `-` and `_`.
pub fn is_valid_session_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(is_name_char)
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// The data for a new detached session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    /// The session name. See [`is_valid_session_name`].
    pub name: String,
    /// The start directory. It must exist.
    pub cwd: PathBuf,
    /// The initial window width in columns.
    pub width: u16,
    /// The initial window height in lines.
    pub height: u16,
    /// Environment variables for the program (`-e K=V`).
    pub env: Vec<(String, String)>,
    /// The program and its arguments. tmux runs it without a shell.
    pub argv: Vec<String>,
    /// User options for the session, for example [`OPTION_BEAD`]. Each key
    /// starts with `@`.
    pub user_options: Vec<(String, String)>,
}

/// The data for a new detached shell session: the default shell of tmux,
/// for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewShell {
    /// The session name. See [`is_valid_session_name`].
    pub name: String,
    /// The start directory. It must exist.
    pub cwd: PathBuf,
    /// The initial window width in columns.
    pub width: u16,
    /// The initial window height in lines.
    pub height: u16,
    /// User options for the session, for example [`OPTION_TERMINAL`]. Each
    /// key starts with `@`.
    pub user_options: Vec<(String, String)>,
}

/// One pane from `list-panes -a`.
///
/// tmux lists the panes in session order, then window order, then pane
/// order. The first pane of a session is the pane of the agent, unless the
/// user made more windows or panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneInfo {
    pub session_name: String,
    /// The unique pane id, for example `%3`.
    pub pane_id: String,
    /// The value of [`OPTION_BEAD`].
    pub bead: Option<String>,
    /// The value of [`OPTION_PROJECT`].
    pub project: Option<String>,
    /// The value of [`OPTION_AGENT`].
    pub agent: Option<String>,
    /// True when the program in the pane has exited.
    pub pane_dead: bool,
    /// The exit status of the program, when it exited normally.
    pub dead_status: Option<i32>,
    /// The signal that stopped the program, when a signal stopped it.
    /// tmux 3.8 gives the name, for example `int`. Other versions can give a
    /// number or an upper-case name.
    pub dead_signal: Option<String>,
    /// True when one or more clients are attached to the session. A
    /// control mode client does not count.
    pub attached: bool,
    pub pane_pid: Option<u32>,
    pub width: u16,
    pub height: u16,
    /// The pane title that the program in the pane set, for example with
    /// the escape sequence OSC 2. `None` when the title is empty or is the
    /// default title of tmux: the host name. The text comes from the
    /// program, so it is not trusted.
    pub title: Option<String>,
    /// The value of [`OPTION_TERMINAL`].
    pub terminal: Option<String>,
    /// The start time of the session, in seconds since the Unix epoch.
    pub created: Option<i64>,
    /// The value of [`OPTION_WORKDIR`].
    pub workdir: Option<String>,
    /// The name of the program in the foreground of the pane, for example
    /// `zsh` or `node`. The text comes from the program, so it is not
    /// trusted.
    pub command: Option<String>,
    /// The value of [`OPTION_CUSTOM_NAME`]. A program in the pane can
    /// change it, so it is not trusted.
    pub custom_name: Option<String>,
    /// The time of the last output in the window of the pane, in seconds
    /// since the Unix epoch.
    pub activity: Option<i64>,
}

/// The separator of the fields in a tmux format. tmux 3.2 and 3.3 print a
/// tab as `_`, and tmux 3.4 prints other control characters as octal
/// escapes. Thus the separator is printable. A git branch name cannot
/// contain `~`.
pub const FIELD_SEPARATOR: &str = "|~|";

/// The `list-panes` format, with [`FIELD_SEPARATOR`] between the fields. The
/// user options come last: [`OPTION_PROJECT`] takes the remainder of the
/// line, so a path with the separator does not break the parser. The first
/// field marks a pane line, because the same tmux call lists the clients
/// ([`LIST_CLIENTS_FORMAT`]).
pub(crate) const LIST_PANES_FORMAT: &str = concat!(
    "pane|~|#{session_name}|~|#{pane_id}|~|#{pane_dead}|~|#{pane_dead_status}|~|",
    "#{pane_dead_signal}|~|#{session_attached}|~|#{pane_pid}|~|",
    "#{pane_width}|~|#{pane_height}|~|#{@bdm_bead}|~|#{@bdm_agent}|~|#{@bdm_project}",
);

const LIST_PANES_FIELDS: usize = 13;

/// The `list-clients` format: a marker, the control mode flag and the
/// session of the client.
pub(crate) const LIST_CLIENTS_FORMAT: &str = "client|~|#{client_control_mode}|~|#{session_name}";

/// The second `list-panes` format: a marker, the pane id, the host name and
/// the pane title. The title takes the remainder of the line, so a title
/// with the separator does not break the parser. tmux 3.8 refuses a title
/// with a control character, so a title cannot end the line.
pub(crate) const LIST_TITLES_FORMAT: &str = "title|~|#{pane_id}|~|#{host}|~|#{pane_title}";

/// The third `list-panes` format: a marker, the pane id, the terminal mark,
/// the start time of the session and the directory option. The directory
/// takes the remainder of the line, so a path with the separator does not
/// break the parser.
pub(crate) const LIST_DATA_FORMAT: &str = concat!(
    "data|~|#{pane_id}|~|#{@bdm_terminal}|~|#{session_created}|~|",
    "#{@bdm_workdir}",
);

/// The fourth `list-panes` format: a marker, the pane id and the name of
/// the program in the foreground of the pane. The name takes the remainder
/// of the line.
pub(crate) const LIST_COMMANDS_FORMAT: &str = "command|~|#{pane_id}|~|#{pane_current_command}";

/// The fifth `list-panes` format: a marker, the pane id and the value of
/// [`OPTION_CUSTOM_NAME`]. The name takes the remainder of the line.
pub(crate) const LIST_CUSTOM_NAMES_FORMAT: &str = "custom|~|#{pane_id}|~|#{@bdm_custom_name}";

/// The sixth `list-panes` format: a marker, the pane id and the time of the
/// last output in the window.
pub(crate) const LIST_ACTIVITY_FORMAT: &str = "activity|~|#{pane_id}|~|#{window_activity}";

/// The data of a pane from one line in [`LIST_DATA_FORMAT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PaneData<'a> {
    pub pane_id: &'a str,
    pub terminal: Option<&'a str>,
    pub created: Option<i64>,
    pub workdir: Option<&'a str>,
}

/// Parses one line of `list-panes` output in [`LIST_DATA_FORMAT`].
pub(crate) fn parse_data_line<'a>(line: &'a str) -> Option<PaneData<'a>> {
    let rest = line.strip_prefix("data")?.strip_prefix(FIELD_SEPARATOR)?;
    let mut fields = rest.splitn(4, FIELD_SEPARATOR);
    let (pane_id, terminal, created, workdir) = (
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
    );
    if !pane_id.starts_with('%') {
        return None;
    }
    let text = |value: &'a str| (!value.is_empty()).then_some(value);
    Some(PaneData {
        pane_id,
        terminal: text(terminal),
        created: created.parse().ok(),
        workdir: text(workdir),
    })
}

/// Parses one line of `list-panes` output in [`LIST_COMMANDS_FORMAT`].
/// Returns the pane id and the program name for [`PaneInfo::command`].
pub(crate) fn parse_command_line(line: &str) -> Option<(&str, Option<&str>)> {
    parse_tail_line(line, "command")
}

/// Parses one line of `list-panes` output in [`LIST_CUSTOM_NAMES_FORMAT`].
/// Returns the pane id and the name for [`PaneInfo::custom_name`].
pub(crate) fn parse_custom_name_line(line: &str) -> Option<(&str, Option<&str>)> {
    parse_tail_line(line, "custom")
}

/// Parses one line of `list-panes` output in [`LIST_ACTIVITY_FORMAT`].
/// Returns the pane id and the time for [`PaneInfo::activity`].
pub(crate) fn parse_activity_line(line: &str) -> Option<(&str, Option<i64>)> {
    let (pane_id, time) = parse_tail_line(line, "activity")?;
    Some((pane_id, time.and_then(|time| time.parse().ok())))
}

/// Parses a line with `marker`, the pane id and a value that takes the
/// remainder of the line. An empty value gives `None`.
fn parse_tail_line<'a>(line: &'a str, marker: &str) -> Option<(&'a str, Option<&'a str>)> {
    let rest = line.strip_prefix(marker)?.strip_prefix(FIELD_SEPARATOR)?;
    let (pane_id, value) = rest.split_once(FIELD_SEPARATOR)?;
    pane_id
        .starts_with('%')
        .then_some((pane_id, (!value.is_empty()).then_some(value)))
}

/// Parses one line of `list-panes` output in [`LIST_TITLES_FORMAT`].
/// Returns the pane id and the title for [`PaneInfo::title`].
pub(crate) fn parse_title_line(line: &str) -> Option<(&str, Option<&str>)> {
    let rest = line.strip_prefix("title")?.strip_prefix(FIELD_SEPARATOR)?;
    let (pane_id, rest) = rest.split_once(FIELD_SEPARATOR)?;
    let (host, title) = rest.split_once(FIELD_SEPARATOR)?;
    if !pane_id.starts_with('%') {
        return None;
    }
    let short = host.split('.').next().unwrap_or(host);
    let default = |name: &str| !name.is_empty() && title.eq_ignore_ascii_case(name);
    let unset = title.is_empty() || default(host) || default(short);
    Some((pane_id, (!unset).then_some(title)))
}

/// Parses one line of `list-clients` output in [`LIST_CLIENTS_FORMAT`].
/// Returns the session of a client that is not a control mode client.
pub(crate) fn parse_client_line(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("client")?.strip_prefix(FIELD_SEPARATOR)?;
    let (control, session) = rest.split_once(FIELD_SEPARATOR)?;
    (control == "0" && !session.is_empty()).then_some(session)
}

/// Parses one line of `list-panes` output in [`LIST_PANES_FORMAT`].
/// [`PaneInfo::attached`] counts all clients, the control mode clients
/// included.
pub(crate) fn parse_pane_line(line: &str) -> Option<PaneInfo> {
    let fields: Vec<&str> = line.splitn(LIST_PANES_FIELDS, FIELD_SEPARATOR).collect();
    let [
        "pane",
        session_name,
        pane_id,
        dead,
        status,
        signal,
        attached,
        pid,
        width,
        height,
        bead,
        agent,
        project,
    ] = fields.as_slice()
    else {
        return None;
    };
    if session_name.is_empty() {
        return None;
    }
    let text = |value: &str| (!value.is_empty()).then(|| value.to_owned());
    Some(PaneInfo {
        session_name: (*session_name).to_owned(),
        pane_id: (*pane_id).to_owned(),
        bead: text(bead),
        project: text(project),
        agent: text(agent),
        pane_dead: *dead == "1",
        dead_status: status.parse().ok(),
        dead_signal: text(signal),
        attached: attached.parse::<u32>().is_ok_and(|count| count > 0),
        pane_pid: pid.parse().ok().filter(|pid| *pid > 0),
        width: width.parse().unwrap_or(0),
        height: height.parse().unwrap_or(0),
        title: None,
        terminal: None,
        created: None,
        workdir: None,
        command: None,
        custom_name: None,
        activity: None,
    })
}

/// Options for `capture-pane`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureOpts {
    /// Keep the escape sequences for colors and text attributes (`-e`).
    pub escapes: bool,
    /// Join wrapped lines and keep trailing spaces (`-J`).
    pub join_wrapped: bool,
    /// Keep trailing spaces at the end of each line (`-N`).
    pub trailing_spaces: bool,
    /// The first line (`-S`). 0 is the first visible line. A negative value
    /// is a line in the scrollback.
    pub start: Option<i32>,
    /// The last line (`-E`).
    pub end: Option<i32>,
}

/// The shape and the blinking of a cursor (DECSCUSR).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CursorStyle {
    /// The style that the user set in the terminal.
    #[default]
    Default,
    BlinkingBlock,
    SteadyBlock,
    BlinkingUnderline,
    SteadyUnderline,
    BlinkingBar,
    SteadyBar,
}

/// The cursor of a pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaneCursor {
    /// The column, from 0.
    pub x: u16,
    /// The row in the visible part of the pane, from 0.
    pub y: u16,
    /// False when the program in the pane hides the cursor.
    pub visible: bool,
    /// `None` when tmux does not tell the style (before tmux 3.6).
    pub style: Option<CursorStyle>,
}

/// The mouse modes that the program in a pane turned on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaneMouse {
    /// The tracking mode: 1000 (buttons), 1002 (buttons and drags) or 1003
    /// (all moves). `None` when the program does not read the mouse.
    pub tracking: Option<u16>,
    /// The SGR encoding (mode 1006).
    pub sgr: bool,
}

impl PaneMouse {
    /// True when the program reads the mouse in the SGR encoding. All
    /// tracking modes report the wheel, so an SGR wheel sequence in the
    /// input of the pane is a wheel event for the program.
    pub fn reads_sgr(self) -> bool {
        self.tracking.is_some() && self.sgr
    }
}

/// The mouse modes from the tmux flags of the modes 1000, 1002 and 1003,
/// and of the SGR encoding. tmux keeps one tracking mode at a time.
fn parse_mouse(standard: &str, button: &str, all: &str, sgr: &str) -> PaneMouse {
    let tracking = [(all, 1003), (button, 1002), (standard, 1000)]
        .into_iter()
        .find_map(|(flag, mode)| (flag == "1").then_some(mode));
    PaneMouse {
        tracking,
        sgr: sgr == "1",
    }
}

/// The cursor style from the tmux formats `cursor_shape` and
/// `cursor_blinking`. They are empty before tmux 3.6.
fn parse_cursor_style(shape: &str, blinking: &str) -> Option<CursorStyle> {
    match (shape, blinking == "1") {
        ("default", _) => Some(CursorStyle::Default),
        ("block", true) => Some(CursorStyle::BlinkingBlock),
        ("block", false) => Some(CursorStyle::SteadyBlock),
        ("underline", true) => Some(CursorStyle::BlinkingUnderline),
        ("underline", false) => Some(CursorStyle::SteadyUnderline),
        ("bar", true) => Some(CursorStyle::BlinkingBar),
        ("bar", false) => Some(CursorStyle::SteadyBar),
        _ => None,
    }
}

/// The state of a pane at a capture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaneState {
    pub cursor: PaneCursor,
    /// The program in the pane uses the alternate screen. Such a pane has
    /// no history: the program keeps its own scroll position.
    pub alternate: bool,
    /// The number of history lines above the visible part of the pane.
    pub history: u32,
    pub mouse: PaneMouse,
}

/// The `display-message` format for [`PaneState`].
pub(crate) const STATE_FORMAT: &str = concat!(
    "#{cursor_x} #{cursor_y} #{cursor_flag} #{alternate_on} #{history_size} ",
    "#{mouse_standard_flag} #{mouse_button_flag} #{mouse_all_flag} #{mouse_sgr_flag} ",
    "#{cursor_shape} #{cursor_blinking}",
);

/// Parses the expanded [`STATE_FORMAT`].
pub(crate) fn parse_state(line: &str) -> Option<PaneState> {
    // An unknown format in an old tmux expands to an empty field.
    let fields: Vec<&str> = line.trim_end_matches(['\r', '\n']).split(' ').collect();
    let [
        x,
        y,
        visible,
        alternate,
        history,
        standard,
        button,
        all,
        sgr,
        shape,
        blinking,
    ] = fields.as_slice()
    else {
        return None;
    };
    Some(PaneState {
        cursor: PaneCursor {
            x: x.parse().ok()?,
            y: y.parse().ok()?,
            visible: *visible == "1",
            style: parse_cursor_style(shape, blinking),
        },
        alternate: *alternate == "1",
        history: history.parse().ok()?,
        mouse: parse_mouse(standard, button, all, sgr),
    })
}

/// The terminal state of a pane, for a copy of its screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenState {
    /// The unique pane id, for example `%3`.
    pub pane_id: String,
    pub width: u16,
    pub height: u16,
    pub cursor: PaneCursor,
    /// The program in the pane uses the alternate screen.
    pub alternate: bool,
    /// The first and the last row of the scroll region, from 0.
    pub scroll_region: (u16, u16),
    /// The origin mode (DECOM).
    pub origin: bool,
    /// The program in the pane has exited.
    pub dead: bool,
    pub mouse: PaneMouse,
}

/// The `display-message` format for [`ScreenState`]. The session name comes
/// first: `display-message` expands an empty format for a missing target.
pub(crate) const SCREEN_FORMAT: &str = concat!(
    "#{session_name}|~|#{pane_id}|~|#{pane_width}|~|#{pane_height}|~|",
    "#{cursor_x}|~|#{cursor_y}|~|#{cursor_flag}|~|#{alternate_on}|~|",
    "#{scroll_region_upper}|~|#{scroll_region_lower}|~|#{origin_flag}|~|#{pane_dead}|~|",
    "#{mouse_standard_flag}|~|#{mouse_button_flag}|~|#{mouse_all_flag}|~|#{mouse_sgr_flag}|~|",
    "#{cursor_shape}|~|#{cursor_blinking}",
);

/// Parses the expanded [`SCREEN_FORMAT`] of the session `name`.
pub(crate) fn parse_screen_state(line: &str, name: &str) -> Option<ScreenState> {
    let fields: Vec<&str> = line.trim_end().split(FIELD_SEPARATOR).collect();
    let [
        session,
        pane_id,
        width,
        height,
        x,
        y,
        visible,
        alternate,
        upper,
        lower,
        origin,
        dead,
        standard,
        button,
        all,
        sgr,
        shape,
        blinking,
    ] = fields.as_slice()
    else {
        return None;
    };
    if *session != name || !pane_id.starts_with('%') {
        return None;
    }
    let flag = |value: &str| value == "1";
    Some(ScreenState {
        pane_id: (*pane_id).to_owned(),
        width: width.parse().ok().filter(|w| *w > 0)?,
        height: height.parse().ok().filter(|h| *h > 0)?,
        cursor: PaneCursor {
            x: x.parse().ok()?,
            y: y.parse().ok()?,
            visible: flag(visible),
            style: parse_cursor_style(shape, blinking),
        },
        alternate: flag(alternate),
        scroll_region: (upper.parse().ok()?, lower.parse().ok()?),
        origin: flag(origin),
        dead: flag(dead),
        mouse: parse_mouse(standard, button, all, sgr),
    })
}

/// A tmux version from `tmux -V`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxVersion {
    pub major: u32,
    pub minor: u32,
    /// The text after the minor number, for example `a` in `3.3a`.
    pub suffix: String,
    /// True for a development build, for example `next-3.5`.
    pub development: bool,
    /// The version text without the `tmux ` prefix.
    pub raw: String,
}

impl TmuxVersion {
    /// Parses the output of `tmux -V`, for example `tmux 3.3a` or
    /// `tmux next-3.5`.
    pub fn parse(output: &str) -> Option<Self> {
        let raw = output.trim();
        let raw = raw.strip_prefix("tmux").unwrap_or(raw).trim();
        let start = raw.find(|c: char| c.is_ascii_digit())?;
        let prefix = &raw[..start];
        let rest = &raw[start..];
        let (major, rest) = split_number(rest)?;
        let rest = rest.strip_prefix('.')?;
        let (minor, suffix) = split_number(rest)?;
        Some(Self {
            major,
            minor,
            suffix: suffix.to_owned(),
            development: prefix.starts_with("next"),
            raw: raw.to_owned(),
        })
    }

    /// Returns true if this version is `major.minor` or later.
    pub fn at_least(&self, major: u32, minor: u32) -> bool {
        (self.major, self.minor) >= (major, minor)
    }
}

impl fmt::Display for TmuxVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

fn split_number(text: &str) -> Option<(u32, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let number = text[..end].parse().ok()?;
    Some((number, &text[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_names() {
        assert_eq!(session_name_for("bdtest-hkd.2"), "bdm-bdtest-hkd_2");
        assert_eq!(session_name_for("a:b.c"), "bdm-a_b_c");
        assert_eq!(session_name_for("x #{y} $z/é\t"), "bdm-x___y___z___");
        assert_eq!(session_name_for("my_proj-abc"), "bdm-my_proj-abc");
        assert_eq!(session_name_for(""), "bdm-");
        for id in ["bdtest-hkd.2", "a:b", "x #{y}", ""] {
            assert!(is_valid_session_name(&session_name_for(id)));
        }
        assert!(!is_valid_session_name(""));
        assert!(!is_valid_session_name("a.b"));
        assert!(!is_valid_session_name("=a"));
    }

    #[test]
    fn parse_states() {
        assert_eq!(
            parse_state("3 7 1 0 120 0 0 0 0  \n"),
            Some(PaneState {
                cursor: PaneCursor {
                    x: 3,
                    y: 7,
                    visible: true,
                    style: None,
                },
                alternate: false,
                history: 120,
                mouse: PaneMouse::default(),
            })
        );
        let state = parse_state("0 0 0 1 0 0 1 0 1 bar 0").expect("state");
        assert_eq!(
            state,
            PaneState {
                cursor: PaneCursor {
                    x: 0,
                    y: 0,
                    visible: false,
                    style: Some(CursorStyle::SteadyBar),
                },
                alternate: true,
                history: 0,
                mouse: PaneMouse {
                    tracking: Some(1002),
                    sgr: true
                },
            }
        );
        assert!(state.mouse.reads_sgr());
        let old = parse_state("1 2 1 1 0 1 0  1  ").expect("an empty flag");
        assert_eq!(old.mouse.tracking, Some(1000));
        let x10 = parse_state("1 2 1 1 0 1 0 0 0  ").expect("state");
        assert!(!x10.mouse.reads_sgr(), "no SGR encoding");
        let off = parse_state("1 2 1 1 0 0 0 0 1  ").expect("state");
        assert!(!off.mouse.reads_sgr(), "no tracking mode");
        for line in [
            "",
            "1 2 1 0 0 0 0 0 0",
            "a 2 1 0 0 0 0 0 0  ",
            "1 2 1 0 4 0 0 0 0   5",
            "-1 2 1 0 0 0 0 0 0  ",
            "1 2 1 0 -3 0 0 0 0  ",
        ] {
            assert_eq!(parse_state(line), None, "{line:?}");
        }
    }

    #[test]
    fn parse_versions() {
        let v = TmuxVersion::parse("tmux 3.8\n").expect("3.8");
        assert_eq!(
            (v.major, v.minor, v.suffix.as_str(), v.development),
            (3, 8, "", false)
        );
        assert_eq!(v.to_string(), "3.8");

        let v = TmuxVersion::parse("tmux 3.3a").expect("3.3a");
        assert_eq!((v.major, v.minor, v.suffix.as_str()), (3, 3, "a"));

        let v = TmuxVersion::parse("tmux next-3.5").expect("next-3.5");
        assert_eq!((v.major, v.minor, v.development), (3, 5, true));

        let v = TmuxVersion::parse("tmux 3.4-rc2").expect("3.4-rc2");
        assert_eq!((v.major, v.minor, v.suffix.as_str()), (3, 4, "-rc2"));

        let v = TmuxVersion::parse("tmux 10.12").expect("10.12");
        assert!(v.at_least(3, 2));
        assert!(v.at_least(10, 12));
        assert!(!v.at_least(10, 13));

        assert!(
            !TmuxVersion::parse("tmux 2.9a")
                .expect("2.9a")
                .at_least(3, 0)
        );
        assert!(TmuxVersion::parse("tmux master").is_none());
        assert!(TmuxVersion::parse("").is_none());
        assert!(TmuxVersion::parse("tmux 3").is_none());
    }

    #[test]
    fn list_panes_format_has_one_separator_between_the_fields() {
        let count = LIST_PANES_FORMAT.matches(FIELD_SEPARATOR).count();
        assert_eq!(count, LIST_PANES_FIELDS - 1);
        assert!(!LIST_PANES_FORMAT.contains('\t'));
        assert_eq!(SCREEN_FORMAT.matches(FIELD_SEPARATOR).count(), 17);
        assert_eq!(STATE_FORMAT.matches(' ').count(), 10);
        assert_eq!(LIST_TITLES_FORMAT.matches(FIELD_SEPARATOR).count(), 3);
        assert_eq!(LIST_DATA_FORMAT.matches(FIELD_SEPARATOR).count(), 4);
        assert_eq!(LIST_COMMANDS_FORMAT.matches(FIELD_SEPARATOR).count(), 2);
        assert_eq!(LIST_CUSTOM_NAMES_FORMAT.matches(FIELD_SEPARATOR).count(), 2);
        assert_eq!(LIST_ACTIVITY_FORMAT.matches(FIELD_SEPARATOR).count(), 2);
    }

    #[test]
    fn parse_activity_lines() {
        let parse = parse_activity_line;
        assert_eq!(
            parse("activity|~|%3|~|1764842400"),
            Some(("%3", Some(1_764_842_400)))
        );
        assert_eq!(parse("activity|~|%3|~|"), Some(("%3", None)));
        assert_eq!(parse("custom|~|%3|~|1"), None);
    }

    #[test]
    fn parse_full_pane_line() {
        let line = "pane|~|bdm-a_1|~|%3|~|1|~|3|~||~|2|~|4242|~|100|~|30|~|a.1|~|claude|~|/work/my|~|project";
        let pane = parse_pane_line(line).expect("pane");
        assert_eq!(
            pane,
            PaneInfo {
                session_name: "bdm-a_1".into(),
                pane_id: "%3".into(),
                bead: Some("a.1".into()),
                project: Some("/work/my|~|project".into()),
                agent: Some("claude".into()),
                pane_dead: true,
                dead_status: Some(3),
                dead_signal: None,
                attached: true,
                pane_pid: Some(4242),
                width: 100,
                height: 30,
                title: None,
                terminal: None,
                created: None,
                workdir: None,
                command: None,
                custom_name: None,
                activity: None,
            }
        );
    }

    #[test]
    fn parse_data_and_command_lines() {
        let line = "data|~|%3|~|0123456789abcdef|~|1764842400|~|/work/a|~|b";
        assert_eq!(
            parse_data_line(line),
            Some(PaneData {
                pane_id: "%3",
                terminal: Some("0123456789abcdef"),
                created: Some(1_764_842_400),
                workdir: Some("/work/a|~|b"),
            })
        );
        let agent = parse_data_line("data|~|%4|~||~|x|~|").expect("data");
        assert_eq!(
            (agent.terminal, agent.created, agent.workdir),
            (None, None, None)
        );
        for line in [
            "",
            "data|~|%3|~|t|~|1",
            "data|~|3|~|t|~|1|~|/w",
            "pane|~|%3|~|t|~|1|~|/w",
        ] {
            assert_eq!(parse_data_line(line), None, "{line}");
        }
        let parse = |line| parse_command_line(line);
        assert_eq!(parse("command|~|%3|~|node"), Some(("%3", Some("node"))));
        assert_eq!(parse("command|~|%3|~|a|~|b"), Some(("%3", Some("a|~|b"))));
        assert_eq!(parse("command|~|%3|~|"), Some(("%3", None)));
        assert_eq!(parse("command|~|3|~|node"), None);
        assert_eq!(parse("title|~|%3|~|node"), None);
        let parse = |line| parse_custom_name_line(line);
        assert_eq!(
            parse("custom|~|%3|~|Web |~| app"),
            Some(("%3", Some("Web |~| app")))
        );
        assert_eq!(parse("custom|~|%3|~|"), Some(("%3", None)));
        assert_eq!(parse("command|~|%3|~|node"), None);
    }

    #[test]
    fn parse_title_lines() {
        let parse = |line| parse_title_line(line);
        assert_eq!(
            parse("title|~|%3|~|mac.local|~|✳ Open beads cleanup"),
            Some(("%3", Some("✳ Open beads cleanup")))
        );
        // The title takes the remainder of the line.
        assert_eq!(
            parse("title|~|%3|~|mac.local|~|a|~|b|~|"),
            Some(("%3", Some("a|~|b|~|")))
        );
        // tmux gives a new pane the host name as its title.
        for line in [
            "title|~|%3|~|mac.local|~|mac.local",
            "title|~|%3|~|mac.local|~|MAC",
            "title|~|%3|~|mac.local|~|",
        ] {
            assert_eq!(parse(line), Some(("%3", None)), "{line}");
        }
        assert_eq!(parse("title|~|%3|~||~|x"), Some(("%3", Some("x"))));
        for line in [
            "",
            "title|~|%3",
            "title|~|%3|~|mac",
            "title|~|3|~|mac|~|x",
            "pane|~|%3|~|mac|~|x",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    #[test]
    fn parse_pane_line_without_user_options() {
        let pane = parse_pane_line("pane|~|other|~|%0|~|0|~||~||~|0|~|99|~|80|~|24|~||~||~|")
            .expect("pane");
        assert_eq!(pane.session_name, "other");
        assert_eq!((pane.bead, pane.project, pane.agent), (None, None, None));
        assert!(!pane.pane_dead);
        assert_eq!((pane.dead_status, pane.dead_signal), (None, None));
        assert!(!pane.attached);
        assert_eq!(pane.pane_pid, Some(99));
    }

    #[test]
    fn parse_pane_line_with_signal_and_bad_numbers() {
        let pane =
            parse_pane_line("pane|~|s|~|%1|~|1|~||~|int|~|x|~||~|w|~|h|~|b|~||~|").expect("pane");
        assert_eq!(pane.dead_signal.as_deref(), Some("int"));
        assert!(!pane.attached);
        assert_eq!(pane.pane_pid, None);
        assert_eq!((pane.width, pane.height), (0, 0));
    }

    #[test]
    fn parse_pane_line_rejects_short_lines() {
        assert!(parse_pane_line("").is_none());
        assert!(parse_pane_line("pane|~|s|~|%1|~|1").is_none());
        assert!(parse_pane_line("pane|~||~|%0|~|0|~||~||~|0|~|99|~|80|~|24|~||~||~|").is_none());
        let client = "client|~|0|~|s|~|%1|~|1|~||~||~|0|~|99|~|80|~|24|~||~||~|";
        assert!(parse_pane_line(client).is_none());
    }

    #[test]
    fn parse_client_lines() {
        assert_eq!(parse_client_line("client|~|0|~|bdm-a_1"), Some("bdm-a_1"));
        assert_eq!(parse_client_line("client|~|0|~|a|~|b"), Some("a|~|b"));
        assert_eq!(parse_client_line("client|~|1|~|bdm-a_1"), None);
        assert_eq!(parse_client_line("client|~|0|~|"), None);
        assert_eq!(parse_client_line("pane|~|0|~|x"), None);
    }

    #[test]
    fn cursor_styles_come_from_the_shape_and_the_blinking() {
        use CursorStyle::{BlinkingBar, BlinkingUnderline, Default, SteadyBlock, SteadyUnderline};
        for (shape, blinking, style) in [
            ("default", "0", Some(Default)),
            ("default", "1", Some(Default)),
            ("block", "0", Some(SteadyBlock)),
            ("underline", "0", Some(SteadyUnderline)),
            ("underline", "1", Some(BlinkingUnderline)),
            ("bar", "1", Some(BlinkingBar)),
            ("", "", None),
        ] {
            assert_eq!(parse_cursor_style(shape, blinking), style, "{shape:?}");
        }
        // tmux 3.5a: the formats of the style are empty.
        let old = "s|~|%4|~|80|~|24|~|3|~|7|~|1|~|0|~|0|~|23|~|0|~|0|~|0|~|0|~|1|~|1|~||~|";
        let state = parse_screen_state(old, "s").expect("state");
        assert_eq!(state.cursor.style, None);
    }

    #[test]
    fn parse_screen_states() {
        let line =
            "bdm-x|~|%4|~|80|~|24|~|3|~|7|~|1|~|0|~|0|~|23|~|0|~|0|~|0|~|0|~|1|~|1|~|block|~|1\n";
        let state = parse_screen_state(line, "bdm-x").expect("state");
        assert_eq!(
            state,
            ScreenState {
                pane_id: "%4".into(),
                width: 80,
                height: 24,
                cursor: PaneCursor {
                    x: 3,
                    y: 7,
                    visible: true,
                    style: Some(CursorStyle::BlinkingBlock),
                },
                alternate: false,
                scroll_region: (0, 23),
                origin: false,
                dead: false,
                mouse: PaneMouse {
                    tracking: Some(1003),
                    sgr: true
                },
            }
        );
        assert!(
            parse_screen_state(line, "bdm-y").is_none(),
            "another session"
        );
        let empty = "|~|".repeat(15);
        assert!(parse_screen_state(&empty, "").is_none());
        let zero = "s|~|%1|~|0|~|24|~|0|~|0|~|1|~|0|~|0|~|23|~|0|~|0|~|0|~|0|~|0|~|0";
        assert!(parse_screen_state(zero, "s").is_none(), "a zero width");
    }
}
