//! The ssh key, the ssh config and the login of the user `agent` in the VM.

use std::ffi::{OsStr, OsString};
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use super::lima::failure;
use super::{AGENT_USER, Instance, VmError, VmFiles};
use crate::error::CoreError;
use crate::fsutil::atomic_write;

/// The time limit of `ssh-keygen`.
const KEYGEN_TIMEOUT: Duration = Duration::from_secs(30);

/// The file in the VM with the Claude Code token of `agent`, mode 600.
pub const TOKEN_FILE: &str = "/home/agent/.config/bdm/claude-token";

/// The command of `bdm vm login` in the VM. It is a fixed text: ssh gives
/// the command to the shell of `agent`, so no value of the configuration
/// goes into it. The token goes from the terminal into the file and does
/// not go to the host.
pub const LOGIN_SCRIPT: &str = "set -eu
umask 077
token_file=/home/agent/.config/bdm/claude-token
/home/agent/.local/bin/claude setup-token
printf '%s' 'Paste the token that claude setup-token showed, then press Enter: '
IFS= read -r -s token
printf '\\n'
if [ -z \"$token\" ]; then echo 'bdm vm login: no token. Nothing changed.' >&2; exit 1; fi
mkdir -p /home/agent/.config/bdm
chmod 700 /home/agent/.config/bdm
printf '%s\\n' \"$token\" > \"$token_file.tmp\"
chmod 600 \"$token_file.tmp\"
mv -f \"$token_file.tmp\" \"$token_file\"
echo \"bdm vm login: the token is in $token_file (mode 600).\"
";

/// Makes the ed25519 key of `agent` with `ssh-keygen` when the private key
/// does not exist, and returns the public key line. `program` is
/// `ssh-keygen`, for example a name on the `PATH`.
pub async fn ensure_key(program: &OsStr, files: &VmFiles) -> Result<String, VmError> {
    let key = files.ssh_key();
    let public = files.ssh_public_key();
    if !key.exists() {
        // ssh-keygen asks before it replaces a file.
        remove_optional(&public)?;
        let comment = format!("bdm-vm-{}", files.name());
        let args: Vec<&OsStr> = vec![
            OsStr::new("-q"),
            OsStr::new("-t"),
            OsStr::new("ed25519"),
            OsStr::new("-N"),
            OsStr::new(""),
            OsStr::new("-C"),
            OsStr::new(&comment),
            OsStr::new("-f"),
            key.as_os_str(),
        ];
        run_keygen(program, &args).await?;
    }
    let text = std::fs::read_to_string(&public).map_err(|source| CoreError::Io {
        op: "read",
        path: public.clone(),
        source,
    })?;
    public_key_line(&text).ok_or(VmError::PublicKey(public))
}

async fn run_keygen(program: &OsStr, args: &[&OsStr]) -> Result<(), VmError> {
    let error = |message: String| VmError::Command {
        program: program.to_string_lossy().into_owned(),
        args: args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect(),
        message,
    };
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match tokio::time::timeout(KEYGEN_TIMEOUT, command.output()).await {
        Err(_) => Err(error(format!(
            "did not finish in {}s",
            KEYGEN_TIMEOUT.as_secs()
        ))),
        Ok(Err(err)) => Err(error(err.to_string())),
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => Err(error(failure(&output.stderr, output.status))),
    }
}

fn remove_optional(path: &Path) -> Result<(), VmError> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(CoreError::Io {
            op: "remove",
            path: path.to_path_buf(),
            source: err,
        }
        .into()),
        _ => Ok(()),
    }
}

/// The line of an ed25519 public key file: `ssh-ed25519`, the key in
/// base64, and a comment of printable characters. Else `None`.
fn public_key_line(text: &str) -> Option<String> {
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.chars().any(char::is_control) {
        return None;
    }
    let mut parts = line.splitn(3, ' ');
    let kind = parts.next()?;
    let key = parts.next()?;
    let base64 = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=');
    (kind == "ssh-ed25519" && !key.is_empty() && key.chars().all(base64)).then(|| line.to_owned())
}

/// The ssh config for `agent` in the VM. The host alias is the name of the
/// VM. The VM gets a new host key at each `bdm vm init`, and its ssh port
/// is on a loopback address, so the config does not keep host keys, as the
/// ssh config of Lima.
pub fn ssh_config(files: &VmFiles, instance: &Instance) -> Result<String, VmError> {
    let no_port = || VmError::NoSshPort(files.name().to_owned());
    let (address, port) = instance.ssh_endpoint().ok_or_else(no_port)?;
    let address: IpAddr = address.parse().map_err(|_| no_port())?;
    let identity = config_path(&files.ssh_key())?;
    let name = files.name();
    Ok(format!(
        "# The ssh config of the user {AGENT_USER} in the Lima VM {name}. bdm writes it\n\
         # after each start of the VM. Use: ssh -F <this file> {name}\n\
         Host {name}\n\
         \x20 HostName {address}\n\
         \x20 Port {port}\n\
         \x20 User {AGENT_USER}\n\
         \x20 IdentityFile {identity}\n\
         \x20 IdentitiesOnly yes\n\
         \x20 IdentityAgent none\n\
         \x20 PreferredAuthentications publickey\n\
         \x20 BatchMode yes\n\
         \x20 ForwardAgent no\n\
         \x20 ForwardX11 no\n\
         \x20 StrictHostKeyChecking no\n\
         \x20 UserKnownHostsFile /dev/null\n\
         \x20 LogLevel ERROR\n"
    ))
}

/// A path for the ssh config: in double quotes, with `%` as `%%`, because
/// ssh expands `%` tokens. ssh has no escape for `"`, so a path with `"`
/// or a control character is an error.
fn config_path(path: &Path) -> Result<String, VmError> {
    let bad = |reason: &str| VmError::SshConfigPath {
        path: path.to_path_buf(),
        reason: reason.to_owned(),
    };
    let text = path.to_str().ok_or_else(|| bad("it is not valid UTF-8"))?;
    if !path.is_absolute() {
        return Err(bad("it is not absolute"));
    }
    if text.contains('"') || text.chars().any(char::is_control) {
        return Err(bad("it has a \" or a control character"));
    }
    Ok(format!("\"{}\"", text.replace('%', "%%")))
}

/// Writes the ssh config of `instance` with the mode 600 and returns its
/// path.
pub fn write_ssh_config(files: &VmFiles, instance: &Instance) -> Result<PathBuf, VmError> {
    let text = ssh_config(files, instance)?;
    let path = files.ssh_config();
    atomic_write(&path, text.as_bytes())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|source| {
        CoreError::Io {
            op: "set the mode of",
            path: path.clone(),
            source,
        }
    })?;
    Ok(path)
}

/// The arguments of `ssh` for `bdm vm login`: a terminal, the ssh config,
/// the host alias and [`LOGIN_SCRIPT`].
pub fn login_args(files: &VmFiles) -> Vec<OsString> {
    vec![
        OsString::from("-F"),
        files.ssh_config().into_os_string(),
        OsString::from("-t"),
        OsString::from("--"),
        OsString::from(files.name()),
        OsString::from(LOGIN_SCRIPT),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;

    fn instance(port: u16) -> Instance {
        serde_json::from_str(&format!(
            "{{\"name\":\"bdm\",\"status\":\"Running\",\"sshAddress\":\"127.0.0.1\",\"sshLocalPort\":{port}}}"
        ))
        .unwrap()
    }

    #[test]
    fn the_ssh_config_quotes_the_key_path() {
        let files = VmFiles::new(
            &Paths::new("/c", "/Users/a b/Library/Application Support/bdm 100%"),
            "bdm",
        );
        insta::assert_snapshot!("ssh_config", ssh_config(&files, &instance(60022)).unwrap());
        assert!(matches!(
            ssh_config(&files, &instance(0)),
            Err(VmError::NoSshPort(_))
        ));
        let quote = VmFiles::new(&Paths::new("/c", "/d\"x"), "bdm");
        assert!(matches!(
            ssh_config(&quote, &instance(22)),
            Err(VmError::SshConfigPath { .. })
        ));
        let line = VmFiles::new(&Paths::new("/c", "/d\nHost *"), "bdm");
        assert!(matches!(
            ssh_config(&line, &instance(22)),
            Err(VmError::SshConfigPath { .. })
        ));
    }

    #[test]
    fn the_public_key_is_one_ed25519_line() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA+b/c= bdm-vm-bdm";
        assert_eq!(public_key_line(&format!("{key}\n")).as_deref(), Some(key));
        assert_eq!(
            public_key_line("ssh-ed25519 AAAA").as_deref(),
            Some("ssh-ed25519 AAAA")
        );
        for bad in [
            "ssh-rsa AAAA x\n",
            "ssh-ed25519 AA'AA x\n",
            "ssh-ed25519  x\n",
            "ssh-ed25519 AAAA x\nssh-ed25519 BBBB y\n",
            "",
        ] {
            assert_eq!(public_key_line(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_login_runs_the_fixed_script_through_the_ssh_config() {
        let files = VmFiles::new(&Paths::new("/c", "/d"), "bdm");
        let args = login_args(&files);
        let args: Vec<&str> = args.iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args[..5], ["-F", "/d/vm/bdm/ssh_config", "-t", "--", "bdm"]);
        assert_eq!(args[5], LOGIN_SCRIPT);
        assert!(LOGIN_SCRIPT.contains(&format!("token_file={TOKEN_FILE}\n")));
        assert!(LOGIN_SCRIPT.starts_with("set -eu\numask 077\n"));
        assert!(LOGIN_SCRIPT.contains("/home/agent/.local/bin/claude setup-token\n"));
    }

    /// A fake `ssh-keygen` that writes its arguments to `<dir>/keygen.log`
    /// and writes the key files of `-f`.
    fn fake_keygen(dir: &Path) -> PathBuf {
        let script = dir.join("ssh-keygen");
        std::fs::write(
            &script,
            "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\"; done >> \"$(dirname \"$0\")/keygen.log\"\n\
             while [ $# -gt 0 ]; do if [ \"$1\" = -f ]; then f=\"$2\"; fi; shift; done\n\
             echo private > \"$f\"\necho 'ssh-ed25519 AAAAFAKE bdm-vm-bdm' > \"$f.pub\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[tokio::test]
    async fn ensure_key_makes_the_key_once() {
        let tmp = tempfile::tempdir().unwrap();
        let keygen = fake_keygen(tmp.path());
        let files = VmFiles::new(&Paths::new("/c", tmp.path().join("data dir")), "bdm");
        files.make_dir().unwrap();
        std::fs::write(files.ssh_public_key(), "stale").unwrap();
        let key = ensure_key(keygen.as_os_str(), &files).await.unwrap();
        assert_eq!(key, "ssh-ed25519 AAAAFAKE bdm-vm-bdm");
        assert_eq!(ensure_key(keygen.as_os_str(), &files).await.unwrap(), key);
        let log = std::fs::read_to_string(tmp.path().join("keygen.log")).unwrap();
        assert_eq!(
            log,
            format!(
                "[-q][-t][ed25519][-N][][-C][bdm-vm-bdm][-f][{}]",
                files.ssh_key().display()
            )
        );
        std::fs::write(files.ssh_public_key(), "ssh-rsa AAAA x\n").unwrap();
        assert!(matches!(
            ensure_key(keygen.as_os_str(), &files).await,
            Err(VmError::PublicKey(_))
        ));
    }

    #[tokio::test]
    async fn write_ssh_config_gives_the_mode_600() {
        let tmp = tempfile::tempdir().unwrap();
        let files = VmFiles::new(&Paths::new("/c", tmp.path()), "bdm");
        files.make_dir().unwrap();
        let path = write_ssh_config(&files, &instance(60022)).unwrap();
        assert_eq!(path, files.ssh_config());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("  Port 60022\n")
        );
    }
}
