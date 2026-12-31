use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::control::ControlClient;
use crate::error::{TmuxError, classify};
use crate::escape;
use crate::model::{
    CaptureOpts, FIELD_SEPARATOR, LIST_ACTIVITY_FORMAT, LIST_CLIENTS_FORMAT, LIST_COMMANDS_FORMAT,
    LIST_CUSTOM_NAMES_FORMAT, LIST_DATA_FORMAT, LIST_PANES_FORMAT, LIST_TITLES_FORMAT, NewSession,
    NewShell, PaneInfo, PaneState, STATE_FORMAT, TmuxVersion, is_valid_session_name,
    parse_activity_line, parse_client_line, parse_command_line, parse_custom_name_line,
    parse_data_line, parse_pane_line, parse_state, parse_title_line,
};

/// Environment variables that tmux reads to find the current client.
/// They come from an outer tmux and must not change a call.
const OUTER_TMUX_ENV: [&str; 2] = ["TMUX", "TMUX_PANE"];

/// The command separator in a tmux argv.
const SEPARATOR: &str = ";";

/// The number in the name of the next paste buffer.
static NEXT_BUFFER: AtomicU64 = AtomicU64::new(0);

/// An async client for one tmux server, found by its socket name (`-L`).
///
/// Each method runs one `tmux` process with argv elements, never a shell.
/// Each method finds sessions by exact name, never by prefix or pattern.
#[derive(Debug, Clone)]
pub struct Tmux {
    binary: PathBuf,
    socket: String,
    config_file: Option<PathBuf>,
    timeout: Duration,
}

impl Tmux {
    /// The default time limit for one tmux call.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

    /// Makes a client for the server on the socket name `socket`.
    pub fn new(socket: impl Into<String>) -> Self {
        Self {
            binary: PathBuf::from("tmux"),
            socket: socket.into(),
            config_file: None,
            timeout: Self::DEFAULT_TIMEOUT,
        }
    }

    /// Sets the tmux binary. The default is `tmux` on the `PATH`.
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    /// Sets the time limit for each tmux call.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the configuration file that a new server reads (`-f`). Without
    /// it, tmux reads the configuration of the user.
    pub fn with_config_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_file = Some(path.into());
        self
    }

    /// Returns the socket name.
    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// Returns the configuration file that a new server reads, if any.
    pub fn config_file(&self) -> Option<&std::path::Path> {
        self.config_file.as_deref()
    }

    /// Returns the version from `tmux -V`.
    pub async fn version(&self) -> Result<TmuxVersion, TmuxError> {
        let args = vec!["-V".to_owned()];
        let output = self.exec(&args, false, None).await?;
        let stdout = check(&args, output, None)?;
        TmuxVersion::parse(&stdout).ok_or(TmuxError::UnexpectedOutput(stdout))
    }

    /// Starts a detached session that runs `spec.argv`.
    ///
    /// One tmux call makes the session and sets its options, so the options
    /// are in place also when the program exits at once. The session gets
    /// `remain-on-exit on`, `window-size manual` and `spec.user_options`.
    pub async fn new_session(&self, spec: &NewSession) -> Result<(), TmuxError> {
        self.start_program(spec, "on").await
    }

    /// A detached program that leaves no session after it exits.
    pub async fn new_driver(&self, spec: &NewSession) -> Result<(), TmuxError> {
        self.start_program(spec, "off").await
    }

    async fn start_program(&self, spec: &NewSession, remain: &str) -> Result<(), TmuxError> {
        let target = pane_target(&spec.name)?;
        if spec.argv.is_empty() {
            return Err(invalid("the argv of the program is empty"));
        }
        let cwd = start_directory(&spec.cwd).await?;

        let mut args = strings(&["new-session", "-d", "-s", &spec.name]);
        args.extend(strings(&["-x", &spec.width.to_string()]));
        args.extend(strings(&["-y", &spec.height.to_string()]));
        args.extend(["-c".to_owned(), cwd]);
        for (key, value) in &spec.env {
            if key.is_empty() || key.contains('=') {
                return Err(invalid(format!(
                    "the environment name {key:?} is not valid"
                )));
            }
            args.extend(["-e".to_owned(), escape::arg(&format!("{key}={value}"))]);
        }
        args.push("--".to_owned());
        // tmux gives one argument to the shell as a command line. Two or more
        // arguments go to execvp. The wrapper runs the one argument as a
        // program name.
        if spec.argv.len() == 1 {
            args.extend(strings(&["/bin/sh", "-c", "exec \"$0\""]));
        }
        args.extend(spec.argv.iter().map(|value| escape::arg(value)));

        push_options(&mut args, &target, remain, &spec.user_options)?;
        self.run(args, Some(&spec.name)).await.map(drop)
    }

    /// Starts a detached session that runs the default shell of tmux in
    /// `spec.cwd`. The session gets `remain-on-exit off`, so it ends with
    /// its shell, `window-size manual` and `spec.user_options`. A session
    /// with the same name gives [`TmuxError::DuplicateSession`].
    pub async fn new_shell_session(&self, spec: &NewShell) -> Result<(), TmuxError> {
        let target = pane_target(&spec.name)?;
        let cwd = start_directory(&spec.cwd).await?;
        let mut args = strings(&["new-session", "-d", "-s", &spec.name]);
        args.extend(strings(&["-x", &spec.width.to_string()]));
        args.extend(strings(&["-y", &spec.height.to_string()]));
        args.extend(["-c".to_owned(), cwd]);
        push_options(&mut args, &target, "off", &spec.user_options)?;
        self.run(args, Some(&spec.name)).await.map(drop)
    }

    /// Lists all panes of all sessions, their titles, their terminal data,
    /// and the clients of the sessions, with one tmux call (`list-panes -a`,
    /// `list-clients`, and `list-panes -a` again for the titles, the data,
    /// the program names and the custom names).
    ///
    /// [`PaneInfo::attached`] counts only the clients that are not in
    /// control mode, so a [`ControlClient`] does not make a session
    /// attached. When no server runs, or the server has no sessions, the
    /// result is an empty list.
    pub async fn list_panes(&self) -> Result<Vec<PaneInfo>, TmuxError> {
        let mut args = strings(&["list-panes", "-a", "-F", LIST_PANES_FORMAT, SEPARATOR]);
        args.extend(strings(&[
            "list-clients",
            "-F",
            LIST_CLIENTS_FORMAT,
            SEPARATOR,
        ]));
        for format in [LIST_TITLES_FORMAT, LIST_DATA_FORMAT, LIST_COMMANDS_FORMAT] {
            args.extend(strings(&["list-panes", "-a", "-F", format, SEPARATOR]));
        }
        args.extend(strings(&[
            "list-panes",
            "-a",
            "-F",
            LIST_CUSTOM_NAMES_FORMAT,
            SEPARATOR,
        ]));
        args.extend(strings(&["list-panes", "-a", "-F", LIST_ACTIVITY_FORMAT]));
        let stdout = match self.run(args, None).await {
            Ok(stdout) => stdout,
            // A server without sessions gives `NoSession`.
            Err(err) if err.is_not_found() => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut panes = Vec::new();
        let mut attached = HashSet::new();
        let mut titles = HashMap::new();
        let mut data = HashMap::new();
        let mut commands = HashMap::new();
        let mut custom_names = HashMap::new();
        let mut activity = HashMap::new();
        for line in stdout.lines().filter(|line| !line.is_empty()) {
            if let Some(pane) = parse_pane_line(line) {
                panes.push(pane);
            } else if let Some(session) = parse_client_line(line) {
                attached.insert(session.to_owned());
            } else if let Some((pane_id, title)) = parse_title_line(line) {
                titles.entry(pane_id).or_insert(title);
            } else if let Some(pane) = parse_data_line(line) {
                data.entry(pane.pane_id).or_insert(pane);
            } else if let Some((pane_id, command)) = parse_command_line(line) {
                commands.entry(pane_id).or_insert(command);
            } else if let Some((pane_id, name)) = parse_custom_name_line(line) {
                custom_names.entry(pane_id).or_insert(name);
            } else if let Some((pane_id, time)) = parse_activity_line(line) {
                activity.entry(pane_id).or_insert(time);
            } else if !line.starts_with("client") {
                tracing::debug!(line, "tmux: ignore a list-panes line");
            }
        }
        let owned = |text: Option<&str>| text.map(str::to_owned);
        for pane in &mut panes {
            let id = pane.pane_id.as_str();
            pane.attached = attached.contains(&pane.session_name);
            pane.title = owned(titles.get(id).copied().flatten());
            pane.command = owned(commands.get(id).copied().flatten());
            pane.custom_name = owned(custom_names.get(id).copied().flatten());
            pane.activity = activity.get(id).copied().flatten();
            if let Some(data) = data.get(id) {
                pane.terminal = owned(data.terminal);
                pane.created = data.created;
                pane.workdir = owned(data.workdir);
            }
        }
        Ok(panes)
    }

    /// Attaches a control mode client to the session (`tmux -C`). The
    /// client gets the output of the panes of the session as events (see
    /// [`ControlClient`]). It never starts a server.
    pub async fn control(&self, name: &str) -> Result<ControlClient, TmuxError> {
        check_name(name)?;
        let mut command = Command::new(&self.binary);
        command.arg("-N").args(self.global_args());
        for key in OUTER_TMUX_ENV {
            command.env_remove(key);
        }
        ControlClient::attach(command, name, self.timeout).await
    }

    /// Returns true if the session exists.
    pub async fn has_session(&self, name: &str) -> Result<bool, TmuxError> {
        let args = strings(&["has-session", "-t", &session_target(name)?]);
        match self.run(args, Some(name)).await {
            Ok(_) => Ok(true),
            Err(err) if err.is_not_found() => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Sets an option of the session. tmux finds the scope (session, window
    /// or pane) from the option name. A user option (`@name`) is a session
    /// option.
    pub async fn set_option(&self, name: &str, key: &str, value: &str) -> Result<(), TmuxError> {
        if key.is_empty() {
            return Err(invalid("the option name is empty"));
        }
        let mut args = strings(&["set-option", "-t", &pane_target(name)?, "--"]);
        args.extend([escape::arg(key), escape::arg(value)]);
        self.run(args, Some(name)).await.map(drop)
    }

    /// Expands a tmux format for the current pane of the session, for
    /// example `#{pane_width}`.
    pub async fn display(&self, name: &str, format: &str) -> Result<String, TmuxError> {
        let mut args = strings(&["display-message", "-p", "-t", &pane_target(name)?, "--"]);
        // display-message exits with 0 and expands an empty format when the
        // target does not exist. The session name shows which pane it used.
        args.push(escape::arg(&format!(
            "#{{session_name}}{FIELD_SEPARATOR}{format}"
        )));
        let stdout = self.run(args, Some(name)).await?;
        let stdout = stdout.strip_suffix('\n').unwrap_or(&stdout);
        match stdout.split_once(FIELD_SEPARATOR) {
            Some((session, value)) if session == name => Ok(value.to_owned()),
            _ => Err(TmuxError::NoSession(name.to_owned())),
        }
    }

    /// Kills the session and its processes.
    pub async fn kill_session(&self, name: &str) -> Result<(), TmuxError> {
        let args = strings(&["kill-session", "-t", &session_target(name)?]);
        self.run(args, Some(name)).await.map(drop)
    }

    /// Types `text` literally into the pane (`send-keys -l`). No `Enter`
    /// follows.
    pub async fn send_literal(&self, name: &str, text: &str) -> Result<(), TmuxError> {
        let target = pane_target(name)?;
        if text.is_empty() {
            return Ok(());
        }
        let mut args = strings(&["send-keys", "-t", &target, "-l", "--"]);
        args.push(escape::arg(text));
        self.run(args, Some(name)).await.map(drop)
    }

    /// Pastes `text` into the pane as one paste. tmux puts the bracketed
    /// paste marks around the text when the program in the pane asked for
    /// them. Each line break becomes a carriage return, as in a terminal.
    ///
    /// The text goes through a private tmux buffer, and the paste deletes
    /// the buffer. tmux reads the text from stdin, because a tmux command
    /// has a size limit of about 16 KiB.
    pub async fn paste(&self, name: &str, text: &str) -> Result<(), TmuxError> {
        let target = pane_target(name)?;
        if text.is_empty() {
            return Ok(());
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let n = NEXT_BUFFER.fetch_add(1, Ordering::Relaxed);
        let buffer = format!("bdm-paste-{}-{n}", std::process::id());
        let mut args = strings(&["load-buffer", "-b", &buffer, "-", SEPARATOR]);
        args.extend(strings(&["paste-buffer", "-p", "-d", "-b", &buffer]));
        args.extend(strings(&["-t", &target]));
        let output = self.exec(&args, true, Some(text.as_bytes())).await?;
        let result = check(&args, output, Some(name)).map(drop);
        if result.is_err() {
            // The paste did not run, so the buffer can still exist.
            let _ = self
                .run(strings(&["delete-buffer", "-b", &buffer]), None)
                .await;
        }
        result
    }

    /// Sends named keys to the pane, for example `C-c` or `Escape`.
    pub async fn send_keys(&self, name: &str, keys: &[&str]) -> Result<(), TmuxError> {
        let target = pane_target(name)?;
        if keys.is_empty() {
            return Ok(());
        }
        let mut args = strings(&["send-keys", "-t", &target, "--"]);
        args.extend(keys.iter().map(|key| escape::arg(key)));
        self.run(args, Some(name)).await.map(drop)
    }

    /// Writes bytes to the input of the pane (`send-keys -H`), for example
    /// a mouse event that has no key name. tmux writes each byte as it is.
    pub async fn send_bytes(&self, name: &str, bytes: &[u8]) -> Result<(), TmuxError> {
        let target = pane_target(name)?;
        if bytes.is_empty() {
            return Ok(());
        }
        let mut args = strings(&["send-keys", "-t", &target, "-H", "--"]);
        args.extend(bytes.iter().map(|byte| format!("{byte:02x}")));
        self.run(args, Some(name)).await.map(drop)
    }

    /// Returns the text of the pane (`capture-pane -p`).
    pub async fn capture(&self, name: &str, opts: &CaptureOpts) -> Result<String, TmuxError> {
        let args = capture_args(&pane_target(name)?, opts);
        self.run(args, Some(name)).await
    }

    /// Returns the text of the pane, its cursor and its screen, from one
    /// tmux call.
    pub async fn capture_with_state(
        &self,
        name: &str,
        opts: &CaptureOpts,
    ) -> Result<(String, PaneState), TmuxError> {
        let target = pane_target(name)?;
        let mut args = capture_args(&target, opts);
        args.push(SEPARATOR.to_owned());
        args.extend(strings(&["display-message", "-p", "-t", &target, "--"]));
        args.push(STATE_FORMAT.to_owned());
        let stdout = self.run(args, Some(name)).await?;
        // capture-pane ends each line with a line feed. The last line is
        // the state.
        let body = stdout.strip_suffix('\n').unwrap_or(&stdout);
        let (text, line) = match body.rsplit_once('\n') {
            Some((text, line)) => (format!("{text}\n"), line),
            None => (String::new(), body),
        };
        let state =
            parse_state(line).ok_or_else(|| TmuxError::UnexpectedOutput(line.to_owned()))?;
        Ok((text, state))
    }

    /// Sets the window size of the session. The window keeps this size when
    /// clients attach or detach.
    pub async fn resize_window(
        &self,
        name: &str,
        width: u16,
        height: u16,
    ) -> Result<(), TmuxError> {
        let target = pane_target(name)?;
        let (width, height) = (width.to_string(), height.to_string());
        let args = strings(&["resize-window", "-t", &target, "-x", &width, "-y", &height]);
        self.run(args, Some(name)).await.map(drop)
    }

    /// Returns the command that attaches the terminal to the session.
    ///
    /// The command does not have `TMUX` in its environment, so it also works
    /// inside another tmux. The caller runs it with the terminal of the user.
    /// This method does not check the name. Use a name that
    /// [`is_valid_session_name`] accepts.
    pub fn attach_command(&self, name: &str) -> std::process::Command {
        let mut command = std::process::Command::new(&self.binary);
        command.args(self.global_args());
        command.args(["attach-session", "-t", &format!("={name}")]);
        for key in OUTER_TMUX_ENV {
            command.env_remove(key);
        }
        command
    }

    /// Kills the server and all its sessions. When no server runs, the
    /// result is `Ok`.
    pub async fn kill_server(&self) -> Result<(), TmuxError> {
        match self.run(strings(&["kill-server"]), None).await {
            Ok(_) | Err(TmuxError::NoServer) => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn global_args(&self) -> Vec<std::ffi::OsString> {
        let mut args = vec!["-L".into(), self.socket.clone().into()];
        if let Some(path) = &self.config_file {
            args.extend(["-f".into(), path.clone().into_os_string()]);
        }
        args
    }

    /// Runs a command on the server and returns its stdout.
    async fn run(&self, args: Vec<String>, session: Option<&str>) -> Result<String, TmuxError> {
        let output = self.exec(&args, true, None).await?;
        check(&args, output, session)
    }

    /// Runs tmux. `input` goes to its stdin. Without `input`, stdin is
    /// empty.
    async fn exec(
        &self,
        args: &[String],
        with_socket: bool,
        input: Option<&[u8]>,
    ) -> Result<Output, TmuxError> {
        let mut command = Command::new(&self.binary);
        if with_socket {
            command.args(self.global_args());
        }
        let stdin = if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        command
            .args(args)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in OUTER_TMUX_ENV {
            command.env_remove(key);
        }

        let started = Instant::now();
        let mut child = command.spawn().map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => TmuxError::NotInstalled,
            _ => TmuxError::Io(err),
        })?;
        let pipe = child.stdin.take();
        let write = async move {
            match (pipe, input) {
                (Some(mut pipe), Some(input)) => pipe.write_all(input).await,
                _ => Ok(()),
            }
            // The pipe closes here, so tmux reads the end of the input.
        };
        let run = async {
            let (written, output) = tokio::join!(write, child.wait_with_output());
            match (written, output) {
                // tmux stopped before it read all input. Its exit status
                // and stderr tell why.
                (Err(err), Ok(output))
                    if err.kind() != std::io::ErrorKind::BrokenPipe || output.status.success() =>
                {
                    Err(err)
                }
                (_, output) => output,
            }
        };
        let result = tokio::time::timeout(self.timeout, run).await;
        let elapsed = started.elapsed();
        match result {
            Err(_) => {
                tracing::debug!(socket = %self.socket, ?args, ?elapsed, "tmux: timeout");
                Err(TmuxError::Timeout {
                    args: args.to_vec(),
                    timeout: self.timeout,
                })
            }
            Ok(Err(err)) => Err(TmuxError::Io(err)),
            Ok(Ok(output)) => {
                let status = output.status.code();
                tracing::debug!(socket = %self.socket, ?args, ?elapsed, ?status, "tmux");
                Ok(output)
            }
        }
    }
}

/// Returns stdout for a successful call, or the matching error.
pub(crate) fn check(
    args: &[String],
    output: Output,
    session: Option<&str>,
) -> Result<String, TmuxError> {
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(
        classify(&stderr, session).unwrap_or_else(|| TmuxError::Failed {
            args: args.to_vec(),
            status: output.status.code(),
            stderr,
        }),
    )
}

/// The exact target of a session: `=name`. Without `=`, tmux also accepts a
/// prefix or a pattern of the name.
fn session_target(name: &str) -> Result<String, TmuxError> {
    check_name(name)?;
    Ok(format!("={name}"))
}

/// The exact target of the current pane of a session: `=name:`. A pane
/// target without the `:` does not find a session by exact name.
fn pane_target(name: &str) -> Result<String, TmuxError> {
    check_name(name)?;
    Ok(format!("={name}:"))
}

/// The value of `-c` for the directory `dir`, after a check that `dir` is a
/// directory. tmux starts the program in the home directory when the start
/// directory does not exist, and it expands formats in the value.
pub(crate) async fn start_directory(dir: &Path) -> Result<String, TmuxError> {
    let text = dir
        .to_str()
        .ok_or_else(|| invalid("the start directory is not valid UTF-8"))?;
    match tokio::fs::metadata(dir).await {
        Ok(meta) if meta.is_dir() => Ok(escape::arg(&escape::format_text(text))),
        _ => Err(invalid(format!("the directory {text} does not exist"))),
    }
}

fn check_name(name: &str) -> Result<(), TmuxError> {
    if is_valid_session_name(name) {
        Ok(())
    } else {
        Err(invalid(format!("the session name {name:?} is not valid")))
    }
}

/// Adds the `set-option` commands of a new session to `args`:
/// `remain-on-exit` with the value `remain`, `window-size manual` and the
/// user options. Each user option key must start with `@`.
fn push_options(
    args: &mut Vec<String>,
    target: &str,
    remain: &str,
    user_options: &[(String, String)],
) -> Result<(), TmuxError> {
    for (key, value) in [("remain-on-exit", remain), ("window-size", "manual")] {
        args.push(SEPARATOR.to_owned());
        args.extend(strings(&["set-option", "-t", target, key, value]));
    }
    for (key, value) in user_options {
        if !key.starts_with('@') || key.len() < 2 {
            return Err(invalid(format!(
                "the user option {key:?} does not start with @"
            )));
        }
        args.push(SEPARATOR.to_owned());
        args.extend(strings(&["set-option", "-t", target, "--"]));
        args.extend([escape::arg(key), escape::arg(value)]);
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> TmuxError {
    TmuxError::InvalidArgument(message.into())
}

fn capture_args(target: &str, opts: &CaptureOpts) -> Vec<String> {
    let mut args = strings(&["capture-pane", "-p", "-t", target]);
    for (on, flag) in [
        (opts.escapes, "-e"),
        (opts.join_wrapped, "-J"),
        (opts.trailing_spaces, "-N"),
    ] {
        if on {
            args.push(flag.to_owned());
        }
    }
    for (line, flag) in [(opts.start, "-S"), (opts.end, "-E")] {
        if let Some(line) = line {
            args.extend([flag.to_owned(), line.to_string()]);
        }
    }
    args
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}
