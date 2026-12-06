//! `bd` in the VM uses the Dolt server of the project on the host
//! (ARCHITECTURE 8.17).
//!
//! The project database on the host uses the `bd` server mode: a Dolt
//! sql-server on the loopback address of the host. The VM reaches it at
//! `host.lima.internal:<port>`, and the firewall of the VM lets only the
//! ports of `vm.dolt_ports` through. A connection from the VM arrives at the
//! server from the loopback address, so the port gives the VM the whole
//! server, not one database. Thus `bdm` refuses a server with an account
//! without a password, for example `root`. A Dolt user of the VM has only
//! the privileges that `bd` needs on the project database. `bdm vm dolt`
//! makes this user with the `dolt` CLI of the host, and writes the `bd`
//! configuration of the project in the VM. The passwords go only through
//! the environment and the standard input of `dolt` and of `ssh`, never
//! into an argument or a file of the host.

use std::ffi::{OsStr, OsString};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::time::Duration;

use super::git::run;
use super::provision::provisioned_host_ports;
use super::quote::sh_quote;
use super::{VmError, VmFiles, VmProject};
use crate::agent::launch::BEADS_DIR_ENV;
use crate::agent::sandbox::{BdServer, PORT_FILE};
use crate::paths::workspace_hash;

/// The name of the host in the VM. Lima connects it to the loopback
/// address of the host.
pub const VM_DOLT_HOST: &str = "host.lima.internal";

/// The variable of `bd` with the path of its credentials file.
pub const BEADS_CREDENTIALS_FILE_ENV: &str = "BEADS_CREDENTIALS_FILE";

/// The file with the password of the Dolt user of the VM, in the `bd`
/// directory of the project in the VM.
const CREDENTIALS_FILE: &str = "dolt-credentials";

/// The prefix of the name of the Dolt user of the VM.
const USER_PREFIX: &str = "bdm_vm_";

/// The Dolt CLI of the host.
const DOLT: &str = "dolt";

/// The program that connects to the VM.
const SSH: &str = "ssh";

/// The time limit of the connection check of the Dolt server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The time limit of `dolt sql` and of the ssh command.
const SETUP_TIMEOUT: Duration = Duration::from_secs(60);

/// The first Dolt version that checks the global `FILE` privilege for
/// `LOAD_FILE()` and `SELECT ... INTO OUTFILE`. With an older server, each
/// user with `SELECT` can read and write files of the host as the user of
/// the server (ARCHITECTURE 8.17).
const DOLT_MIN_VERSION: [u64; 3] = [2, 7, 9];

/// The time limit of the login check with `dolt sql`.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);

/// The variable of the `dolt` CLI with the user of a connection.
const DOLT_CLI_USER_ENV: &str = "DOLT_CLI_USER";

/// The variable of the `dolt` CLI with the password of a connection.
const DOLT_CLI_PASSWORD_ENV: &str = "DOLT_CLI_PASSWORD";

/// The privileges of the Dolt user of the VM on the project database:
/// the statements of `bd` on its tables, and `EXECUTE` for `dolt_commit`
/// and the other version control procedures. Dolt refuses the procedures
/// that use a remote or a backup, and the file functions, to a user
/// without global privileges. The user gets no `TRIGGER`, `CREATE
/// ROUTINE`, `ALTER ROUTINE` or `EVENT`: a trigger or a stored procedure
/// of the user runs with the privileges of a later caller, for example
/// `root` of the host `bd`. It gets no other DDL, so `bd` in the VM cannot
/// change the schema (ARCHITECTURE 8.17).
const VM_PRIVILEGES: &str = "SELECT, INSERT, UPDATE, DELETE, EXECUTE";

/// The longest database name and project id that `bdm` accepts.
const NAME_MAX: usize = 64;

impl VmProject {
    /// `/home/agent/projects/<key>/.beads`, the `bd` directory of the
    /// project in the VM. The launch plan of a VM session sets `BEADS_DIR`
    /// to this directory.
    pub fn beads_dir(&self) -> String {
        format!("{}/.beads", self.dir())
    }

    /// `/home/agent/projects/<key>/.beads/dolt-credentials`, the
    /// credentials file of `bd` with the password of the Dolt user of the
    /// VM. The file has the mode 600, and `agent` owns it.
    pub fn dolt_credentials(&self) -> String {
        format!("{}/{CREDENTIALS_FILE}", self.beads_dir())
    }

    /// The environment of `bd` in the VM: `BEADS_DIR` and
    /// `BEADS_CREDENTIALS_FILE`. The launch plan of a VM session adds these
    /// variables.
    pub fn bd_env(&self) -> Vec<(String, String)> {
        vec![
            (BEADS_DIR_ENV.to_owned(), self.beads_dir()),
            (
                BEADS_CREDENTIALS_FILE_ENV.to_owned(),
                self.dolt_credentials(),
            ),
        ]
    }
}

/// The Dolt server of a workspace of the host in the `bd` server mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDolt {
    /// The address of the server.
    pub server: BdServer,
    /// `dolt_database` of `metadata.json`.
    pub database: Option<String>,
    /// `project_id` of `metadata.json`.
    pub project_id: Option<String>,
    /// `dolt_server_port` of `metadata.json`. The port of `server` comes
    /// from the port file first.
    pub metadata_port: Option<u16>,
}

impl HostDolt {
    /// Reads `<workspace>/metadata.json`. `None`: the embedded mode, the
    /// proxied-server mode (`bd` starts its proxy when it needs it), or no
    /// readable file.
    pub fn of_workspace(workspace: &Path) -> Option<Self> {
        let server = BdServer::of_workspace(workspace)?;
        let bytes = std::fs::read(workspace.join("metadata.json")).ok()?;
        let meta: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let field = |name: &str| {
            meta[name]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        if field("dolt_mode").is_some_and(|mode| mode.eq_ignore_ascii_case("proxied-server")) {
            return None;
        }
        let metadata_port = match &meta["dolt_server_port"] {
            serde_json::Value::Number(n) => n.as_u64(),
            serde_json::Value::String(text) => text.trim().parse().ok(),
            _ => None,
        }
        .and_then(|port| u16::try_from(port).ok());
        Some(Self {
            server,
            database: field("dolt_database"),
            project_id: field("project_id"),
            metadata_port,
        })
    }

    /// The port of the server when it is a port of `127.0.0.1` (or
    /// `localhost`), the only address that the VM reaches.
    pub fn vm_port(&self) -> Option<u16> {
        match &self.server {
            BdServer::Port { host, port }
                if loopback_ip(host) == Some(IpAddr::V4(Ipv4Addr::LOCALHOST)) =>
            {
                *port
            }
            _ => None,
        }
    }

    /// Refuses a port file `dolt-server.port` with another port than
    /// `dolt_server_port` of `metadata.json`. `bd` uses the port of the
    /// port file, but a change of one of the two files can be a mistake.
    pub fn check_port(&self) -> Result<(), VmError> {
        match (&self.server, self.metadata_port) {
            (
                BdServer::Port {
                    port: Some(file), ..
                },
                Some(metadata),
            ) if *file != metadata => Err(VmError::DoltPortMismatch {
                file: *file,
                metadata,
            }),
            _ => Ok(()),
        }
    }

    /// Connects to the server, and closes the connection. `Ok(Some(address))`:
    /// the server runs. `Ok(None)`: `bdm` does not check the server, because
    /// it is on another machine or has no port. A failed connection gives
    /// [`VmError::DoltDown`] with the command that starts the server.
    pub async fn check_running(&self) -> Result<Option<String>, VmError> {
        let (address, result, start) = match &self.server {
            BdServer::Socket(paths) => {
                let Some(path) = paths.first() else {
                    return Ok(None);
                };
                let result =
                    tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::UnixStream::connect(path))
                        .await
                        .map(|result| result.map(drop));
                (
                    path.display().to_string(),
                    result,
                    format!("`dolt sql-server --socket {}`", path.display()),
                )
            }
            BdServer::Port {
                host,
                port: Some(port),
            } => {
                let Some(ip) = loopback_ip(host) else {
                    return Ok(None);
                };
                let result = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    tokio::net::TcpStream::connect((ip, *port)),
                )
                .await
                .map(|result| result.map(drop));
                let address = match ip {
                    IpAddr::V4(v4) => format!("{v4}:{port}"),
                    IpAddr::V6(v6) => format!("[{v6}]:{port}"),
                };
                (address, result, "`bd dolt start` in the project".to_owned())
            }
            BdServer::Port { port: None, .. } => return Ok(None),
        };
        let error = match result {
            Ok(Ok(())) => return Ok(Some(address)),
            Ok(Err(err)) => err.to_string(),
            Err(_) => format!("no answer in {}s", CONNECT_TIMEOUT.as_secs()),
        };
        Err(VmError::DoltDown {
            address,
            error,
            start,
        })
    }
}

/// The IP address of a loopback host: `localhost` is `127.0.0.1`.
fn loopback_ip(host: &str) -> Option<IpAddr> {
    if host.eq_ignore_ascii_case("localhost") {
        return Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.parse::<IpAddr>().ok().filter(IpAddr::is_loopback)
}

/// The firewall of the VM of `files` lets `port` of the host through. The
/// copy of the provision script in `<data>/vm/<name>/provision.sh` tells
/// which ports the VM has. `configured` is `vm.dolt_ports`, for the hint.
pub fn check_firewall(files: &VmFiles, configured: &[u16], port: u16) -> Result<(), VmError> {
    let script = std::fs::read_to_string(files.provision_script()).unwrap_or_default();
    if provisioned_host_ports(&script).contains(&port) {
        return Ok(());
    }
    Err(VmError::DoltPortClosed {
        name: files.name().to_owned(),
        port,
        configured: configured.contains(&port),
    })
}

/// Refuses a Dolt server on `127.0.0.1:<port>` that accepts a login as
/// `root` without a password. A connection from the VM arrives from the
/// loopback address of the host, so the VM could log in as `root` too.
/// `dolt --host 127.0.0.1 --port <port> --no-tls --user root sql -q
/// "SELECT 1"` runs with an empty `DOLT_CLI_PASSWORD`. Only an access error
/// passes. A successful login gives [`VmError::DoltOpenRoot`], and each
/// other error gives [`VmError::Dolt`], because `bdm` cannot tell.
pub async fn check_root_login(port: u16) -> Result<(), VmError> {
    root_login(OsStr::new(DOLT), port).await
}

/// [`check_root_login`] with the `dolt` program `program`.
async fn root_login(program: &OsStr, port: u16) -> Result<(), VmError> {
    let mut args = connection_args(port);
    args.extend(["--user", "root", "sql", "-q", "SELECT 1"].map(OsString::from));
    let env = [(DOLT_CLI_USER_ENV, "root"), (DOLT_CLI_PASSWORD_ENV, "")];
    match run(program, &args, &env, None, LOGIN_TIMEOUT).await {
        Ok(_) => Err(VmError::DoltOpenRoot { port }),
        Err(message) if is_access_denied(&message) => Ok(()),
        Err(message) => Err(VmError::Dolt {
            action: format!("check the login as root without a password on 127.0.0.1:{port}"),
            message,
        }),
    }
}

/// True for the error of a refused login: `Access denied for user ...`
/// (MySQL error 1045) of the `dolt` CLI.
fn is_access_denied(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("access denied for user")
}

/// The global arguments of `dolt` for the server on `127.0.0.1:<port>`.
fn connection_args(port: u16) -> Vec<OsString> {
    [
        "--host".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        port.to_string(),
        "--no-tls".to_owned(),
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

/// The user of the administrator when `DOLT_CLI_USER` is not set or empty.
const DEFAULT_ADMIN_USER: &str = "root";

/// The administrator of the Dolt server for `bdm vm dolt`.
#[derive(Debug, PartialEq, Eq)]
struct DoltAdmin {
    /// `DOLT_CLI_USER`, or `root` when it is not set, empty or not UTF-8.
    /// With a password, `dolt` 2.7.9 needs a user, and it has no default.
    user: String,
    /// `DOLT_CLI_PASSWORD`, not empty.
    password: String,
}

impl DoltAdmin {
    /// The administrator of the environment of `bdm`.
    fn from_env() -> Result<Self, VmError> {
        Self::from_values(
            std::env::var_os(DOLT_CLI_USER_ENV),
            std::env::var_os(DOLT_CLI_PASSWORD_ENV),
        )
    }

    /// The administrator of the values of `DOLT_CLI_USER` and
    /// `DOLT_CLI_PASSWORD`. A password that is not set, empty or not UTF-8
    /// gives [`VmError::DoltAdminPassword`].
    fn from_values(user: Option<OsString>, password: Option<OsString>) -> Result<Self, VmError> {
        let text = |value: Option<OsString>| {
            value
                .and_then(|value| value.into_string().ok())
                .filter(|value| !value.is_empty())
        };
        let password = text(password).ok_or(VmError::DoltAdminPassword)?;
        let user = text(user).unwrap_or_else(|| DEFAULT_ADMIN_USER.to_owned());
        Ok(Self { user, password })
    }
}

/// Runs `dolt --host 127.0.0.1 --port <port> --no-tls <args>` with the
/// `dolt` program `program` as `admin`, and sends `input` on its standard
/// input. The user and the password go only into `DOLT_CLI_USER` and
/// `DOLT_CLI_PASSWORD` of the environment of `dolt`.
async fn admin_sql(
    program: &OsStr,
    port: u16,
    args: &[&str],
    admin: &DoltAdmin,
    input: &str,
) -> Result<String, String> {
    let mut argv = connection_args(port);
    argv.extend(args.iter().map(OsString::from));
    let env = [
        (DOLT_CLI_USER_ENV, admin.user.as_str()),
        (DOLT_CLI_PASSWORD_ENV, admin.password.as_str()),
    ];
    run(program, &argv, &env, Some(input.as_bytes()), SETUP_TIMEOUT).await
}

/// Replaces each password of `secrets` in `message` with `<password>`.
fn hide(message: String, secrets: &[&str]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(message, |message, secret| {
            message.replace(secret, "<password>")
        })
}

/// The output of [`VmBd::check_sql`].
#[derive(Debug, Default, PartialEq, Eq)]
struct ServerCheck {
    /// The accounts without a password, as `<user>@<host>`.
    accounts: Vec<String>,
    /// The other databases that the name of the project database matches.
    databases: Vec<String>,
    /// `dolt_version()` of the server.
    version: Option<String>,
}

impl ServerCheck {
    /// Reads the csv output of `dolt sql -r csv`.
    fn parse(output: &str) -> Self {
        let mut check = Self::default();
        for line in output.lines() {
            let line = line.trim().trim_matches('"');
            if let Some(account) = line.strip_prefix("account ") {
                check.accounts.push(account.to_owned());
            } else if let Some(database) = line.strip_prefix("database ") {
                check.databases.push(database.to_owned());
            } else if let Some(version) = line.strip_prefix("version ") {
                check.version = Some(version.trim().to_owned());
            }
        }
        check
    }
}

/// True for a Dolt version of [`DOLT_MIN_VERSION`] or later. A version
/// without three numbers is not new enough.
fn is_new_dolt(version: &str) -> bool {
    let numbers: Vec<u64> = version
        .split('.')
        .map_while(|part| part.parse().ok())
        .collect();
    numbers.len() >= 3 && numbers[..3] >= DOLT_MIN_VERSION[..]
}

/// The `bd` configuration of one project in the VM, and the Dolt user of
/// the VM for the project database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmBd {
    project: VmProject,
    user: String,
    port: u16,
    database: String,
    project_id: Option<String>,
}

impl VmBd {
    /// The configuration of `project` in the VM `vm_name` for the server
    /// `host`. The server must be a port of `127.0.0.1` (or `localhost`) on
    /// the host, because Lima connects `host.lima.internal` to this
    /// address. `metadata.json` must name the database. The database name
    /// and the project id go into SQL and into a shell script, so they can
    /// have only ASCII letters, digits, `_` and `-`.
    pub fn new(vm_name: &str, project: &VmProject, host: &HostDolt) -> Result<Self, VmError> {
        let unusable = |reason: String| VmError::DoltVm(reason);
        let port = match &host.server {
            BdServer::Socket(paths) => {
                let path = paths
                    .first()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                return Err(unusable(format!(
                    "the workspace uses the Unix socket {path}, and the VM can connect only to a \
                     TCP port of the host. Use `bd init --server --server-port <port>`"
                )));
            }
            BdServer::Port { host, port } => {
                if loopback_ip(host) != Some(IpAddr::V4(Ipv4Addr::LOCALHOST)) {
                    return Err(unusable(format!(
                        "the Dolt server is at {host}, and the VM reaches only 127.0.0.1 of the \
                         host through {VM_DOLT_HOST}"
                    )));
                }
                port.ok_or_else(|| {
                    unusable(format!(
                        "{PORT_FILE} and metadata.json of the workspace give no port. Set the \
                         port with `bd dolt set port <port>`"
                    ))
                })?
            }
        };
        let database = host.database.clone().ok_or_else(|| {
            unusable(
                "metadata.json of the workspace has no dolt_database. Set it with \
                     `bd dolt set database <name>`"
                    .to_owned(),
            )
        })?;
        if !is_plain_name(&database, '_') {
            return Err(unusable(format!(
                "the database name {database:?} is not 1 to {NAME_MAX} ASCII letters, digits, `_` \
                 and `-`"
            )));
        }
        if let Some(id) = &host.project_id
            && !is_plain_name(id, '-')
        {
            return Err(unusable(format!(
                "the project_id {id:?} of metadata.json is not 1 to {NAME_MAX} ASCII letters, \
                 digits and `-`"
            )));
        }
        let hash = workspace_hash(Path::new(&format!("{vm_name}/{}", project.key())));
        Ok(Self {
            project: project.clone(),
            user: format!("{USER_PREFIX}{hash}"),
            port,
            database,
            project_id: host.project_id.clone(),
        })
    }

    /// The project in the VM.
    pub fn project(&self) -> &VmProject {
        &self.project
    }

    /// The name of the Dolt user of the VM: `bdm_vm_` and 16 hex
    /// characters of the VM name and the project key.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The port of the Dolt server on the host.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The project database.
    pub fn database(&self) -> &str {
        &self.database
    }

    /// Makes the Dolt user of the VM with a new random password, and writes
    /// the `bd` configuration and the password in the VM of `files`. It can
    /// run again: each run gives a new password.
    ///
    /// 1. [`check_root_login`]: the server must refuse `root` without a
    ///    password.
    /// 2. `DOLT_CLI_PASSWORD` must have the password of the administrator.
    ///    `dolt` connects with it as `DOLT_CLI_USER`. When `DOLT_CLI_USER`
    ///    is not set or empty, `bdm` sets it to `root` for `dolt`.
    /// 3. `dolt --host 127.0.0.1 --port <port> --no-tls sql -r csv` reads the
    ///    SQL of [`Self::check_sql`] on its standard input. A Dolt version
    ///    older than [`DOLT_MIN_VERSION`] gives [`VmError::DoltOld`], an
    ///    account without a password gives [`VmError::DoltPasswordless`], and another
    ///    database that the name of the project database matches gives
    ///    [`VmError::DoltNameWildcard`].
    /// 4. `dolt --host 127.0.0.1 --port <port> --no-tls sql` reads the SQL
    ///    of [`Self::user_sql`] on its standard input.
    /// 5. `ssh -F <ssh config> -- <name> <script>` runs the script of
    ///    [`Self::write_script`] as `agent`. The script reads the password
    ///    on its standard input.
    pub async fn install(&self, files: &VmFiles) -> Result<(), VmError> {
        check_root_login(self.port).await?;
        let admin = DoltAdmin::from_env()?;
        let password = new_password();
        // An error of `dolt` can show the statement, so the passwords go.
        let secrets = [password.as_str(), admin.password.as_str()];
        let dolt_error = |action: String| {
            move |message: String| VmError::Dolt {
                action,
                message: hide(message, &secrets),
            }
        };
        let dolt = OsStr::new(DOLT);
        let output = admin_sql(
            dolt,
            self.port,
            &["sql", "-r", "csv"],
            &admin,
            &self.check_sql(),
        )
        .await
        .map_err(dolt_error(format!(
            "check the accounts and the databases of the Dolt server with `dolt sql` on \
             127.0.0.1:{}",
            self.port
        )))?;
        let check = ServerCheck::parse(&output);
        let version = check.version.unwrap_or_default();
        if !is_new_dolt(&version) {
            return Err(VmError::DoltOld {
                port: self.port,
                version,
            });
        }
        if !check.accounts.is_empty() {
            return Err(VmError::DoltPasswordless {
                port: self.port,
                accounts: check.accounts,
            });
        }
        if !check.databases.is_empty() {
            return Err(VmError::DoltNameWildcard {
                database: self.database.clone(),
                others: check.databases,
            });
        }
        admin_sql(dolt, self.port, &["sql"], &admin, &self.user_sql(&password))
            .await
            .map_err(dolt_error(format!(
                "make the Dolt user {} with `dolt sql` on 127.0.0.1:{}",
                self.user, self.port
            )))?;
        let args: Vec<OsString> = vec![
            "-F".into(),
            files.ssh_config().into_os_string(),
            "--".into(),
            files.name().into(),
            self.write_script().into(),
        ];
        let input = format!("{password}\n");
        run(
            SSH.as_ref(),
            &args,
            &[],
            Some(input.as_bytes()),
            SETUP_TIMEOUT,
        )
        .await
        .map_err(dolt_error(format!(
            "write the bd configuration to {} in the VM {}",
            self.project.beads_dir(),
            files.name()
        )))?;
        Ok(())
    }

    /// The SQL that gives the Dolt version of the server, the accounts of
    /// the server without a password that are not locked, and the other
    /// databases that the name of the project database matches as a
    /// pattern (`_` is one character). A
    /// MySQL GRANT reads `_` and `%` of a database name as wildcards. Dolt
    /// 2.7.9 reads them as plain characters, and reads `\_` as two plain
    /// characters too, so an escape gives a GRANT on another database. Thus
    /// `bdm` does not escape `_`, but refuses a name that can match another
    /// database. The name has no `%`.
    fn check_sql(&self) -> String {
        let database = &self.database;
        format!(
            "SELECT CONCAT('version ', dolt_version()) AS bdm_check\n\
             UNION ALL SELECT CONCAT('account ', user, '@', host) FROM mysql.user \
             WHERE authentication_string = '' AND account_locked <> 'Y'\n\
             UNION ALL SELECT CONCAT('database ', schema_name) FROM information_schema.schemata \
             WHERE schema_name LIKE '{database}' AND schema_name <> '{database}';\n"
        )
    }

    /// The SQL that makes the Dolt user of the VM again, with the
    /// privileges of [`VM_PRIVILEGES`] only on the project database. The
    /// user can connect from each host (`'%'`), because the Dolt server
    /// listens only on the loopback address, and Lima connects from there.
    /// The user name has only ASCII letters, digits and `_`, and the
    /// password only hex characters, so the single quotes need no escape.
    fn user_sql(&self, password: &str) -> String {
        let user = format!("'{}'@'%'", self.user);
        let database = &self.database;
        format!(
            "DROP USER IF EXISTS {user};\n\
             CREATE USER {user} IDENTIFIED BY '{password}';\n\
             GRANT {VM_PRIVILEGES} ON `{database}`.* TO {user};\n"
        )
    }

    /// `metadata.json` of `bd` in the VM: the server mode with
    /// `host.lima.internal`, the database, the user, and the project id of
    /// the host workspace. The port is in the port file, because `bd` 1.3.4
    /// shows a warning for `dolt_server_port`.
    fn metadata_json(&self) -> String {
        let mut meta = serde_json::Map::new();
        let mut put = |key: &str, value: &str| {
            meta.insert(key.to_owned(), serde_json::Value::from(value));
        };
        put("backend", "dolt");
        put("database", "dolt");
        put("dolt_mode", "server");
        put("dolt_server_host", VM_DOLT_HOST);
        put("dolt_server_user", &self.user);
        put("dolt_database", &self.database);
        if let Some(id) = &self.project_id {
            put("project_id", id);
        }
        serde_json::to_string_pretty(&serde_json::Value::Object(meta)).unwrap_or_default()
    }

    /// The remote command of ssh. The shell of `agent` in the VM runs it.
    /// It reads the password on its standard input, and writes
    /// `metadata.json`, the port file and the credentials file to the `bd`
    /// directory of the project, each through a new temporary file and
    /// `mv`. The directory has the mode 700 and the files the mode 600. The
    /// text comes from the project key, the port, the user and the checked
    /// database name and project id, in single quotes.
    fn write_script(&self) -> String {
        let dir = sh_quote(&self.project.beads_dir());
        let metadata = sh_quote(&self.metadata_json());
        let section = sh_quote(&format!("{VM_DOLT_HOST}:{}", self.port));
        let port = self.port;
        let mut out = String::new();
        for line in [
            "set -eu".to_owned(),
            "umask 077".to_owned(),
            "IFS= read -r password".to_owned(),
            "if [ -z \"$password\" ]; then echo 'bdm: no password on the input' >&2; exit 1; fi"
                .to_owned(),
            format!("mkdir -p {dir}"),
            format!("chmod 700 {dir}"),
            format!("cd {dir}"),
            "put() { rm -f \"$1.bdm\"; cat > \"$1.bdm\"; mv -f \"$1.bdm\" \"$1\"; }".to_owned(),
            format!("printf '%s\\n' {metadata} | put metadata.json"),
            format!("printf '%s\\n' {port} | put {PORT_FILE}"),
            format!(
                "printf '[%s]\\npassword = %s\\n' {section} \"$password\" | put {CREDENTIALS_FILE}"
            ),
        ] {
            out.push_str(&line);
            out.push('\n');
        }
        out
    }
}

/// True for 1 to [`NAME_MAX`] ASCII letters, digits, `-` and `extra`.
fn is_plain_name(name: &str, extra: char) -> bool {
    (1..=NAME_MAX).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == extra)
}

/// A new random password: 64 hex characters from two random UUIDs (244
/// random bits). Only hex characters, so it needs no quoting in SQL and in
/// the credentials file.
fn new_password() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn project() -> VmProject {
        VmProject::from_common_dir(Path::new("/Users/a/My Project/.git"))
    }

    fn host(server: BdServer, database: Option<&str>, project_id: Option<&str>) -> HostDolt {
        HostDolt {
            server,
            database: database.map(str::to_owned),
            project_id: project_id.map(str::to_owned),
            metadata_port: None,
        }
    }

    fn port(host: &str, port: Option<u16>) -> BdServer {
        BdServer::Port {
            host: host.to_owned(),
            port,
        }
    }

    fn bd() -> VmBd {
        let server = host(
            port("127.0.0.1", Some(3307)),
            Some("my_db-1"),
            Some("46ecad62-08ee-49d8-a492-bff5842738d7"),
        );
        VmBd::new("bdm", &project(), &server).unwrap()
    }

    #[test]
    fn the_vm_paths_and_the_environment_of_bd_are_in_the_project_directory() {
        let project = project();
        let dir = project.dir();
        assert_eq!(project.beads_dir(), format!("{dir}/.beads"));
        assert_eq!(
            project.dolt_credentials(),
            format!("{dir}/.beads/dolt-credentials")
        );
        assert_eq!(
            project.bd_env(),
            vec![
                ("BEADS_DIR".to_owned(), format!("{dir}/.beads")),
                (
                    "BEADS_CREDENTIALS_FILE".to_owned(),
                    format!("{dir}/.beads/dolt-credentials")
                ),
            ]
        );
    }

    #[test]
    fn the_host_workspace_gives_the_server_the_database_and_the_project_id() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let write = |text: &str| std::fs::write(ws.join("metadata.json"), text).unwrap();
        assert_eq!(HostDolt::of_workspace(ws), None);
        write(r#"{"dolt_mode": "embedded", "dolt_database": "x"}"#);
        assert_eq!(HostDolt::of_workspace(ws), None);
        write(r#"{"dolt_mode": "proxied-server", "dolt_database": "x"}"#);
        assert_eq!(HostDolt::of_workspace(ws), None);
        write(
            r#"{"dolt_mode": "server", "dolt_server_port": 3307, "dolt_database": "bdd",
                "project_id": "46ecad62-08ee"}"#,
        );
        let both = HostDolt::of_workspace(ws).unwrap();
        assert_eq!(
            both,
            HostDolt {
                metadata_port: Some(3307),
                ..host(
                    port("127.0.0.1", Some(3307)),
                    Some("bdd"),
                    Some("46ecad62-08ee")
                )
            }
        );
        assert_eq!(both.vm_port(), Some(3307));
        both.check_port().unwrap();
        // The port file wins, but bdm refuses two different ports.
        std::fs::write(ws.join(PORT_FILE), "3399\n").unwrap();
        let mismatch = HostDolt::of_workspace(ws).unwrap();
        assert_eq!(mismatch.server, port("127.0.0.1", Some(3399)));
        match mismatch.check_port() {
            Err(err @ VmError::DoltPortMismatch { .. }) => {
                let text = err.to_string();
                assert!(text.contains("gives the port 3399"), "{text}");
                assert!(text.contains("gives the port 3307"), "{text}");
            }
            other => panic!("{other:?}"),
        }
        std::fs::write(ws.join(PORT_FILE), "3307\n").unwrap();
        HostDolt::of_workspace(ws).unwrap().check_port().unwrap();
        std::fs::write(ws.join(PORT_FILE), "3399\n").unwrap();
        write(r#"{"dolt_mode": "server"}"#);
        let file_only = HostDolt::of_workspace(ws).unwrap();
        assert_eq!(file_only, host(port("127.0.0.1", Some(3399)), None, None));
        file_only.check_port().unwrap();
        // The VM reaches only 127.0.0.1 of the host.
        assert_eq!(
            host(port("localhost", Some(1)), None, None).vm_port(),
            Some(1)
        );
        for server in [
            port("::1", Some(3307)),
            port("db.example", Some(3307)),
            port("127.0.0.1", None),
            BdServer::Socket(vec![PathBuf::from("/run/dolt.sock")]),
        ] {
            assert_eq!(host(server, None, None).vm_port(), None);
        }
    }

    #[test]
    fn the_vm_needs_a_port_of_127_0_0_1_and_a_plain_database_name() {
        let project = project();
        let bd = bd();
        assert_eq!(bd.port(), 3307);
        assert_eq!(bd.database(), "my_db-1");
        assert_eq!(bd.project(), &project);
        let hash = workspace_hash(Path::new(&format!("bdm/{}", project.key())));
        assert_eq!(bd.user(), format!("bdm_vm_{hash}"));
        assert!(
            bd.user().len() <= 32,
            "a MySQL user name has at most 32 characters"
        );
        // Another VM gets another user.
        let other = VmBd::new(
            "other",
            &project,
            &host(port("localhost", Some(3307)), Some("my_db-1"), None),
        )
        .unwrap();
        assert_ne!(other.user(), bd.user());

        let refused = |server: BdServer, database: Option<&str>, id: Option<&str>| match VmBd::new(
            "bdm",
            &project,
            &host(server, database, id),
        ) {
            Err(VmError::DoltVm(reason)) => reason,
            other => panic!("{other:?}"),
        };
        let reason = refused(
            BdServer::Socket(vec![PathBuf::from("/run/dolt.sock")]),
            Some("db"),
            None,
        );
        assert!(reason.contains("Unix socket /run/dolt.sock"), "{reason}");
        for server in [port("::1", Some(3307)), port("db.example", Some(3307))] {
            let reason = refused(server, Some("db"), None);
            assert!(reason.contains("reaches only 127.0.0.1"), "{reason}");
        }
        let reason = refused(port("127.0.0.1", None), Some("db"), None);
        assert!(reason.contains("bd dolt set port"), "{reason}");
        let reason = refused(port("127.0.0.1", Some(3307)), None, None);
        assert!(reason.contains("bd dolt set database"), "{reason}");
        for bad in [
            "a`b",
            "a'b",
            "a b",
            "a;b",
            "a.b",
            "a%b",
            "a\\_b",
            "",
            &"x".repeat(65),
        ] {
            let reason = refused(port("127.0.0.1", Some(3307)), Some(bad), None);
            assert!(reason.contains("database name"), "{bad}: {reason}");
        }
        for bad in ["a'b", "a_b", "a b", ""] {
            let reason = refused(port("127.0.0.1", Some(3307)), Some("db"), Some(bad));
            assert!(reason.contains("project_id"), "{bad}: {reason}");
        }
    }

    #[test]
    fn the_sql_gives_the_user_rights_only_on_the_project_database() {
        let bd = bd();
        let user = bd.user().to_owned();
        let hex = user.strip_prefix("bdm_vm_").unwrap();
        assert!(
            hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit()),
            "{user}"
        );
        // `_` of the database name stays a plain `_`: Dolt reads `\_` of a
        // GRANT as two characters. `check_sql` refuses a name that matches
        // another database.
        assert_eq!(
            bd.user_sql("0123abcd"),
            format!(
                "DROP USER IF EXISTS '{user}'@'%';\n\
                 CREATE USER '{user}'@'%' IDENTIFIED BY '0123abcd';\n\
                 GRANT SELECT, INSERT, UPDATE, DELETE, EXECUTE ON `my_db-1`.* TO '{user}'@'%';\n"
            )
        );
        let sql = bd.user_sql("0123abcd");
        for refused in [
            "ALL", "TRIGGER", "ROUTINE", "EVENT", "CREATE,", "FILE", "\\",
        ] {
            assert!(!sql.contains(refused), "{refused}: {sql}");
        }
        let password = new_password();
        assert_eq!(password.len(), 64);
        assert!(password.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(password, new_password());
    }

    #[test]
    fn the_check_finds_accounts_without_a_password_and_matching_databases() {
        let sql = bd().check_sql();
        assert_eq!(
            sql,
            "SELECT CONCAT('version ', dolt_version()) AS bdm_check\n\
             UNION ALL SELECT CONCAT('account ', user, '@', host) FROM mysql.user \
             WHERE authentication_string = '' AND account_locked <> 'Y'\n\
             UNION ALL SELECT CONCAT('database ', schema_name) FROM information_schema.schemata \
             WHERE schema_name LIKE 'my_db-1' AND schema_name <> 'my_db-1';\n"
        );
        // The csv output of `dolt sql -r csv`.
        assert_eq!(ServerCheck::parse(""), ServerCheck::default());
        assert_eq!(
            ServerCheck::parse("bdm_check\nversion 2.7.9\n"),
            ServerCheck {
                version: Some("2.7.9".to_owned()),
                ..ServerCheck::default()
            }
        );
        let output = "bdm_check\nversion 2.8.0\naccount root@localhost\n\"account a,b@%\"\n\
                      database myXdb-1\n";
        assert_eq!(
            ServerCheck::parse(output),
            ServerCheck {
                accounts: vec!["root@localhost".to_owned(), "a,b@%".to_owned()],
                databases: vec!["myXdb-1".to_owned()],
                version: Some("2.8.0".to_owned()),
            }
        );
        for new in ["2.7.9", "2.7.10", "2.8.0", "3.0.0", "10.0.0"] {
            assert!(is_new_dolt(new), "{new}");
        }
        for old in ["2.7.8", "2.6.9", "1.88.2", "2.7", "", "x.y.z"] {
            assert!(!is_new_dolt(old), "{old}");
        }
        let text = VmError::DoltOld {
            port: 3307,
            version: "2.7.8".to_owned(),
        }
        .to_string();
        assert!(
            text.contains("runs Dolt \"2.7.8\". Before Dolt 2.7.9"),
            "{text}"
        );
        let text = VmError::DoltPasswordless {
            port: 3307,
            accounts: vec!["root@localhost".to_owned(), "@localhost".to_owned()],
        }
        .to_string();
        assert!(
            text.contains("accounts without a password: root@localhost, @localhost"),
            "{text}"
        );
        let text = VmError::DoltNameWildcard {
            database: "my_db".to_owned(),
            others: vec!["myXdb".to_owned()],
        }
        .to_string();
        assert!(text.contains("my_db then also matches"), "{text}");
    }

    #[test]
    fn the_admin_password_comes_only_from_a_set_variable_and_stays_out_of_errors() {
        let admin = |user: &str| DoltAdmin {
            user: user.to_owned(),
            password: "s3cret".to_owned(),
        };
        // Without DOLT_CLI_USER, the user is root.
        for user in [None, Some(OsString::new())] {
            assert_eq!(
                DoltAdmin::from_values(user, Some("s3cret".into())).unwrap(),
                admin("root")
            );
        }
        assert_eq!(
            DoltAdmin::from_values(Some("dba".into()), Some("s3cret".into())).unwrap(),
            admin("dba")
        );
        for value in [None, Some(OsString::new())] {
            assert!(matches!(
                DoltAdmin::from_values(Some("dba".into()), value),
                Err(VmError::DoltAdminPassword)
            ));
        }
        let text = VmError::DoltAdminPassword.to_string();
        assert!(text.contains("DOLT_CLI_PASSWORD"), "{text}");
        assert!(
            text.contains("root when DOLT_CLI_USER is not set"),
            "{text}"
        );
        assert_eq!(
            hide("a s3cret b pw1 c".to_owned(), &["pw1", "s3cret", ""]),
            "a <password> b <password> c"
        );
    }

    /// Writes a fake `dolt` that logs its arguments and its
    /// `DOLT_CLI_USER` and `DOLT_CLI_PASSWORD` to `<dir>/dolt.log`, and
    /// keeps its standard input in `<dir>/dolt.in`. Like `dolt` 2.7.9, it
    /// fails with a password and no user (no `--user` and no
    /// `DOLT_CLI_USER`), and with a user and no password. Else it prints
    /// `stderr` on its error output, and exits with `code`.
    fn fake_dolt(dir: &Path, stderr: &str, code: i32) -> PathBuf {
        let path = dir.join("dolt");
        let log = dir.join("dolt.log");
        let script = format!(
            "#!/bin/sh\n\
             {{ for a in \"$@\"; do printf '[%s]' \"$a\"; done; \
             printf ' user=%s password=%s set=%s\\n' \"$DOLT_CLI_USER\" \"$DOLT_CLI_PASSWORD\" \
             \"${{DOLT_CLI_PASSWORD+yes}}\"; }} >> '{log}'\n\
             cat > '{input}'\n\
             {DOLT_CREDENTIALS}\
             printf '%s\\n' '{stderr}' >&2\n\
             exit {code}\n",
            log = log.display(),
            input = dir.join("dolt.in").display(),
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The credential checks of `dolt` 2.7.9, in `sh`. `DOLT_CLI_USER` and
    /// `DOLT_CLI_PASSWORD` count when they are set, also when they are
    /// empty.
    const DOLT_CREDENTIALS: &str = "user=\n\
         for a in \"$@\"; do case \"$a\" in --user|-u) user=yes ;; esac; done\n\
         if [ -n \"${DOLT_CLI_USER+x}\" ]; then user=yes; fi\n\
         if [ -n \"${DOLT_CLI_PASSWORD+x}\" ] && [ -z \"$user\" ]; then \
         echo 'Failed to parse credentials: When a password is provided, a user must also be \
         provided. Use the --user flag to provide a username' >&2; exit 1; fi\n\
         if [ -n \"$user\" ] && [ -z \"${DOLT_CLI_PASSWORD+x}\" ]; then \
         echo 'Enter password: Failed to parse credentials: inappropriate ioctl for device' >&2; \
         exit 1; fi\n";

    #[test]
    fn the_fake_dolt_needs_a_user_with_a_password_like_dolt() {
        let tmp = tempfile::tempdir().unwrap();
        let dolt = fake_dolt(tmp.path(), "", 0);
        let call = |env: &[(&str, &str)], args: &[&str]| {
            let mut command = std::process::Command::new(&dolt);
            command
                .args(args)
                .env_remove(DOLT_CLI_USER_ENV)
                .env_remove(DOLT_CLI_PASSWORD_ENV)
                .envs(env.iter().copied())
                .stdin(std::process::Stdio::null());
            let output = command.output().unwrap();
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };
        let (ok, err) = call(&[(DOLT_CLI_PASSWORD_ENV, "x")], &["sql"]);
        assert!(!ok);
        assert!(err.contains("a user must also be provided"), "{err}");
        let (ok, err) = call(&[(DOLT_CLI_USER_ENV, "root")], &["sql"]);
        assert!(!ok);
        assert!(err.contains("inappropriate ioctl for device"), "{err}");
        for (env, args) in [
            (&[][..], &["sql"][..]),
            (
                &[(DOLT_CLI_PASSWORD_ENV, "")][..],
                &["--user", "root", "sql"][..],
            ),
            (
                &[(DOLT_CLI_USER_ENV, ""), (DOLT_CLI_PASSWORD_ENV, "x")][..],
                &["sql"][..],
            ),
            (
                &[(DOLT_CLI_USER_ENV, "root"), (DOLT_CLI_PASSWORD_ENV, "x")][..],
                &["sql"][..],
            ),
        ] {
            assert!(call(env, args).0, "{env:?} {args:?}");
        }
    }

    #[tokio::test]
    async fn the_admin_sql_gives_dolt_the_user_and_the_password_in_the_environment() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let dolt = fake_dolt(dir, "", 0);
        for (user, logged) in [(None, "root"), (Some(""), "root"), (Some("dba"), "dba")] {
            let admin =
                DoltAdmin::from_values(user.map(OsString::from), Some("adm1n".into())).unwrap();
            admin_sql(
                dolt.as_os_str(),
                3307,
                &["sql", "-r", "csv"],
                &admin,
                "SELECT 2;\n",
            )
            .await
            .unwrap();
            let log = std::fs::read_to_string(dir.join("dolt.log")).unwrap();
            std::fs::remove_file(dir.join("dolt.log")).unwrap();
            assert_eq!(
                log,
                format!(
                    "[--host][127.0.0.1][--port][3307][--no-tls][sql][-r][csv] \
                     user={logged} password=adm1n set=yes\n"
                )
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("dolt.in")).unwrap(),
                "SELECT 2;\n"
            );
        }
    }

    #[tokio::test]
    async fn the_root_login_without_a_password_must_fail_with_an_access_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let log = || std::fs::read_to_string(dir.join("dolt.log")).unwrap();

        // The server refuses the login: the check passes.
        let dolt = fake_dolt(
            dir,
            "Error 1045 (28000): Access denied for user 'root'@'localhost' (using password: NO)",
            1,
        );
        root_login(dolt.as_os_str(), 3307).await.unwrap();
        assert_eq!(
            log(),
            "[--host][127.0.0.1][--port][3307][--no-tls][--user][root][sql][-q][SELECT 1] \
             user=root password= set=yes\n"
        );

        // The server accepts the login: bdm refuses the server.
        let dolt = fake_dolt(dir, "", 0);
        match root_login(dolt.as_os_str(), 3307).await {
            Err(err @ VmError::DoltOpenRoot { port: 3307 }) => {
                let text = err.to_string();
                assert!(text.contains("accepts a login as root without a password"));
                assert!(text.contains("[127.0.0.1:3307]"), "{text}");
                assert!(text.contains("BEADS_DOLT_PASSWORD"), "{text}");
                assert!(text.contains("DOLT_CLI_PASSWORD"), "{text}");
            }
            other => panic!("{other:?}"),
        }

        // Another error: bdm cannot tell, so it refuses. The port is in
        // the text, but it is not an access error.
        let dolt = fake_dolt(
            dir,
            "failed to connect to the dolt sql-server at 127.0.0.1:1045: connection refused",
            1,
        );
        match root_login(dolt.as_os_str(), 1045).await {
            Err(VmError::Dolt { action, message }) => {
                assert!(action.contains("without a password"), "{action}");
                assert!(message.contains("connection refused"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        let missing = dir.join("no-dolt");
        assert!(matches!(
            root_login(missing.as_os_str(), 3307).await,
            Err(VmError::Dolt { .. })
        ));
    }

    #[test]
    fn the_metadata_selects_the_server_mode_with_the_host_of_lima() {
        let bd = bd();
        let meta: serde_json::Value = serde_json::from_str(&bd.metadata_json()).unwrap();
        assert_eq!(
            meta,
            serde_json::json!({
                "backend": "dolt",
                "database": "dolt",
                "dolt_mode": "server",
                "dolt_server_host": "host.lima.internal",
                "dolt_server_user": bd.user(),
                "dolt_database": "my_db-1",
                "project_id": "46ecad62-08ee-49d8-a492-bff5842738d7",
            })
        );
    }

    /// Runs the write script with `sh`, with `/home/agent/` as
    /// `<home>/`, and `input` on the standard input.
    fn run_script(script: &str, home: &Path, input: &str) -> std::process::Output {
        use std::io::Write as _;
        let script = script.replace("/home/agent/", &format!("{}/", home.display()));
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    #[test]
    fn the_write_script_writes_private_files_with_the_password_of_the_input() {
        let bd = bd();
        let script = bd.write_script();
        assert!(!script.contains("secret"), "{script}");
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let output = run_script(&script, &home, "secret1\n");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let dir = PathBuf::from(
            bd.project()
                .beads_dir()
                .replace("/home/agent/", &format!("{}/", home.display())),
        );
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        let read = |name: &str| {
            let path = dir.join(name);
            assert_eq!(mode(&path), 0o600, "{name}");
            std::fs::read_to_string(path).unwrap()
        };
        assert_eq!(read("metadata.json"), format!("{}\n", bd.metadata_json()));
        assert_eq!(read("dolt-server.port"), "3307\n");
        assert_eq!(
            read("dolt-credentials"),
            "[host.lima.internal:3307]\npassword = secret1\n"
        );
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["dolt-credentials", "dolt-server.port", "metadata.json"]
        );

        // A second run replaces the password.
        let output = run_script(&script, &home, "secret2\n");
        assert!(output.status.success());
        assert!(read("dolt-credentials").contains("password = secret2\n"));

        // Without a password, the script stops and changes nothing.
        let output = run_script(&script, &home, "");
        assert!(!output.status.success());
        assert!(read("dolt-credentials").contains("password = secret2\n"));
    }

    #[test]
    fn the_firewall_check_reads_the_ports_of_the_provision_script() {
        let tmp = tempfile::tempdir().unwrap();
        let files = VmFiles::new(&Paths::new("/c", tmp.path()), "bdm");
        let closed = |configured: &[u16], port: u16| match check_firewall(&files, configured, port)
        {
            Err(VmError::DoltPortClosed {
                name,
                port: p,
                configured,
            }) => {
                assert_eq!((name.as_str(), p), ("bdm", port));
                configured
            }
            other => panic!("{other:?}"),
        };
        // No VM files: the port is closed.
        assert!(!closed(&[], 3307));
        files.make_dir().unwrap();
        let bd = crate::vm::tests::release();
        let spec = crate::vm::tests::spec(&bd, &[3307]);
        let script = crate::vm::provision_script(&spec);
        std::fs::write(files.provision_script(), script).unwrap();
        check_firewall(&files, &[3307], 3307).unwrap();
        // The configuration has a port that the VM does not have yet.
        assert!(closed(&[3307, 3308], 3308));
        let text = VmError::DoltPortClosed {
            name: "bdm".to_owned(),
            port: 3308,
            configured: true,
        }
        .to_string();
        assert!(text.contains("limactl delete bdm"), "{text}");
        let text = VmError::DoltPortClosed {
            name: "bdm".to_owned(),
            port: 3309,
            configured: false,
        }
        .to_string();
        assert!(text.contains("add 3309 to vm.dolt_ports"), "{text}");
    }

    #[tokio::test]
    async fn a_server_that_does_not_answer_gives_the_start_command() {
        // Port 1 has no Dolt server. In a sandbox the connection fails with
        // another error, with the same result.
        let server = host(port("127.0.0.1", Some(1)), Some("db"), None);
        match server.check_running().await {
            Err(VmError::DoltDown { address, start, .. }) => {
                assert_eq!(address, "127.0.0.1:1");
                assert_eq!(start, "`bd dolt start` in the project");
            }
            other => panic!("{other:?}"),
        }
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("dolt.sock");
        let server = host(BdServer::Socket(vec![socket.clone()]), None, None);
        let err = server.check_running().await.unwrap_err();
        assert!(
            err.to_string()
                .contains(&format!("dolt sql-server --socket {}", socket.display())),
            "{err}"
        );
        for unchecked in [port("db.example", Some(3307)), port("127.0.0.1", None)] {
            let server = host(unchecked, None, None);
            assert_eq!(server.check_running().await.unwrap(), None);
        }
    }

    /// Needs a local TCP listener, so it does not run in a sandbox that
    /// blocks local ports.
    #[tokio::test]
    async fn a_server_that_answers_runs() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap().port();
        for name in ["127.0.0.1", "localhost"] {
            let server = host(port(name, Some(local)), None, None);
            assert_eq!(
                server.check_running().await.unwrap(),
                Some(format!("127.0.0.1:{local}"))
            );
        }
    }
}
