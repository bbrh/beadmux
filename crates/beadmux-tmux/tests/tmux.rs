//! Integration tests with a real tmux. Each test uses its own server on a
//! private socket and kills it at the end.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beadmux_tmux::{
    CaptureOpts, ControlClient, ControlEvent, NewSession, NewShell, OPTION_AGENT, OPTION_BEAD,
    OPTION_CUSTOM_NAME, OPTION_PROJECT, OPTION_TERMINAL, OPTION_WORKDIR, OuterTmux, PaneInfo,
    PaneMouse, ScreenCapture, Tmux, TmuxError,
};

const WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(25);

/// The scrollback start for captures of dead panes. tmux moves the top line
/// of a dead pane into the scrollback.
const HISTORY: Option<i32> = Some(-200);

static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);

/// A private tmux server. Drop kills it and removes its socket file.
struct TestServer {
    tmux: Tmux,
    socket: String,
}

impl TestServer {
    fn new() -> Self {
        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let socket = format!("bdm-test-{}-{n}", std::process::id());
        let tmux = Tmux::new(socket.clone()).with_config_file("/dev/null");
        Self { tmux, socket }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = std::process::Command::new("tmux")
            .args(["-L", &self.socket, "kill-server"])
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Some(path) = socket_path(&self.socket) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// tmux keeps its socket file after `kill-server`.
fn socket_path(socket: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("id").arg("-u").output().ok()?;
    let uid = String::from_utf8(output.stdout).ok()?;
    let dir = std::env::var_os("TMUX_TMPDIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    Some(dir.join(format!("tmux-{}", uid.trim())).join(socket))
}

fn spec(name: &str, cwd: &Path, argv: &[&str]) -> NewSession {
    NewSession {
        name: name.to_owned(),
        cwd: cwd.to_path_buf(),
        width: 80,
        height: 24,
        env: Vec::new(),
        argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
        user_options: Vec::new(),
    }
}

/// On Linux, tmux can mark a pane dead at the end of its output before it
/// gets the exit status. Then the pane keeps no exit status and no signal.
const STATUS_CAN_BE_MISSING: bool = cfg!(target_os = "linux");

fn has_exit_status(pane: &PaneInfo, code: i32) -> bool {
    pane.dead_status == Some(code)
        || (STATUS_CAN_BE_MISSING && pane.dead_status.is_none() && pane.dead_signal.is_none())
}

fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("temporary directory")
}

fn write_script(dir: &Path, file_name: &str, body: &str) -> PathBuf {
    let path = dir.join(file_name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

fn pane<'a>(panes: &'a [PaneInfo], name: &str) -> &'a PaneInfo {
    panes
        .iter()
        .find(|pane| pane.session_name == name)
        .unwrap_or_else(|| panic!("no pane for {name} in {panes:?}"))
}

fn session_names(panes: &[PaneInfo]) -> Vec<&str> {
    panes
        .iter()
        .map(|pane| pane.session_name.as_str())
        .collect()
}

/// Types `text` into the pane, then presses `Enter`.
async fn send_line(tmux: &Tmux, name: &str, text: &str) {
    tmux.send_literal(name, text).await.expect("send literal");
    tmux.send_keys(name, &["Enter"]).await.expect("send Enter");
}

fn count_lines(text: &str, line: &str) -> usize {
    text.lines().filter(|candidate| *candidate == line).count()
}

async fn wait_for_capture(
    tmux: &Tmux,
    name: &str,
    opts: CaptureOpts,
    check: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let text = tmux.capture(name, &opts).await.expect("capture");
        if check(&text) {
            return text;
        }
        assert!(Instant::now() < deadline, "timeout, last capture:\n{text}");
        tokio::time::sleep(POLL).await;
    }
}

async fn wait_for_panes(tmux: &Tmux, check: impl Fn(&[PaneInfo]) -> bool) -> Vec<PaneInfo> {
    let deadline = Instant::now() + WAIT;
    loop {
        let panes = tmux.list_panes().await.expect("list panes");
        if check(&panes) {
            return panes;
        }
        assert!(Instant::now() < deadline, "timeout, last panes: {panes:?}");
        tokio::time::sleep(POLL).await;
    }
}

async fn wait_until_dead(tmux: &Tmux, name: &str) -> PaneInfo {
    let panes = wait_for_panes(tmux, |panes| {
        panes
            .iter()
            .any(|pane| pane.session_name == name && pane.pane_dead)
    })
    .await;
    pane(&panes, name).clone()
}

#[tokio::test]
async fn version_is_supported() {
    let version = TestServer::new().tmux.version().await.expect("version");
    assert!(version.at_least(3, 2), "{version}");
}

#[tokio::test]
async fn argv_reaches_program_as_literal_arguments() {
    let server = TestServer::new();
    let dir = temp_dir();
    let marker = dir.path().join("pwned");
    let args = [
        format!("$(touch {}); echo \"a b\"", marker.display()),
        "mid;".to_owned(),
        r"end\;".to_owned(),
        r"two\\;".to_owned(),
        r"\;".to_owned(),
        ";".to_owned(),
        "#{session_name}".to_owned(),
        String::new(),
        "--".to_owned(),
        "last;".to_owned(),
    ];
    // On Linux, tmux can lose the last output of a program that exits at
    // once. The sleep gives tmux the time to read it.
    let script = r#"for a in "$@"; do printf '[%s]\n' "$a"; done; sleep 0.2"#;
    let mut argv = vec!["sh", "-c", script, "sh"];
    argv.extend(args.iter().map(String::as_str));
    let mut new = spec("bdm-argv", dir.path(), &argv);
    new.width = 200;
    server.tmux.new_session(&new).await.expect("new session");

    let dead = wait_until_dead(&server.tmux, "bdm-argv").await;
    assert!(has_exit_status(&dead, 0), "{dead:?}");
    let opts = CaptureOpts {
        join_wrapped: true,
        start: HISTORY,
        ..CaptureOpts::default()
    };
    let text = server
        .tmux
        .capture("bdm-argv", &opts)
        .await
        .expect("capture");
    let printed: Vec<&str> = text.lines().filter(|line| line.starts_with('[')).collect();
    let expected: Vec<String> = args.iter().map(|arg| format!("[{arg}]")).collect();
    assert_eq!(printed, expected, "capture:\n{text}");
    assert!(!marker.exists(), "the shell ran the argument");
}

#[tokio::test]
async fn single_argument_runs_as_program_without_shell() {
    let server = TestServer::new();
    let dir = temp_dir();
    let script = write_script(
        dir.path(),
        "my prog $HOME",
        // The sleep: see argv_reaches_program_as_literal_arguments.
        "echo \"ran with $# arguments\"\nsleep 0.2",
    );
    let program = script.to_str().expect("UTF-8 path");
    server
        .tmux
        .new_session(&spec("bdm-one", dir.path(), &[program]))
        .await
        .expect("new session");

    let dead = wait_until_dead(&server.tmux, "bdm-one").await;
    assert!(has_exit_status(&dead, 0), "{dead:?}");
    let opts = CaptureOpts {
        start: HISTORY,
        ..CaptureOpts::default()
    };
    let text = server
        .tmux
        .capture("bdm-one", &opts)
        .await
        .expect("capture");
    assert_eq!(
        count_lines(&text, "ran with 0 arguments"),
        1,
        "capture:\n{text}"
    );
}

#[tokio::test]
async fn exact_targets_do_not_match_prefixes() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    for name in ["bdm-x-10", "bdm-x-1"] {
        tmux.new_session(&spec(name, dir.path(), &["cat", "-u"]))
            .await
            .expect("new session");
    }
    assert!(!tmux.has_session("bdm-x").await.expect("has bdm-x"));
    assert!(tmux.has_session("bdm-x-1").await.expect("has bdm-x-1"));

    send_line(tmux, "bdm-x-1", "only one").await;
    wait_for_capture(tmux, "bdm-x-1", CaptureOpts::default(), |text| {
        count_lines(text, "only one") == 2
    })
    .await;
    let other = tmux
        .capture("bdm-x-10", &CaptureOpts::default())
        .await
        .expect("capture bdm-x-10");
    assert!(!other.contains("only one"), "capture:\n{other}");

    tmux.resize_window("bdm-x-1", 50, 12).await.expect("resize");
    tmux.set_option("bdm-x-1", "@mark", "one")
        .await
        .expect("set");
    let panes = tmux.list_panes().await.expect("list panes");
    assert_eq!(
        (
            pane(&panes, "bdm-x-1").width,
            pane(&panes, "bdm-x-1").height
        ),
        (50, 12)
    );
    assert_eq!(
        (
            pane(&panes, "bdm-x-10").width,
            pane(&panes, "bdm-x-10").height
        ),
        (80, 24)
    );
    assert_eq!(
        tmux.display("bdm-x-10", "#{@mark}").await.expect("display"),
        ""
    );

    assert!(matches!(
        tmux.kill_session("bdm-x").await,
        Err(TmuxError::NoSession(name)) if name == "bdm-x"
    ));
    tmux.kill_session("bdm-x-1").await.expect("kill bdm-x-1");

    // Without exact targets, "bdm-x-1" is now a prefix of "bdm-x-10".
    assert!(!tmux.has_session("bdm-x-1").await.expect("has"));
    let opts = CaptureOpts::default();
    let results = [
        tmux.kill_session("bdm-x-1").await.err(),
        tmux.capture("bdm-x-1", &opts).await.err(),
        tmux.send_keys("bdm-x-1", &["Enter"]).await.err(),
        tmux.send_literal("bdm-x-1", "x").await.err(),
        tmux.resize_window("bdm-x-1", 40, 10).await.err(),
        tmux.set_option("bdm-x-1", "@mark", "x").await.err(),
        tmux.display("bdm-x-1", "#{session_name}").await.err(),
    ];
    for (i, result) in results.iter().enumerate() {
        assert!(
            matches!(result, Some(TmuxError::NoSession(name)) if name == "bdm-x-1"),
            "call {i}: {result:?}"
        );
    }
    let panes = tmux.list_panes().await.expect("list panes");
    assert_eq!(session_names(&panes), ["bdm-x-10"]);
    assert_eq!(pane(&panes, "bdm-x-10").width, 80);
    assert_eq!(
        tmux.display("bdm-x-10", "#{@mark}").await.expect("display"),
        ""
    );
}

#[tokio::test]
async fn list_panes_gives_the_pane_title_that_the_program_sets() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    // The program sets its title with OSC 2, as an agent does.
    let script = r#"printf '\033]2;%s\007' "$TITLE"; exec sleep 30"#;
    let mut titled = spec("bdm-titled", dir.path(), &["sh", "-c", script]);
    titled.env = vec![("TITLE".to_owned(), "✳ Fix a|~|b".to_owned())];
    titled.user_options = vec![
        (OPTION_PROJECT.to_owned(), "/work/a|~|b".to_owned()),
        (OPTION_AGENT.to_owned(), "claude".to_owned()),
    ];
    tmux.new_session(&titled).await.expect("new session");
    let plain = spec("bdm-plain", dir.path(), &["sleep", "30"]);
    tmux.new_session(&plain).await.expect("new session");

    let panes = wait_for_panes(tmux, |panes| {
        panes
            .iter()
            .any(|pane| pane.session_name == "bdm-titled" && pane.title.is_some())
    })
    .await;
    let titled = pane(&panes, "bdm-titled");
    assert_eq!(titled.title.as_deref(), Some("✳ Fix a|~|b"));
    assert_eq!(titled.project.as_deref(), Some("/work/a|~|b"));
    assert_eq!(titled.agent.as_deref(), Some("claude"));
    // tmux gives a new pane the host name as its title.
    assert_eq!(pane(&panes, "bdm-plain").title, None);
}

#[tokio::test]
async fn agent_that_exits_at_once_keeps_session_and_options() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    let names: Vec<String> = (0..5).map(|i| format!("bdm-fast-{i}")).collect();
    for (i, name) in names.iter().enumerate() {
        let mut new = spec(name, dir.path(), &["sh", "-c", "exit 3"]);
        new.user_options = vec![
            (OPTION_BEAD.to_owned(), format!("fast.{i}")),
            (OPTION_PROJECT.to_owned(), "/work/a #{b};".to_owned()),
            (OPTION_AGENT.to_owned(), "claude".to_owned()),
        ];
        tmux.new_session(&new).await.expect("new session");
    }

    let panes = wait_for_panes(tmux, |panes| {
        panes.len() == names.len() && panes.iter().all(|pane| pane.pane_dead)
    })
    .await;
    for (i, name) in names.iter().enumerate() {
        let pane = pane(&panes, name);
        assert!(has_exit_status(pane, 3), "{pane:?}");
        assert_eq!(pane.dead_signal, None);
        assert_eq!(pane.bead.as_deref(), Some(format!("fast.{i}").as_str()));
        assert_eq!(pane.project.as_deref(), Some("/work/a #{b};"));
        assert_eq!(pane.agent.as_deref(), Some("claude"));
        assert!(!pane.attached);
        assert!(tmux.has_session(name).await.expect("has session"));
        let options = tmux
            .display(name, "#{remain-on-exit} #{window-size}")
            .await
            .expect("display");
        assert_eq!(options, "on manual");
    }
}

#[tokio::test]
async fn missing_program_leaves_dead_pane() {
    let server = TestServer::new();
    let dir = temp_dir();
    let new = spec("bdm-missing", dir.path(), &["/nonexistent/agent", "--flag"]);
    server.tmux.new_session(&new).await.expect("new session");
    let dead = wait_until_dead(&server.tmux, "bdm-missing").await;
    assert_ne!(dead.dead_status, Some(0), "{dead:?}");
}

#[tokio::test]
async fn no_server_gives_empty_list() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    assert!(tmux.list_panes().await.expect("list panes").is_empty());
    assert!(!tmux.has_session("bdm-none").await.expect("has session"));
    assert!(matches!(
        tmux.kill_session("bdm-none").await,
        Err(TmuxError::NoServer)
    ));
    assert!(matches!(
        tmux.capture("bdm-none", &CaptureOpts::default()).await,
        Err(TmuxError::NoServer)
    ));
    tmux.kill_server().await.expect("kill server");
    let missing = tmux.kill_session("bdm-none").await.expect_err("no session");
    assert!(missing.is_not_found());
}

/// The session names of the server, or `None` when no server runs.
fn session_list(socket: &str) -> Option<String> {
    let output = std::process::Command::new("tmux")
        .args(["-L", socket, "list-sessions", "-F", "#{session_name}"])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .expect("list-sessions");
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    output.status.success().then_some(stdout)
}

/// With `exit-empty off`, the server runs on after its last session ends.
/// Each server is in this state for a short time before it exits.
#[tokio::test]
async fn server_without_sessions_gives_empty_list_and_no_session() {
    let server = TestServer::new();
    let dir = temp_dir();
    let config = dir.path().join("tmux.conf");
    std::fs::write(&config, "set-option -s exit-empty off\n").expect("write config");
    let tmux = &Tmux::new(server.socket.clone()).with_config_file(&config);
    let name = "bdm-gone";
    tmux.new_session(&spec(name, dir.path(), &["cat", "-u"]))
        .await
        .expect("new session");
    tmux.kill_session(name).await.expect("kill session");
    assert_eq!(session_list(&server.socket).as_deref(), Some(""));

    assert!(tmux.list_panes().await.expect("list panes").is_empty());
    assert!(!tmux.has_session(name).await.expect("has session"));
    let opts = CaptureOpts::default();
    let results = [
        tmux.kill_session(name).await.err(),
        tmux.capture(name, &opts).await.err(),
        tmux.capture_with_state(name, &opts).await.err(),
        tmux.send_keys(name, &["Enter"]).await.err(),
        tmux.send_literal(name, "x").await.err(),
        tmux.paste(name, "x").await.err(),
        tmux.resize_window(name, 40, 10).await.err(),
        tmux.set_option(name, "@mark", "x").await.err(),
        tmux.display(name, "#{session_name}").await.err(),
        tmux.control(name).await.err(),
    ];
    for (i, result) in results.iter().enumerate() {
        assert!(
            matches!(result, Some(TmuxError::NoSession(found)) if found == name),
            "call {i}: {result:?}"
        );
    }
    assert_eq!(buffers(&server.socket), "");

    tmux.new_session(&spec(name, dir.path(), &["cat", "-u"]))
        .await
        .expect("new session on the empty server");
    let panes = tmux.list_panes().await.expect("list panes");
    assert_eq!(session_names(&panes), [name]);
}

#[tokio::test]
async fn env_cwd_and_size_reach_the_program() {
    let server = TestServer::new();
    let dir = temp_dir();
    let cwd = dir.path().join("dir #{session_name};");
    std::fs::create_dir(&cwd).expect("create dir");
    let script = r#"printf '[%s][%s][%s]\n' "$FOO" "$HASH" "$(pwd -P)"; exec cat"#;
    let mut new = spec("bdm-env", &cwd, &["sh", "-c", script]);
    new.width = 160;
    new.height = 37;
    new.env = vec![
        ("FOO".to_owned(), "bar baz;".to_owned()),
        ("HASH".to_owned(), "#{session_name}".to_owned()),
    ];
    server.tmux.new_session(&new).await.expect("new session");

    let real_cwd = cwd.canonicalize().expect("canonical path");
    let expected = format!("[bar baz;][#{{session_name}}][{}]", real_cwd.display());
    let opts = CaptureOpts {
        join_wrapped: true,
        start: HISTORY,
        ..CaptureOpts::default()
    };
    wait_for_capture(&server.tmux, "bdm-env", opts, |text| {
        text.lines().any(|line| line.trim_end() == expected)
    })
    .await;
    let panes = server.tmux.list_panes().await.expect("list panes");
    let pane = pane(&panes, "bdm-env");
    assert_eq!((pane.width, pane.height), (160, 37));
    assert!(!pane.pane_dead);
    assert!(pane.pane_pid.is_some());
    assert!(pane.pane_id.starts_with('%'), "{pane:?}");
}

#[tokio::test]
async fn send_literal_keeps_the_special_characters() {
    let server = TestServer::new();
    let dir = temp_dir();
    server
        .tmux
        .new_session(&spec("bdm-cat", dir.path(), &["cat", "-u"]))
        .await
        .expect("new session");
    let texts = [
        "hello; world;",
        r"a\;",
        r"b\\;",
        "#{session_name} $(x) 'q' \"d\"",
        "x;;",
        "-l",
    ];
    for text in texts {
        send_line(&server.tmux, "bdm-cat", text).await;
        // The terminal echoes the line, and cat prints it again.
        wait_for_capture(&server.tmux, "bdm-cat", CaptureOpts::default(), |capture| {
            count_lines(capture, text) == 2
        })
        .await;
    }
}

#[tokio::test]
async fn send_keys_sends_named_keys() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    tmux.new_session(&spec("bdm-keys", dir.path(), &["cat", "-u"]))
        .await
        .expect("new session");
    tmux.send_keys("bdm-keys", &["x", ";", "Enter"])
        .await
        .expect("send keys");
    wait_for_capture(tmux, "bdm-keys", CaptureOpts::default(), |text| {
        count_lines(text, "x;") == 2
    })
    .await;
    tmux.send_keys("bdm-keys", &["C-c"])
        .await
        .expect("send C-c");
    let dead = wait_until_dead(tmux, "bdm-keys").await;
    assert_eq!(dead.dead_status, None, "{dead:?}");
    let signal = dead.dead_signal.as_deref().unwrap_or_default();
    assert!(
        signal.eq_ignore_ascii_case("int")
            || signal.eq_ignore_ascii_case("sigint")
            || signal == "2"
            || (STATUS_CAN_BE_MISSING && signal.is_empty()),
        "{dead:?}"
    );
}

#[tokio::test]
async fn send_literal_types_text_without_enter() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    tmux.new_session(&spec("bdm-lit", dir.path(), &["cat", "-u"]))
        .await
        .expect("new session");
    for text in ["a;", r"b\;", " #{x} -l;", ""] {
        tmux.send_literal("bdm-lit", text)
            .await
            .expect("send literal");
    }
    let line = r"a;b\; #{x} -l;";
    // The terminal echoes the text, but cat gets no line yet.
    wait_for_capture(tmux, "bdm-lit", CaptureOpts::default(), |text| {
        count_lines(text, line) == 1
    })
    .await;
    tmux.send_keys("bdm-lit", &["Enter"]).await.expect("Enter");
    wait_for_capture(tmux, "bdm-lit", CaptureOpts::default(), |text| {
        count_lines(text, line) == 2
    })
    .await;
    assert!(matches!(
        tmux.send_literal("bdm-none", "x").await,
        Err(TmuxError::NoSession(_))
    ));
}

#[tokio::test]
async fn paste_sends_a_bracketed_paste_and_deletes_the_buffer() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    // The program asks for bracketed paste and shows each byte that it
    // reads: ESC as ^[ and CR as ^M.
    let script = write_script(
        dir.path(),
        "show.sh",
        r"stty raw -echo; printf '\033[?2004hready\r\n'; exec cat -uv",
    );
    let program = script.to_str().expect("path");
    tmux.new_session(&spec("bdm-paste", dir.path(), &[program]))
        .await
        .expect("new session");
    // The program must enable bracketed paste before the paste.
    wait_for_capture(tmux, "bdm-paste", CaptureOpts::default(), |text| {
        text.starts_with("ready")
    })
    .await;
    tmux.paste("bdm-paste", "one\r\ntwo\nx #{y};")
        .await
        .expect("paste");
    wait_for_capture(tmux, "bdm-paste", CaptureOpts::default(), |text| {
        text.lines().any(|l| l == "^[[200~one^Mtwo^Mx #{y};^[[201~")
    })
    .await;
    assert_eq!(buffers(&server.socket), "");

    assert!(matches!(
        tmux.paste("bdm-none", "x").await,
        Err(TmuxError::NoSession(_))
    ));
    assert_eq!(buffers(&server.socket), "");
}

#[tokio::test]
async fn send_bytes_reaches_a_program_that_reads_the_mouse() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    // The program asks for the mouse with drags in the SGR encoding, and
    // shows each byte that it reads: ESC as ^[.
    let script = write_script(
        dir.path(),
        "mouse.sh",
        r"stty raw -echo; printf '\033[?1002h\033[?1006hready\r\n'; exec cat -uv",
    );
    let program = script.to_str().expect("path");
    tmux.new_session(&spec("bdm-mouse", dir.path(), &[program]))
        .await
        .expect("new session");
    wait_for_capture(tmux, "bdm-mouse", CaptureOpts::default(), |text| {
        text.starts_with("ready")
    })
    .await;
    let (_, state) = tmux
        .capture_with_state("bdm-mouse", &CaptureOpts::default())
        .await
        .expect("capture");
    assert_eq!(
        state.mouse,
        PaneMouse {
            tracking: Some(1002),
            sgr: true
        }
    );
    tmux.send_bytes("bdm-mouse", b"\x1b[<64;3;2M;")
        .await
        .expect("send bytes");
    wait_for_capture(tmux, "bdm-mouse", CaptureOpts::default(), |text| {
        text.lines().any(|l| l == "^[[<64;3;2M;")
    })
    .await;
    assert!(matches!(
        tmux.send_bytes("bdm-none", b"x").await,
        Err(TmuxError::NoSession(_))
    ));
}

#[tokio::test]
async fn paste_of_long_text_reaches_the_program() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    let out = dir.path().join("out.txt");
    let script = write_script(
        dir.path(),
        "read.sh",
        &format!(
            "stty raw -echo; echo ready; head -c 40000 > '{}'; echo; echo done; sleep 30",
            out.display()
        ),
    );
    let program = script.to_str().expect("path");
    tmux.new_session(&spec("bdm-long", dir.path(), &[program]))
        .await
        .expect("new session");
    wait_for_capture(tmux, "bdm-long", CaptureOpts::default(), |text| {
        text.starts_with("ready")
    })
    .await;
    // A tmux command argument has a limit of about 16 KiB.
    let text = "x".repeat(39_999) + ";";
    tmux.paste("bdm-long", &text).await.expect("paste");
    wait_for_capture(tmux, "bdm-long", CaptureOpts::default(), |capture| {
        capture.lines().any(|l| l.trim() == "done")
    })
    .await;
    assert_eq!(std::fs::read_to_string(&out).expect("output"), text);
}

#[tokio::test]
async fn capture_with_state_returns_the_text_the_cursor_and_the_screen() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    tmux.new_session(&spec("bdm-cur", dir.path(), &["cat", "-u"]))
        .await
        .expect("new session");
    send_line(tmux, "bdm-cur", "first").await;
    // Wait for the line of cat, so its output does not come after "abc".
    wait_for_capture(tmux, "bdm-cur", CaptureOpts::default(), |text| {
        count_lines(text, "first") == 2
    })
    .await;
    tmux.send_literal("bdm-cur", "abc").await.expect("literal");
    let deadline = Instant::now() + WAIT;
    let (text, state) = loop {
        let (text, state) = tmux
            .capture_with_state("bdm-cur", &CaptureOpts::default())
            .await
            .expect("capture");
        if state.cursor.x == 3 || Instant::now() > deadline {
            break (text, state);
        }
        tokio::time::sleep(POLL).await;
    };
    let cursor = state.cursor;
    assert_eq!((cursor.x, cursor.y, cursor.visible), (3, 2, true), "{text}");
    assert!(!state.alternate, "cat draws on the normal screen");
    assert_eq!(state.history, 0, "the output fits on the screen");
    assert_eq!(text.lines().count(), 24, "{text:?}");
    assert_eq!(
        text.lines().take(3).collect::<Vec<_>>(),
        ["first", "first", "abc"]
    );
    assert!(text.ends_with('\n'));

    let script = write_script(dir.path(), "hide.sh", r"printf 'x\033[?25l'; sleep 30");
    let program = script.to_str().expect("path");
    tmux.new_session(&spec("bdm-hide", dir.path(), &[program]))
        .await
        .expect("new session");
    wait_for_capture(tmux, "bdm-hide", CaptureOpts::default(), |text| {
        text.starts_with('x')
    })
    .await;
    let (_, state) = tmux
        .capture_with_state("bdm-hide", &CaptureOpts::default())
        .await
        .expect("capture");
    assert!(!state.cursor.visible, "{state:?}");

    let script = write_script(dir.path(), "alt.sh", r"printf '\033[?1049hfull'; sleep 30");
    let program = script.to_str().expect("path");
    tmux.new_session(&spec("bdm-alt", dir.path(), &[program]))
        .await
        .expect("new session");
    wait_for_capture(tmux, "bdm-alt", CaptureOpts::default(), |text| {
        text.starts_with("full")
    })
    .await;
    let (_, state) = tmux
        .capture_with_state("bdm-alt", &CaptureOpts::default())
        .await
        .expect("capture");
    assert!(state.alternate, "{state:?}");
    assert!(matches!(
        tmux.capture_with_state("bdm-none", &CaptureOpts::default())
            .await,
        Err(TmuxError::NoSession(_))
    ));
}

/// The names of the paste buffers of the server.
fn buffers(socket: &str) -> String {
    let output = std::process::Command::new("tmux")
        .args(["-L", socket, "list-buffers", "-F", "#{buffer_name}"])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .output()
        .expect("list-buffers");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[tokio::test]
async fn capture_options() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    let script = concat!(
        r"printf '\033[31mRED\033[0m\n'; ",
        r"printf 'pad   \n'; ",
        r"printf '%s\n' 0123456789012345678901234567890; ",
        "exec cat",
    );
    let mut new = spec("bdm-cap", dir.path(), &["sh", "-c", script]);
    new.width = 20;
    new.height = 10;
    tmux.new_session(&new).await.expect("new session");

    let plain = CaptureOpts {
        start: HISTORY,
        ..CaptureOpts::default()
    };
    let text = wait_for_capture(tmux, "bdm-cap", plain, |text| {
        text.contains("01234567890\n")
    })
    .await;
    assert!(!text.contains('\x1b'), "capture:\n{text:?}");
    assert_eq!(count_lines(&text, "RED"), 1);
    assert_eq!(count_lines(&text, "pad"), 1);
    assert_eq!(count_lines(&text, "01234567890123456789"), 1);
    assert_eq!(count_lines(&text, "01234567890"), 1);

    let escapes = CaptureOpts {
        escapes: true,
        ..plain
    };
    let text = tmux.capture("bdm-cap", &escapes).await.expect("capture -e");
    assert!(text.contains("\x1b[31mRED"), "capture:\n{text:?}");

    let joined = CaptureOpts {
        join_wrapped: true,
        ..plain
    };
    let text = tmux.capture("bdm-cap", &joined).await.expect("capture -J");
    assert_eq!(
        count_lines(&text, "0123456789012345678901234567890"),
        1,
        "capture:\n{text}"
    );

    let trailing = CaptureOpts {
        trailing_spaces: true,
        ..plain
    };
    let text = tmux
        .capture("bdm-cap", &trailing)
        .await
        .expect("capture -N");
    assert!(
        text.lines().any(|line| line.starts_with("pad ")),
        "capture:\n{text:?}"
    );

    let one_line = CaptureOpts {
        start: Some(0),
        end: Some(0),
        ..CaptureOpts::default()
    };
    let text = tmux
        .capture("bdm-cap", &one_line)
        .await
        .expect("capture -S -E");
    assert_eq!(text.lines().count(), 1, "capture:\n{text:?}");
}

#[tokio::test]
async fn resize_window_changes_pane_size() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    tmux.new_session(&spec("bdm-size", dir.path(), &["cat", "-u"]))
        .await
        .expect("new session");
    tmux.resize_window("bdm-size", 132, 41)
        .await
        .expect("resize");
    let size = tmux
        .display("bdm-size", "#{pane_width}x#{pane_height} #{window-size}")
        .await
        .expect("display");
    assert_eq!(size, "132x41 manual");
    let panes = tmux.list_panes().await.expect("list panes");
    assert_eq!(
        (
            pane(&panes, "bdm-size").width,
            pane(&panes, "bdm-size").height
        ),
        (132, 41)
    );
}

#[tokio::test]
async fn duplicate_session_keeps_existing_options() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    let mut first = spec("bdm-dup", dir.path(), &["cat", "-u"]);
    first.user_options = vec![(OPTION_BEAD.to_owned(), "first".to_owned())];
    tmux.new_session(&first).await.expect("first session");

    let mut second = first.clone();
    second.user_options = vec![(OPTION_BEAD.to_owned(), "second".to_owned())];
    let result = tmux.new_session(&second).await;
    assert!(
        matches!(&result, Err(TmuxError::DuplicateSession(name)) if name == "bdm-dup"),
        "{result:?}"
    );
    let panes = tmux.list_panes().await.expect("list panes");
    assert_eq!(panes.len(), 1);
    assert_eq!(pane(&panes, "bdm-dup").bead.as_deref(), Some("first"));
}

#[tokio::test]
async fn invalid_arguments_are_rejected_before_tmux_runs() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    let good = spec("bdm-ok", dir.path(), &["cat"]);

    let mut cases = Vec::new();
    cases.push(NewSession {
        cwd: dir.path().join("missing"),
        ..good.clone()
    });
    cases.push(NewSession {
        argv: Vec::new(),
        ..good.clone()
    });
    for name in ["", "bdm-a.b", "bdm-a:b", "=bdm", "bdm #{x}"] {
        cases.push(NewSession {
            name: name.to_owned(),
            ..good.clone()
        });
    }
    cases.push(NewSession {
        env: vec![("A=B".to_owned(), "c".to_owned())],
        ..good.clone()
    });
    cases.push(NewSession {
        user_options: vec![("remain-on-exit".to_owned(), "off".to_owned())],
        ..good.clone()
    });
    for case in cases {
        let result = tmux.new_session(&case).await;
        assert!(
            matches!(result, Err(TmuxError::InvalidArgument(_))),
            "{case:?}: {result:?}"
        );
    }
    let result = tmux.has_session("bdm.x").await;
    assert!(
        matches!(result, Err(TmuxError::InvalidArgument(_))),
        "{result:?}"
    );
    assert!(tmux.list_panes().await.expect("list panes").is_empty());
}

#[tokio::test]
async fn unknown_error_is_failed_with_stderr() {
    let server = TestServer::new();
    let dir = temp_dir();
    server
        .tmux
        .new_session(&spec("bdm-fail", dir.path(), &["cat", "-u"]))
        .await
        .expect("new session");
    let result = server
        .tmux
        .set_option("bdm-fail", "no-such-option", "x")
        .await;
    match result {
        Err(TmuxError::Failed {
            args,
            status,
            stderr,
        }) => {
            assert!(args.contains(&"no-such-option".to_owned()), "{args:?}");
            assert_eq!(status, Some(1));
            assert!(!stderr.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn kill_server_stops_all_sessions() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    for name in ["bdm-k1", "bdm-k2"] {
        tmux.new_session(&spec(name, dir.path(), &["cat", "-u"]))
            .await
            .expect("new session");
    }
    assert_eq!(tmux.list_panes().await.expect("list panes").len(), 2);
    tmux.kill_server().await.expect("kill server");
    assert!(tmux.list_panes().await.expect("list panes").is_empty());
    tmux.kill_server().await.expect("kill server again");
}

#[test]
fn attach_command_uses_exact_target_without_tmux_env() {
    let command = Tmux::new("bdm-sock")
        .with_config_file("/dev/null")
        .attach_command("bdm-a_1");
    assert_eq!(command.get_program(), "tmux");
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(
        args,
        [
            "-L",
            "bdm-sock",
            "-f",
            "/dev/null",
            "attach-session",
            "-t",
            "=bdm-a_1"
        ]
    );
    let removed: Vec<_> = command
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .map(|(key, _)| key)
        .collect();
    assert!(removed.contains(&"TMUX".as_ref()), "{removed:?}");
    assert!(removed.contains(&"TMUX_PANE".as_ref()), "{removed:?}");
}

#[tokio::test]
async fn slow_tmux_gives_timeout() {
    let dir = temp_dir();
    let slow = write_script(dir.path(), "slow-tmux", "sleep 10");
    let tmux = Tmux::new("bdm-unused")
        .with_binary(slow)
        .with_timeout(Duration::from_millis(200));
    let started = Instant::now();
    let result = tmux.list_panes().await;
    assert!(
        matches!(&result, Err(TmuxError::Timeout { .. })),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn missing_binary_gives_not_installed() {
    let tmux = Tmux::new("bdm-unused").with_binary("/nonexistent/tmux");
    assert!(matches!(tmux.version().await, Err(TmuxError::NotInstalled)));
    assert!(matches!(
        tmux.list_panes().await,
        Err(TmuxError::NotInstalled)
    ));
}

/// Waits for the next control event that `pick` accepts. Output events go
/// into `output`.
async fn wait_event<T>(
    client: &mut ControlClient,
    output: &mut Vec<u8>,
    mut pick: impl FnMut(&ControlEvent, &[u8]) -> Option<T>,
) -> T {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let event = tokio::time::timeout_at(deadline, client.next_event())
            .await
            .unwrap_or_else(|_| panic!("timeout, output: {:?}", String::from_utf8_lossy(output)));
        if let ControlEvent::Output { data, .. } = &event {
            output.extend_from_slice(data);
        }
        if let Some(value) = pick(&event, output) {
            return value;
        }
    }
}

async fn wait_screen(client: &mut ControlClient, output: &mut Vec<u8>) -> ScreenCapture {
    client.request_screen().await.expect("request a screen");
    wait_event(client, output, |event, _| match event {
        ControlEvent::Screen(result) => Some(result.clone().expect("a screen")),
        ControlEvent::Exit(reason) => panic!("the client ended: {reason:?}"),
        _ => None,
    })
    .await
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[tokio::test]
async fn control_client_streams_output_screens_and_layout_changes() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    let script = write_script(
        dir.path(),
        "colors.sh",
        r#"printf 'ready\n'
while IFS= read -r line; do printf '\033[32m%s\033[0m \346\274\242\345\255\227 \\\n' "$line"; done"#,
    );
    let script = script.to_str().expect("utf-8 path");
    tmux.new_session(&spec("c", dir.path(), &[script]))
        .await
        .expect("new session");
    wait_for_capture(tmux, "c", CaptureOpts::default(), |text| {
        text.contains("ready")
    })
    .await;

    let mut client = tmux.control("c").await.expect("control client");
    assert_eq!(client.session(), "c");
    let mut output = Vec::new();
    let screen = wait_screen(&mut client, &mut output).await;
    assert!(screen.text.starts_with("ready"), "{:?}", screen.text);
    assert_eq!(screen.text.lines().count(), 24);
    assert_eq!((screen.state.width, screen.state.height), (80, 24));
    assert!(screen.state.pane_id.starts_with('%'));
    assert_eq!((screen.state.cursor.x, screen.state.cursor.y), (0, 1));
    assert!(!screen.state.alternate && !screen.state.dead);
    assert_eq!(screen.state.scroll_region, (0, 23));

    // The control client does not make the session attached.
    let panes = tmux.list_panes().await.expect("list panes");
    assert!(!pane(&panes, "c").attached);

    // A control client does not stop the input of other tmux processes.
    send_line(tmux, "c", "hello").await;
    let expected = "\x1b[32mhello\x1b[0m 漢字 \\".as_bytes();
    wait_event(&mut client, &mut output, |_, output| {
        contains(output, expected).then_some(())
    })
    .await;
    let screen = wait_screen(&mut client, &mut output).await;
    assert!(screen.text.contains("漢字 \\"), "{:?}", screen.text);
    assert!(screen.text.contains("\x1b[32mhello"), "{:?}", screen.text);

    tmux.resize_window("c", 60, 20).await.expect("resize");
    wait_event(&mut client, &mut output, |event, _| {
        (*event == ControlEvent::LayoutChange).then_some(())
    })
    .await;
    let screen = wait_screen(&mut client, &mut output).await;
    assert_eq!((screen.state.width, screen.state.height), (60, 20));

    tmux.kill_session("c").await.expect("kill session");
    wait_event(&mut client, &mut output, |event, _| {
        matches!(event, ControlEvent::Exit(_)).then_some(())
    })
    .await;
    assert!(matches!(
        client.next_event().await,
        ControlEvent::Exit(None)
    ));
}

#[tokio::test]
async fn control_client_never_starts_a_server() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let err = tmux.control("nope").await.expect_err("no server");
    assert!(matches!(err, TmuxError::NoServer), "{err:?}");
    assert!(tmux.list_panes().await.expect("list panes").is_empty());
    assert!(
        socket_path(&server.socket).is_none_or(|path| !path.exists()),
        "the control client started a server"
    );

    let dir = temp_dir();
    tmux.new_session(&spec("other", dir.path(), &["sleep", "30"]))
        .await
        .expect("new session");
    let err = tmux.control("nope").await.expect_err("no session");
    assert!(
        matches!(err, TmuxError::NoSession(ref name) if name == "nope"),
        "{err:?}"
    );
    // A prefix of a session name does not attach.
    let err = tmux.control("oth").await.expect_err("a prefix");
    assert!(matches!(err, TmuxError::NoSession(_)), "{err:?}");
    let err = tmux.control("a:b").await.expect_err("bad name");
    assert!(matches!(err, TmuxError::InvalidArgument(_)), "{err:?}");
}

#[tokio::test]
async fn attached_counts_only_clients_that_are_not_in_control_mode() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    tmux.new_session(&spec("a", dir.path(), &["sleep", "30"]))
        .await
        .expect("new session");
    let _first = tmux.control("a").await.expect("control client");
    let _second = tmux.control("a").await.expect("second control client");
    let panes = tmux.list_panes().await.expect("list panes");
    assert!(!pane(&panes, "a").attached);
    // tmux itself counts the control clients.
    let count = tmux
        .display("a", "#{session_attached}")
        .await
        .expect("display");
    assert_eq!(count, "2");
}

/// Expands `format` for the current pane of `name` until `check` accepts it.
async fn wait_for_display(
    tmux: &Tmux,
    name: &str,
    format: &str,
    check: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let value = tmux.display(name, format).await.expect("display");
        if check(&value) {
            return value;
        }
        assert!(Instant::now() < deadline, "timeout, last value: {value}");
        tokio::time::sleep(POLL).await;
    }
}

#[tokio::test]
async fn shell_session_runs_in_its_directory_and_ends_with_its_shell() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    let real = dir.path().canonicalize().expect("canonical path");
    let path = real.to_str().expect("UTF-8 path");
    let shell = |name: &str, cwd: &Path| NewShell {
        name: name.to_owned(),
        cwd: cwd.to_path_buf(),
        width: 70,
        height: 20,
        user_options: vec![
            (OPTION_TERMINAL.to_owned(), "0123456789abcdef".to_owned()),
            (OPTION_BEAD.to_owned(), "a.1".to_owned()),
            (OPTION_WORKDIR.to_owned(), path.to_owned()),
        ],
    };
    tmux.new_shell_session(&shell("bdmsh-x", dir.path()))
        .await
        .expect("new shell session");
    wait_for_display(tmux, "bdmsh-x", "#{pane_current_path}", |value| {
        value == path
    })
    .await;
    assert_eq!(
        tmux.display("bdmsh-x", "#{window_width}x#{window_height}")
            .await
            .expect("size"),
        "70x20"
    );
    let panes = tmux.list_panes().await.expect("list");
    let pane = pane(&panes, "bdmsh-x");
    assert_eq!(pane.terminal.as_deref(), Some("0123456789abcdef"));
    assert_eq!(pane.bead.as_deref(), Some("a.1"));
    assert_eq!(pane.workdir.as_deref(), Some(path));
    assert_eq!(pane.project, None);
    assert!(pane.created.is_some_and(|created| created > 0));
    assert!(pane.command.is_some(), "{pane:?}");
    assert_eq!(pane.custom_name, None);
    for (value, expected) in [("Web |~| app; x", Some("Web |~| app; x")), ("", None)] {
        tmux.set_option("bdmsh-x", OPTION_CUSTOM_NAME, value)
            .await
            .expect("set the custom name");
        let listed = tmux.list_panes().await.expect("list");
        let named = listed.iter().find(|pane| pane.session_name == "bdmsh-x");
        assert_eq!(named.and_then(|p| p.custom_name.as_deref()), expected);
    }

    let err = tmux
        .new_shell_session(&shell("bdmsh-x", dir.path()))
        .await
        .expect_err("the session exists");
    assert!(matches!(err, TmuxError::DuplicateSession(_)), "{err:?}");
    let err = tmux
        .new_shell_session(&shell("bdmsh-y", &dir.path().join("missing")))
        .await
        .expect_err("no directory");
    assert!(matches!(err, TmuxError::InvalidArgument(_)), "{err:?}");

    send_line(tmux, "bdmsh-x", "sleep 30").await;
    wait_for_panes(tmux, |panes| {
        panes
            .iter()
            .any(|pane| pane.session_name == "bdmsh-x" && pane.command.as_deref() == Some("sleep"))
    })
    .await;
    tmux.send_keys("bdmsh-x", &["C-c"]).await.expect("send C-c");
    send_line(tmux, "bdmsh-x", "exit").await;
    wait_for_panes(tmux, |panes| {
        panes.iter().all(|pane| pane.session_name != "bdmsh-x")
    })
    .await;
}

#[tokio::test]
async fn outer_tmux_opens_a_window_in_the_session_of_its_pane() {
    let server = TestServer::new();
    let tmux = &server.tmux;
    let dir = temp_dir();
    for name in ["one", "two"] {
        tmux.new_session(&spec(name, dir.path(), &["sleep", "30"]))
            .await
            .expect("new session");
    }
    let socket = tmux.display("one", "#{socket_path}").await.expect("socket");
    let pane = tmux.display("one", "#{pane_id}").await.expect("pane id");
    let outer = OuterTmux::new(format!("{socket},1,0").into(), Some(pane.into()));
    let work = temp_dir();
    let real = work.path().canonicalize().expect("canonical path");
    outer
        .new_window(work.path(), "w#{pane_id}")
        .await
        .expect("new window");

    let expected = format!("2|w__pane_id_|{}", real.display());
    let format = "#{session_windows}|#{window_name}|#{pane_current_path}";
    wait_for_display(tmux, "one", format, |value| value == expected).await;
    let windows = tmux
        .display("two", "#{session_windows}")
        .await
        .expect("display");
    assert_eq!(windows, "1");
    let err = outer
        .new_window(&work.path().join("missing"), "x")
        .await
        .expect_err("no directory");
    assert!(matches!(err, TmuxError::InvalidArgument(_)), "{err:?}");
}
