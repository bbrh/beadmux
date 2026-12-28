//! [`HttpClient`]: the [`BeadsClient`] that sends requests to the HTTP API of
//! `bd serve` (ARCHITECTURE 7.6).
//!
//! `bd serve` needs the server mode of the workspace (`bd init --server`).
//! The user starts it on a fixed loopback address. `bdm` does not start it.
//! The JSON of the API has the shapes of the `bd` CLI: an item of
//! `GET /v0/beads/issues` is a bead of `bd list --json`, and
//! `GET /v0/beads/issues/{id}` gives the bead of `bd show --json`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::client::{BeadsClient, Done, check_write};
use crate::error::BeadsError;
use crate::journal::{Journal, JournalEvent, JournalRecord, JournalStop};
use crate::model::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, Comment, CreatedBead, NewBead, VersionInfo,
    WhereInfo,
};

/// The operations of `bd serve` that `HttpClient` needs, as
/// `GET /v0/beads/context` names them.
const REQUIRED: [&str; 8] = [
    "issues.list",
    "issues.get",
    "issues.create",
    "issues.update",
    "issues.claim",
    "issues.close",
    "issues.reopen",
    "ready.list",
];
/// The records of one `GET /v0/beads/events` (the server permits 1 to 10000).
const EVENTS_PAGE: usize = 1000;
/// The wait between two reads of the journal.
const EVENTS_POLL: Duration = Duration::from_secs(1);
/// The longest wait before a new read after failed reads.
const EVENTS_MAX_BACKOFF: Duration = Duration::from_secs(16);
const EXCERPT_CHARS: usize = 200;
/// The error text of a bead of a write of more than one bead that got no
/// request, because the server did not answer an earlier request.
const NOT_SENT: &str = "bdm sent no request, because the server did not answer";

/// The settings of an [`HttpClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpConfig {
    /// The address of `bd serve`.
    pub addr: SocketAddr,
    /// The bearer token, when `bd serve` runs with `--auth-token-file`.
    pub token: Option<String>,
    /// The actor of the writes. The CLI finds it itself, but the API needs
    /// it in each write. See [`bd_actor`].
    pub actor: String,
    /// The time limit of one request.
    pub timeout: Duration,
}

/// Sends requests to `bd serve`, one connection for each request.
///
/// When a write times out, the client reads the bead to find out if the
/// change is in place, as [`crate::BdCli`] does (ARCHITECTURE 7.2).
///
/// The API has no write for more than one bead, so such a write is one
/// request for each bead, in order.
#[derive(Debug, Clone)]
pub struct HttpClient {
    config: Arc<HttpConfig>,
}

/// `GET /v0/beads/context`.
#[derive(Debug, Deserialize)]
struct ServerContext {
    beads_dir: PathBuf,
    #[serde(default)]
    bd_version: String,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    schema_version: Option<u32>,
}

/// One page of a list.
#[derive(Debug, Deserialize)]
struct Page<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    next_cursor: Option<String>,
}

/// `GET /v0/beads/events`.
#[derive(Debug, Deserialize)]
struct EventsPage {
    head: u64,
    #[serde(default)]
    records: Vec<JournalRecord>,
}

/// The error body of `bd serve` (`application/problem+json`).
#[derive(Debug, Default, Deserialize)]
struct Problem {
    #[serde(default)]
    code: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    assignee: Option<String>,
    #[serde(default)]
    head: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct WithComments {
    #[serde(default)]
    comments: Vec<Comment>,
}

/// Aborts a task when it is dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl HttpClient {
    /// Makes a client. No connection opens here.
    pub fn new(config: HttpConfig) -> Self {
        Self {
            config: Arc::new(config),
        }
    }

    /// Returns the settings.
    pub fn config(&self) -> &HttpConfig {
        &self.config
    }

    /// Reads `GET /v0/beads/context` and checks that the server serves
    /// `workspace` and has all operations that `bdm` uses.
    pub async fn check(&self, workspace: &Path) -> Result<(), BeadsError> {
        let context = self.context().await?;
        let served = tokio::fs::canonicalize(&context.beads_dir)
            .await
            .unwrap_or_else(|_| context.beads_dir.clone());
        let expected = tokio::fs::canonicalize(workspace)
            .await
            .unwrap_or_else(|_| workspace.to_path_buf());
        if served != expected {
            return Err(self.server_error(format!(
                "it serves the workspace {}, not {}",
                served.display(),
                expected.display()
            )));
        }
        let missing: Vec<&str> = REQUIRED
            .into_iter()
            .filter(|op| !context.capabilities.iter().any(|c| c == op))
            .collect();
        if !missing.is_empty() {
            return Err(self.server_error(format!(
                "it does not have the operations {}",
                missing.join(", ")
            )));
        }
        Ok(())
    }

    fn server_error(&self, message: String) -> BeadsError {
        BeadsError::Server {
            addr: self.config.addr.to_string(),
            message,
        }
    }

    async fn context(&self) -> Result<ServerContext, BeadsError> {
        self.call(Method::GET, "/v0/beads/context", None).await
    }

    /// Sends one request and returns the status and the body.
    async fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Bytes), BeadsError> {
        let command = format!("serve {method} {}", without_query(path));
        let io = |message: String| BeadsError::Io {
            command: command.clone(),
            message,
        };
        let started = Instant::now();
        let work = async {
            let stream = TcpStream::connect(self.config.addr)
                .await
                .map_err(|e| io(format!("cannot connect to {}: {e}", self.config.addr)))?;
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|e| io(e.to_string()))?;
            let _connection = AbortOnDrop(tokio::spawn(async move {
                if let Err(error) = connection.await {
                    tracing::debug!(%error, "bd serve connection");
                }
            }));
            let mut request = Request::builder()
                .method(method.clone())
                .uri(path)
                .header(HOST, self.config.addr.to_string())
                .header(ACCEPT, "application/json");
            if let Some(token) = &self.config.token {
                request = request.header(AUTHORIZATION, format!("Bearer {token}"));
            }
            let bytes = match body {
                Some(value) => {
                    request = request.header(CONTENT_TYPE, "application/json");
                    Bytes::from(serde_json::to_vec(value).map_err(|e| io(e.to_string()))?)
                }
                None => Bytes::new(),
            };
            let request = request
                .body(Full::new(bytes))
                .map_err(|e| io(e.to_string()))?;
            let response = sender
                .send_request(request)
                .await
                .map_err(|e| io(e.to_string()))?;
            let status = response.status();
            let body = response
                .into_body()
                .collect()
                .await
                .map_err(|e| io(e.to_string()))?
                .to_bytes();
            Ok((status, body))
        };
        let result = match tokio::time::timeout(self.config.timeout, work).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!(%method, path, timeout = ?self.config.timeout, "bd serve timed out");
                return Err(BeadsError::Timeout {
                    command,
                    timeout: self.config.timeout,
                });
            }
        };
        tracing::debug!(
            %method,
            path,
            elapsed_ms = started.elapsed().as_millis() as u64,
            status = result.as_ref().ok().map(|(s, _)| s.as_u16()),
            "bd serve answered"
        );
        result
    }

    /// Sends one request. A status that is not 2xx gives
    /// [`BeadsError::Http`].
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Bytes, BeadsError> {
        let (status, bytes) = self.exchange(method.clone(), path, body).await?;
        if status.is_success() {
            return Ok(bytes);
        }
        let problem: Problem = serde_json::from_slice(&bytes).unwrap_or_default();
        let mut message = [problem.detail.as_str(), problem.title.as_str()]
            .into_iter()
            .find(|t| !t.is_empty())
            .map_or_else(|| excerpt(&bytes), str::to_owned);
        if let Some(assignee) = problem.assignee {
            message = format!("{message}: {assignee}");
        }
        Err(BeadsError::Http {
            request: format!("{method} {}", without_query(path)),
            status: status.as_u16(),
            code: problem.code,
            message,
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, BeadsError> {
        let bytes = self.send(method.clone(), path, body).await?;
        serde_json::from_slice(&bytes).map_err(|e| BeadsError::Parse {
            command: format!("serve {method} {}", without_query(path)),
            error: e.to_string(),
            excerpt: excerpt(&bytes),
        })
    }

    /// Reads all pages of a list. `path` must have a query.
    async fn pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, BeadsError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let url = match &cursor {
                Some(c) => format!("{path}&cursor={}", encode(c)),
                None => path.to_owned(),
            };
            let page: Page<T> = self.call(Method::GET, &url, None).await?;
            all.extend(page.items);
            match page.next_cursor.filter(|_| page.has_more) {
                Some(next) if cursor.as_ref() != Some(&next) => cursor = Some(next),
                _ => return Ok(all),
            }
        }
    }

    /// Sends a write for the bead `id` and runs the write check after a
    /// timeout. `operation` follows the id in the path, for example
    /// `:claim`.
    async fn write(
        &self,
        id: &BeadId,
        method: Method,
        operation: &str,
        body: &Value,
        done: &Done,
    ) -> Result<(), BeadsError> {
        let result = self
            .send(method, &issue_path(id, operation), Some(body))
            .await
            .map(drop)
            .map_err(|e| not_found(e, id));
        check_write(self, std::slice::from_ref(id), result, done).await
    }

    /// Sends the write of [`HttpClient::write`] for each bead of `ids`, in
    /// order. With one bead, the result is the result of its write. With
    /// more than one bead, an error of one bead does not stop the writes of
    /// the next beads, and the result is [`BeadsError::SomeFailed`] with
    /// each failed bead. Only a request without an answer stops the writes:
    /// the next requests would wait for the time limit too.
    async fn write_all(
        &self,
        ids: &[BeadId],
        method: Method,
        operation: &str,
        body: &Value,
        done: &Done,
    ) -> Result<(), BeadsError> {
        if let [id] = ids {
            return self.write(id, method, operation, body, done).await;
        }
        let mut failed = Vec::new();
        let mut rest = ids.iter();
        for id in rest.by_ref() {
            let result = self.write(id, method.clone(), operation, body, done).await;
            if let Err(error) = result {
                let no_answer = matches!(error, BeadsError::Io { .. } | BeadsError::Timeout { .. });
                failed.push((id.clone(), error.to_string()));
                if no_answer {
                    break;
                }
            }
        }
        failed.extend(rest.map(|id| (id.clone(), NOT_SENT.to_owned())));
        if failed.is_empty() {
            Ok(())
        } else {
            Err(BeadsError::SomeFailed {
                total: ids.len(),
                failed,
            })
        }
    }

    /// Returns [`BeadsError::NotFound`] when the server has no bead
    /// `parent`. `bd serve` 1.3.4 answers a PATCH with the `parent_id` of
    /// another prefix with 200 and removes the parent, so the client checks
    /// the parent before the write.
    async fn require_parent(&self, parent: &BeadId) -> Result<(), BeadsError> {
        self.send(Method::GET, &issue_path(parent, ""), None)
            .await
            .map(drop)
            .map_err(|e| not_found(e, parent))
    }

    fn actor(&self) -> Value {
        Value::String(self.config.actor.clone())
    }

    /// Reads the journal records after `since`. A cut journal gives
    /// `Ok(Err(head))`.
    async fn events(&self, since: u64) -> Result<Result<EventsPage, u64>, BeadsError> {
        let path = format!("/v0/beads/events?since={since}&limit={EVENTS_PAGE}");
        let (status, bytes) = self.exchange(Method::GET, &path, None).await?;
        if !status.is_success() {
            let problem: Problem = serde_json::from_slice(&bytes).unwrap_or_default();
            if let (Some(head), "events_journal_truncated") = (problem.head, problem.code.as_str())
            {
                return Ok(Err(head));
            }
            return Err(BeadsError::Http {
                request: "GET /v0/beads/events".to_owned(),
                status: status.as_u16(),
                code: problem.code,
                message: problem.detail,
            });
        }
        serde_json::from_slice(&bytes)
            .map(Ok)
            .map_err(|e| BeadsError::Parse {
                command: "serve GET /v0/beads/events".to_owned(),
                error: e.to_string(),
                excerpt: excerpt(&bytes),
            })
    }
}

#[async_trait]
impl BeadsClient for HttpClient {
    async fn where_info(&self) -> Result<WhereInfo, BeadsError> {
        let context = self.context().await?;
        Ok(WhereInfo {
            path: context.beads_dir,
            database_path: None,
            prefix: None,
            schema_version: context.schema_version,
        })
    }

    async fn version(&self) -> Result<VersionInfo, BeadsError> {
        let context = self.context().await?;
        Ok(VersionInfo {
            version: context.bd_version,
            branch: None,
            build: None,
            schema_version: context.schema_version,
        })
    }

    async fn list_all(&self) -> Result<Vec<Bead>, BeadsError> {
        self.pages("/v0/beads/issues?all=true&limit=0").await
    }

    /// The API has no id filter for the list, so the client reads all beads
    /// and keeps the beads of `ids`.
    async fn list_some(&self, ids: &[BeadId]) -> Result<Vec<Bead>, BeadsError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let all = self.list_all().await?;
        Ok(all.into_iter().filter(|b| ids.contains(&b.id)).collect())
    }

    fn follow_journal(&self, _after: Option<JournalRecord>) -> Journal {
        let client = self.clone();
        Journal::spawn(move |tx| follow_events(client, tx))
    }

    async fn show(&self, id: &BeadId) -> Result<BeadDetail, BeadsError> {
        self.call(Method::GET, &issue_path(id, ""), None)
            .await
            .map_err(|e| not_found(e, id))
    }

    async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        let path = format!("{}?include_comments=true", issue_path(id, ""));
        let bead: WithComments = self
            .call(Method::GET, &path, None)
            .await
            .map_err(|e| not_found(e, id))?;
        Ok(bead.comments)
    }

    async fn ready(&self) -> Result<Vec<Bead>, BeadsError> {
        self.pages("/v0/beads/ready?limit=0").await
    }

    async fn claim_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
        let body = json!({ "actor": self.actor() });
        self.write_all(ids, Method::POST, ":claim", &body, &Done::Claimed)
            .await
    }

    async fn set_status_all(&self, ids: &[BeadId], status: BeadStatus) -> Result<(), BeadsError> {
        if !status.is_settable() {
            return Err(BeadsError::StatusNotAllowed(status));
        }
        let body = json!({ "actor": self.actor(), "patch": { "status": status.as_str() } });
        self.write_all(ids, Method::PATCH, "", &body, &Done::Status(status))
            .await
    }

    async fn close_all(&self, ids: &[BeadId], reason: &str) -> Result<(), BeadsError> {
        let mut body = json!({ "actor": self.actor() });
        let reason = reason.trim();
        if !reason.is_empty() {
            body["reason"] = Value::String(reason.to_owned());
        }
        self.write_all(ids, Method::POST, ":close", &body, &Done::Closed)
            .await
    }

    async fn reopen_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
        let body = json!({ "actor": self.actor() });
        self.write_all(ids, Method::POST, ":reopen", &body, &Done::Reopened)
            .await
    }

    async fn create(&self, bead: &NewBead) -> Result<BeadId, BeadsError> {
        let bead = bead.checked()?;
        if !bead.metadata.is_empty() {
            return Err(no_metadata());
        }
        let mut body = json!({
            "actor": self.actor(),
            "title": bead.title,
            "issue_type": bead.issue_type,
            "priority": bead.priority,
        });
        if let Some(parent) = &bead.parent {
            self.require_parent(parent).await?;
            body["parent_id"] = Value::String(parent.to_string());
        }
        let texts = [
            ("description", &bead.description),
            ("design", &bead.design),
            ("acceptance_criteria", &bead.acceptance_criteria),
            ("notes", &bead.notes),
            ("assignee", &bead.assignee),
        ];
        for (key, text) in texts {
            if !text.is_empty() {
                body[key] = Value::String(text.clone());
            }
        }
        if !bead.labels.is_empty() {
            body["labels"] = Value::from(bead.labels.clone());
        }
        let created: CreatedBead = self
            .call(Method::POST, "/v0/beads/issues", Some(&body))
            .await
            .map_err(|e| match &bead.parent {
                Some(parent) => unknown_parent(e, parent),
                None => e,
            })?;
        Ok(created.id)
    }

    fn writes_metadata(&self) -> bool {
        false
    }

    async fn edit(&self, id: &BeadId, edit: &BeadEdit) -> Result<(), BeadsError> {
        let edit = edit.checked()?;
        if !edit.metadata.is_empty() {
            return Err(no_metadata());
        }
        let mut patch = Map::new();
        if let Some(title) = &edit.title {
            patch.insert("title".to_owned(), Value::String(title.clone()));
        }
        if let Some(issue_type) = &edit.issue_type {
            patch.insert("issue_type".to_owned(), Value::String(issue_type.clone()));
        }
        if let Some(status) = edit.status {
            patch.insert("status".to_owned(), Value::from(status.as_str()));
        }
        if let Some(priority) = edit.priority {
            patch.insert("priority".to_owned(), Value::from(priority));
        }
        if let Some(parent) = &edit.parent {
            // An empty id removes the parent.
            let parent = parent.as_ref().map_or("", BeadId::as_str);
            patch.insert("parent_id".to_owned(), Value::String(parent.to_owned()));
        }
        let texts = [
            ("description", &edit.description),
            ("design", &edit.design),
            ("acceptance_criteria", &edit.acceptance_criteria),
            ("notes", &edit.notes),
            ("assignee", &edit.assignee),
        ];
        for (key, text) in texts {
            if let Some(text) = text {
                patch.insert(key.to_owned(), Value::String(text.clone()));
            }
        }
        if let Some(labels) = &edit.labels {
            patch.insert("labels".to_owned(), Value::from(labels.clone()));
        }
        let body = json!({ "actor": self.actor(), "patch": patch });
        let parent = edit.parent.clone().flatten();
        if let Some(parent) = &parent {
            self.require_parent(parent).await?;
        }
        let done = Done::Edited(Box::new(edit));
        self.write(id, Method::PATCH, "", &body, &done)
            .await
            .map_err(|e| match &parent {
                Some(parent) => unknown_parent(e, parent),
                None => e,
            })
    }
}

/// The client does not write metadata through `bd serve`. The caller uses
/// [`crate::BdCli`] for such a write.
fn no_metadata() -> BeadsError {
    BeadsError::Unsupported("write the metadata of a bead through bd serve".to_owned())
}

/// Reads the journal every [`EVENTS_POLL`]. The first read gives the head,
/// so the follow starts with the next record. A head below the last record
/// (a new journal) and a cut journal give [`JournalEvent::Gap`].
async fn follow_events(client: HttpClient, tx: mpsc::UnboundedSender<JournalEvent>) {
    let mut since: Option<u64> = None;
    let mut backoff = EVENTS_POLL;
    loop {
        // `bd serve` reads `since` as a signed 64-bit number.
        let from = since.unwrap_or(i64::MAX.unsigned_abs());
        let mut more = false;
        match client.events(from).await {
            Ok(Ok(page)) => {
                backoff = EVENTS_POLL;
                match since {
                    None => {
                        tracing::info!(head = page.head, "following the journal of bd serve");
                        since = Some(page.head);
                    }
                    Some(last) if page.head < last => {
                        since = Some(page.head);
                        if tx.send(JournalEvent::Gap).is_err() {
                            return;
                        }
                    }
                    Some(_) => {
                        more = page.records.len() >= EVENTS_PAGE;
                        for record in page.records {
                            since = Some(record.seq);
                            if tx.send(JournalEvent::Record(record)).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
            Ok(Err(head)) => {
                tracing::warn!(?since, head, "bd serve removed journal records");
                since = Some(head);
                if tx.send(JournalEvent::Gap).is_err() {
                    return;
                }
            }
            Err(error) => {
                let stop = match &error {
                    BeadsError::Http { status: 404, .. } => Some(JournalStop::Unsupported),
                    BeadsError::Http { code, .. } if code == "events_journal_disabled" => {
                        Some(JournalStop::Disabled)
                    }
                    _ => None,
                };
                if let Some(reason) = stop {
                    tracing::info!(%reason, "the journal follow of bd serve stopped");
                    let _ = tx.send(JournalEvent::Stopped(reason));
                    return;
                }
                tracing::warn!(%error, ?backoff, "cannot read the journal of bd serve");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(EVENTS_MAX_BACKOFF);
                continue;
            }
        }
        if !more {
            tokio::time::sleep(EVENTS_POLL).await;
        }
    }
}

/// Returns the actor that `bd` uses for a write: `BEADS_ACTOR`, else the git
/// `user.name` in `dir`, else `USER`, else `bdm`.
pub async fn bd_actor(dir: &Path) -> String {
    if let Some(actor) = env_value("BEADS_ACTOR") {
        return actor;
    }
    let git = tokio::process::Command::new("git")
        .args(["config", "--get", "user.name"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    if let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(5), git).await
        && output.status.success()
    {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !name.is_empty() {
            return name;
        }
    }
    env_value("USER").unwrap_or_else(|| "bdm".to_owned())
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// The path of a bead, with an operation such as `:claim` after the id.
fn issue_path(id: &BeadId, operation: &str) -> String {
    format!("/v0/beads/issues/{}{operation}", encode(id.as_str()))
}

/// Encodes all bytes except the unreserved characters of RFC 3986.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn without_query(path: &str) -> &str {
    path.split_once('?').map_or(path, |(p, _)| p)
}

fn excerpt(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    match text.char_indices().nth(EXCERPT_CHARS) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    }
}

/// Maps the 404 of an unknown id to [`BeadsError::NotFound`]. An unknown
/// path also gives 404, with the text `no such route`.
fn not_found(error: BeadsError, id: &BeadId) -> BeadsError {
    match &error {
        BeadsError::Http {
            status: 404,
            code,
            message,
            ..
        } if code == "not_found" && !message.contains("no such route") => {
            BeadsError::NotFound(id.clone())
        }
        _ => error,
    }
}

/// Maps the error of an unknown parent to [`BeadsError::NotFound`] with the
/// parent id. `bd serve` 1.3.4 says that the target or the `parent_id`
/// `names no issue`.
fn unknown_parent(error: BeadsError, parent: &BeadId) -> BeadsError {
    match &error {
        BeadsError::Http {
            status: 400,
            message,
            ..
        } if message.contains("names no issue") => BeadsError::NotFound(parent.clone()),
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_path_values() {
        assert_eq!(encode("bdd-7vp.4"), "bdd-7vp.4");
        assert_eq!(encode("a b/c:d"), "a%20b%2Fc%3Ad");
        assert_eq!(encode("é"), "%C3%A9");
        assert_eq!(
            issue_path(&BeadId::from("x-1"), ":claim"),
            "/v0/beads/issues/x-1:claim"
        );
        assert_eq!(
            without_query("/v0/beads/issues?all=true"),
            "/v0/beads/issues"
        );
    }

    #[test]
    fn maps_unknown_ids_and_parents() {
        let http = |status: u16, code: &str, message: &str| BeadsError::Http {
            request: "GET /x".to_owned(),
            status,
            code: code.to_owned(),
            message: message.to_owned(),
        };
        let id = BeadId::from("x-1");
        assert_eq!(
            not_found(http(404, "not_found", "no issue or wisp with that id"), &id),
            BeadsError::NotFound(id.clone())
        );
        let route = http(404, "not_found", "no such route on this server");
        assert_eq!(not_found(route.clone(), &id), route);
        let parent = http(
            400,
            "invalid_argument",
            "`parent_id` names no issue this workspace holds; nothing was written",
        );
        assert_eq!(
            unknown_parent(parent, &id),
            BeadsError::NotFound(id.clone())
        );
        let other = http(400, "invalid_argument", "a patch value was refused");
        assert_eq!(unknown_parent(other.clone(), &id), other);
    }
}
