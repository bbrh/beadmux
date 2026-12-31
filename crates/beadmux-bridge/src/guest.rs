//! The commands for the guest.
//!
//! The host sends one of the fixed scripts and the directories. A directory is
//! always an argument of `sh` in the guest and never a part of a script.

use std::process::ExitStatus;

use crate::config::GuestDirectory;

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

/// Between the outputs of the two commands of a check: `RS`, which no JSON text
/// contains. It tells that the first output is complete.
pub(crate) const SEPARATOR: u8 = 0x1e;

const NO_DIRECTORY: i32 = 97;
const NO_BDM: i32 = 98;
const BDM_FAILED: i32 = 100;
const BDM_FAILED_MAX: i32 = 120;

/// The operations in the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    /// The agents of the project in the directory, then its bead counts.
    Status,
    /// The resources of the machine, once for each directory, then the usage
    /// limits of its logins.
    Machine,
    Bdm,
    Shell,
}

impl Operation {
    /// The command in the guest, for a message. The first one of a check.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Status => "bdm ls --json",
            Self::Machine => "bdm resources --json",
            Self::Bdm => "bdm",
            Self::Shell => "the shell",
        }
    }

    /// The second command of a check, after [`SEPARATOR`].
    pub(crate) fn second_name(self) -> Option<&'static str> {
        match self {
            Self::Status => Some("bdm beads --json"),
            Self::Machine => Some("bdm capacity --json"),
            Self::Bdm | Self::Shell => None,
        }
    }
}

/// The arguments that run `operation` with `directories`:
/// `sh -c <script> ...`. All operations but `Machine` use one directory.
pub(crate) fn command(operation: Operation, directories: &[GuestDirectory]) -> [String; 5] {
    // The trap keeps `sh` until the program ends. The program gets the
    // default action of the signals again.
    //
    // The startup files can print text. For a status request it goes to
    // stderr, and descriptor 3 is the true stdout. The same applies to a
    // machine.
    //
    // `--cached` keeps the check short and asks no provider. The count of the
    // agents needs a project, so the first directory that exists gives it.
    let enter = format!("d=$1; {EXPAND}{ENTER}");
    let (redirect, script) = match operation {
        Operation::Status => (
            " 3>&1 1>&2",
            format!(
                r#"{enter}{FIND_BDM}bdm ls --json 1>&3 3>&- || {{ {REPORT}; }}; printf '\036' >&3; bdm beads --json 1>&3 3>&-; {REPORT}"#
            ),
        ),
        Operation::Machine => (
            " 3>&1 1>&2",
            format!(
                r#"cd /; {FIND_BDM}for d in "$@"; do {EXPAND}bdm resources --json -C "$d" 1>&3 3>&- || {{ {REPORT}; }}; done; printf '\036' >&3; for d in "$@"; do {EXPAND}[ -d "$d" ] && break; done; bdm capacity --json --cached -C "$d" 1>&3 3>&-; {REPORT}"#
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
