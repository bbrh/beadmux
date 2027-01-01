//! The commands for the guest.
//!
//! The host sends one of the fixed scripts and the directories. A directory is
//! always an argument of `sh` in the guest and never a part of a script.

use std::process::ExitStatus;

use crate::config::GuestDirectory;
use crate::transport::{LimitsFrom, RunsFrom};

/// Sets the environment of the login shell of the user, then runs the command
/// `$1` in it. That environment has `bdm` on `PATH` (see
/// `scripts/machine/README.md`). The account gives the shell, because a value
/// of `SHELL` can come from the host. A shell without the usual `-l -c` is
/// replaced by `sh`.
///
/// A caller can add a redirection to the end.
const LOGIN: &str = r#"s=$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f7); if [ -x "$s" ]; then SHELL=$s; elif [ -x "$SHELL" ]; then :; else SHELL=/bin/sh; fi; export SHELL; case ${SHELL##*/} in bash|dash|fish|ksh|sh|zsh) s=$SHELL;; *) s=/bin/sh;; esac; exec "$s" -l -c "$1""#;

/// Makes a path of the argument in `d`.
const EXPAND: &str =
    r#"d=${d#dir:}; case $d in "~/"*) [ -n "$HOME" ] || exit 97; d=$HOME/${d#"~/"};; esac; "#;

/// Goes to the directory in `d` or stops. A failure must not run a program in
/// a different directory.
const ENTER: &str = r#"cd "$d" 2>/dev/null || exit 97; "#;

/// Adds the directories of the machine README when the startup files of the
/// login shell do not.
const FIND_BDM: &str = r#"command -v bdm >/dev/null 2>&1 || PATH=$PATH:$HOME/.local/bin:$HOME/.cargo/bin; command -v bdm >/dev/null 2>&1 || exit 98; "#;

/// Makes the exit code of `bdm` different from a code of the connection tool.
const REPORT: &str =
    r#"c=$?; [ $c -eq 0 ] && exit 0; [ $c -le 20 ] && exit $((100 + c)); exit 100"#;

/// Between the parts of the output of a status request: `RS`, which no JSON
/// text contains. The parts are the agents, the bead counts, the exit code of
/// the counts, the runs, the exit code of the runs and the voyages. It tells that
/// the part before it is complete.
pub(crate) const SEPARATOR: u8 = 0x1e;

/// The exit code of `bdm` for a command that it does not know.
pub(crate) const UNKNOWN_COMMAND: i32 = 2;

const NO_DIRECTORY: i32 = 97;
const NO_BDM: i32 = 98;
const BDM_FAILED: i32 = 100;
/// The largest exit code of `bdm` itself. A larger one is of a signal.
pub(crate) const BDM_CODE_MAX: i32 = 20;
const BDM_FAILED_MAX: i32 = BDM_FAILED + BDM_CODE_MAX;

/// The operations in the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    /// The agents of the project in the directory, then its bead counts and its
    /// runs.
    Status(RunsFrom),
    /// The resources of the machine, once for each directory.
    Resources,
    /// The usage limits of the logins of the machine.
    Capacity(LimitsFrom),
    Bdm,
    Shell,
}

impl Operation {
    /// The command in the guest, for a message.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Status(_) => "bdm ls --json",
            Self::Resources => "bdm resources --json",
            Self::Capacity(_) => "bdm capacity --json",
            Self::Bdm => "bdm",
            Self::Shell => "the shell",
        }
    }
}

/// The arguments that run `operation` with `directories`:
/// `sh -c <script> ...`. `Resources` uses all directories, `Capacity`
/// uses the first one that exists, and each other operation has only one.
pub(crate) fn command(operation: Operation, directories: &[GuestDirectory]) -> [String; 5] {
    // The trap keeps `sh` until the program ends. The program gets the
    // default action of the signals again.
    //
    // The startup files can print text. For a status request it goes to
    // stderr, and descriptor 3 is the true stdout. The same applies to the
    // resources and to the limits.
    let enter = format!("d=$1; {EXPAND}{ENTER}");
    let (redirect, script) = match operation {
        // Only a guest that does not know the runs gives its voyages.
        Operation::Status(from) => (
            " 3>&1 1>&2",
            format!(
                r#"{enter}{FIND_BDM}bdm ls --json 1>&3 3>&- || {{ {REPORT}; }}; printf '\036' >&3; bdm beads --json 1>&3 3>&-; printf '\036%s\036' $? >&3; {runs}; printf '\036%s\036' $c >&3; [ $c -eq {UNKNOWN_COMMAND} ] || exit 0; {voyages}; {REPORT}"#,
                runs = match from {
                    RunsFrom::Any => "bdm run summary --json 1>&3 3>&-; c=$?".to_owned(),
                    RunsFrom::Voyages | RunsFrom::Nothing => format!("c={UNKNOWN_COMMAND}"),
                },
                voyages = match from {
                    RunsFrom::Any | RunsFrom::Voyages =>
                        "bdm course summary --json 1>&3 3>&-".to_owned(),
                    RunsFrom::Nothing => format!("(exit {UNKNOWN_COMMAND})"),
                }
            ),
        ),
        Operation::Resources => (
            " 3>&1 1>&2",
            format!(
                r#"cd /; {FIND_BDM}for d in "$@"; do {EXPAND}bdm resources --json -C "$d" 1>&3 3>&- || {{ {REPORT}; }}; done; exit 0"#
            ),
        ),
        // The count of the agents needs a project, but the limits do not.
        Operation::Capacity(from) => (
            " 3>&1 1>&2",
            format!(
                r#"cd /; {FIND_BDM}for d in "$@"; do {EXPAND}[ -d "$d" ] && break; done; bdm capacity --json{} -C "$d" 1>&3 3>&-; {REPORT}"#,
                match from {
                    LimitsFrom::Store => " --cached",
                    LimitsFrom::Providers => "",
                }
            ),
        ),
        Operation::Bdm => (
            "",
            format!("{enter}{FIND_BDM}trap : INT QUIT; bdm; {REPORT}"),
        ),
        // The exit code of a shell is that of the last command in it.
        Operation::Shell => ("", format!(r#"{enter}trap : INT QUIT; "$SHELL"; exit 0"#)),
    };
    // OrbStack can translate an argument that is a macOS path. The prefix
    // prevents this.
    let directories: String = directories
        .iter()
        .map(|directory| format!(" {}", quote(&format!("dir:{directory}"))))
        .collect();
    [
        "sh".to_owned(),
        "-c".to_owned(),
        format!("{LOGIN}{redirect}"),
        "sh".to_owned(),
        format!("exec sh -c {} sh{directories}", quote(&script)),
    ]
}

/// Joins `args` to one line for the login shell of the guest.
pub(crate) fn shell_line(args: &[String]) -> String {
    let words: Vec<_> = args.iter().map(|arg| quote(arg)).collect();
    words.join(" ")
}

/// Quotes one word for POSIX shells, fish and csh. In single quotes, fish
/// reads `\` and csh reads `!`, so these characters stay out of the quotes.
fn quote(word: &str) -> String {
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for c in word.chars() {
        if matches!(c, '\'' | '\\' | '!') {
            quoted.push_str("'\\");
            quoted.push(c);
            quoted.push('\'');
        } else {
            quoted.push(c);
        }
    }
    quoted.push('\'');
    quoted
}

/// The end of a command from [`command`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Done,
    Failed(Failure),
    /// The script did not come to its end: the code is from the connection
    /// tool or from a startup file of the guest.
    NotReached,
}

/// A failure that the script in the guest reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    NoDirectory,
    NoBdm,
    /// `bdm` failed. The code is absent after a signal and for a code of more
    /// than 20.
    Bdm(Option<i32>),
}

impl End {
    pub(crate) fn of(status: ExitStatus) -> Self {
        match status.code() {
            Some(0) => Self::Done,
            Some(NO_DIRECTORY) => Self::Failed(Failure::NoDirectory),
            Some(NO_BDM) => Self::Failed(Failure::NoBdm),
            Some(BDM_FAILED) => Self::Failed(Failure::Bdm(None)),
            Some(code @ BDM_FAILED..=BDM_FAILED_MAX) => {
                Self::Failed(Failure::Bdm(Some(code - BDM_FAILED)))
            }
            _ => Self::NotReached,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn a_quoted_word_is_one_word_for_each_shell() {
        let word = r#"-a  'b' "c" $(id) `id` ;&|<>*?[x]{a,b} ~ #! \ \\ \' $HOME %s ü"#;
        for shell in ["sh", "bash", "zsh", "fish", "tcsh"] {
            let line = format!("printf '<%s>' {} {}", quote(word), quote(""));
            // Only sh is on each test system.
            let Ok(output) = Command::new(shell).arg("-c").arg(line).output() else {
                assert_ne!(shell, "sh");
                continue;
            };
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                format!("<{word}><>"),
                "{shell}"
            );
        }
    }
}
