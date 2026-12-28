//! Integration tests of `HttpClient` with a small fake `bd serve`.

#![cfg(test)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use beadmux_beads::{
    BeadEdit, BeadId, BeadStatus, BeadsClient, BeadsError, HttpClient, HttpConfig, JournalEvent,
    JournalStop, NewBead,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const GENEROUS_TIMEOUT: Duration = Duration::from_secs(60);

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// A request that the fake server received.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The answer of the fake server.
struct Answer {
    status: u16,
    body: String,
    delay: Duration,
}

fn ok(body: Value) -> Answer {
    Answer {
        status: 200,
        body: body.to_string(),
        delay: Duration::ZERO,
    }
}

fn problem(status: u16, body: Value) -> Answer {
    Answer {
        status,
        body: body.to_string(),
        delay: Duration::ZERO,
    }
}

fn no_route() -> Answer {
    problem(
        404,
        json!({"code": "not_found", "detail": "no such route on this server"}),
    )
}

type Route = dyn Fn(&Seen) -> Answer + Send + Sync;

/// A fake `bd serve` on a loopback port. It reads one request on each
/// connection and gives the answer of its route.
struct FakeServe {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeServe {
    async fn start(route: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let route: Arc<Route> = Arc::new(route);
        let task = tokio::spawn({
            let seen = Arc::clone(&seen);
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let seen = Arc::clone(&seen);
                    let route = Arc::clone(&route);
                    tokio::spawn(async move {
                        let _ = serve_one(stream, &seen, &*route).await;
                    });
                }
            }
        });
        Self { addr, seen, task }
    }

    fn config(&self) -> HttpConfig {
        HttpConfig {
            addr: self.addr,
            token: Some("secret".to_owned()),
            actor: "tester".to_owned(),
            timeout: GENEROUS_TIMEOUT,
        }
    }

    fn client(&self) -> HttpClient {
        HttpClient::new(self.config())
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for FakeServe {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_one(
    stream: TcpStream,
    seen: &Mutex<Vec<Seen>>,
    route: &Route,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line).await?;
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_owned();
            if name == "content-length" {
                length = value.parse().unwrap();
            }
            headers.push((name, value));
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await?;
    let request = Seen {
        method,
        path,
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    seen.lock().unwrap().push(request.clone());
    let answer = route(&request);
    tokio::time::sleep(answer.delay).await;
    let text = format!(
        "HTTP/1.1 {} Answer\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        answer.status,
        answer.body.len(),
        answer.body
    );
    let stream = reader.get_mut();
    stream.write_all(text.as_bytes()).await?;
    stream.shutdown().await
}

fn detail(status: &str, assignee: Option<&str>) -> Value {
    let mut detail = fixture("show_blocked.json")[0].clone();
    detail["status"] = json!(status);
    detail["assignee"] = json!(assignee);
    detail
}

fn ids(beads: &[beadmux_beads::Bead]) -> Vec<&str> {
    beads.iter().map(|b| b.id.as_str()).collect()
}

#[tokio::test]
async fn reads_follow_the_pages_and_send_the_headers() {
    let mut items = fixture("list.json").as_array().unwrap().clone();
    items[0]["metadata"] = json!({"bdm_promote": "main"});
    let server = FakeServe::start(move |r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/v0/beads/issues?all=true&limit=0") => {
            ok(json!({"items": items[..10], "has_more": true, "next_cursor": "c 1"}))
        }
        ("GET", "/v0/beads/issues?all=true&limit=0&cursor=c%201") => {
            ok(json!({"items": items[10..], "has_more": false, "next_cursor": null}))
        }
        ("GET", "/v0/beads/ready?limit=0") => ok(json!({"items": items[..2], "has_more": false})),
        ("GET", "/v0/beads/issues/ws1-ofc.2") => ok(detail("open", None)),
        ("GET", "/v0/beads/issues/ws1-nz6?include_comments=true") => {
            let mut bead = detail("open", None);
            bead["comments"] = fixture("comments.json");
            ok(bead)
        }
        _ => no_route(),
    })
    .await;
    let client = server.client();

    let all = client.list_all().await.unwrap();
    assert_eq!(all.len(), 15);
    assert_eq!(all[0].metadata["bdm_promote"], "main");
    let some = client
        .list_some(&[BeadId::from("ws1-ofc.2"), BeadId::from("ws1-gone")])
        .await
        .unwrap();
    assert_eq!(ids(&some), ["ws1-ofc.2"]);
    assert!(client.list_some(&[]).await.unwrap().is_empty());
    assert_eq!(ids(&client.ready().await.unwrap()), ["ws1-nz6", "ws1-ofc"]);
    let bead = client.show(&BeadId::from("ws1-ofc.2")).await.unwrap();
    assert_eq!(bead.id.as_str(), "ws1-ofc.2");
    let comments = client.comments(&BeadId::from("ws1-nz6")).await.unwrap();
    assert_eq!(comments.len(), 2);

    let seen = server.seen();
    assert_eq!(seen.len(), 7, "list_some with no ids sends no request");
    for request in &seen {
        assert_eq!(
            request.header("host"),
            Some(server.addr.to_string().as_str())
        );
        assert_eq!(request.header("authorization"), Some("Bearer secret"));
        assert_eq!(request.header("accept"), Some("application/json"));
    }
}

#[tokio::test]
async fn writes_send_the_actor_and_the_changes() {
    let server = FakeServe::start(|r| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/v0/beads/issues") => ok(json!({"id": "ws1-new", "title": "New"})),
        ("POST" | "PATCH", _) => ok(json!({"issue": detail("open", None)})),
        ("GET", "/v0/beads/issues/t-1") => ok(detail("open", None)),
        _ => no_route(),
    })
    .await;
    let client = server.client();
    let id = BeadId::from("t-1");

    client.claim(&BeadId::from("a/b c")).await.unwrap();
    client.set_status(&id, BeadStatus::Blocked).await.unwrap();
    assert_eq!(
        client.set_status(&id, BeadStatus::Closed).await,
        Err(BeadsError::StatusNotAllowed(BeadStatus::Closed))
    );
    client.close(&id, "  ").await.unwrap();
    client.close(&id, " done ").await.unwrap();
    client.reopen(&id).await.unwrap();
    let new = NewBead {
        parent: Some(id.clone()),
        description: "Why".to_owned(),
        design: " How ".to_owned(),
        acceptance_criteria: "Done when".to_owned(),
        notes: "Note".to_owned(),
        assignee: "alice".to_owned(),
        labels: vec!["ui".to_owned(), " core ".to_owned()],
        ..NewBead::task("New")
    };
    assert_eq!(client.create(&new).await.unwrap().as_str(), "ws1-new");
    client.create(&NewBead::task("Root")).await.unwrap();
    let edit = BeadEdit {
        title: Some("Renamed".to_owned()),
        status: Some(BeadStatus::Deferred),
        parent: Some(None),
        description: Some(String::new()),
        design: Some("How".to_owned()),
        acceptance_criteria: Some(" ".to_owned()),
        notes: Some(String::new()),
        assignee: Some(String::new()),
        labels: Some(Vec::new()),
        ..BeadEdit::default()
    };
    client.edit(&id, &edit).await.unwrap();

    let sent: Vec<(String, String, Value)> = server
        .seen()
        .into_iter()
        .map(|r| (r.method, r.path, r.body))
        .collect();
    let expected = [
        (
            "POST",
            "/v0/beads/issues/a%2Fb%20c:claim",
            json!({"actor": "tester"}),
        ),
        (
            "PATCH",
            "/v0/beads/issues/t-1",
            json!({"actor": "tester", "patch": {"status": "blocked"}}),
        ),
        (
            "POST",
            "/v0/beads/issues/t-1:close",
            json!({"actor": "tester"}),
        ),
        (
            "POST",
            "/v0/beads/issues/t-1:close",
            json!({"actor": "tester", "reason": "done"}),
        ),
        (
            "POST",
            "/v0/beads/issues/t-1:reopen",
            json!({"actor": "tester"}),
        ),
        // The client checks that the parent exists.
        ("GET", "/v0/beads/issues/t-1", Value::Null),
        (
            "POST",
            "/v0/beads/issues",
            json!({"actor": "tester", "title": "New", "issue_type": "task", "priority": 2,
                   "parent_id": "t-1", "description": "Why", "design": "How",
                   "acceptance_criteria": "Done when", "notes": "Note", "assignee": "alice",
                   "labels": ["core", "ui"]}),
        ),
        (
            "POST",
            "/v0/beads/issues",
            json!({"actor": "tester", "title": "Root", "issue_type": "task", "priority": 2}),
        ),
        (
            "PATCH",
            "/v0/beads/issues/t-1",
            json!({"actor": "tester", "patch": {"title": "Renamed", "status": "deferred",
                   "parent_id": "", "description": "",
                   "design": "How", "acceptance_criteria": "", "notes": "", "assignee": "",
                   "labels": []}}),
        ),
    ];
    let expected: Vec<(String, String, Value)> = expected
        .into_iter()
        .map(|(m, p, b)| (m.to_owned(), p.to_owned(), b))
        .collect();
    assert_eq!(sent, expected);
}

#[tokio::test]
async fn refusals_give_typed_errors() {
    let server = FakeServe::start(|r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/v0/beads/issues/t-gone") | ("POST", "/v0/beads/issues/t-gone:close") => problem(
            404,
            json!({"code": "not_found", "detail": "no issue or wisp with that id"}),
        ),
        ("POST", "/v0/beads/issues/t-1:claim") => problem(
            409,
            json!({"code": "already_claimed", "detail": "issue is claimed by another actor",
                   "assignee": "bob"}),
        ),
        ("GET", "/v0/beads/issues/t-none") => problem(
            404,
            json!({"code": "not_found", "detail": "no issue or wisp with that id"}),
        ),
        // Another client deletes the parent after the check.
        ("GET", "/v0/beads/issues/t-race") => ok(detail("open", None)),
        ("POST", "/v0/beads/issues") | ("PATCH", "/v0/beads/issues/t-1") => problem(
            400,
            json!({"code": "invalid_argument",
                   "detail": "`parent_id` names no issue in this workspace"}),
        ),
        ("POST", "/v0/beads/issues/t-1:close") => Answer {
            status: 500,
            body: "plain text".to_owned(),
            delay: Duration::ZERO,
        },
        _ => no_route(),
    })
    .await;
    let client = server.client();
    let gone = BeadId::from("t-gone");
    let id = BeadId::from("t-1");
    let parent = BeadId::from("t-none");
    let race = BeadId::from("t-race");

    assert_eq!(
        client.show(&gone).await,
        Err(BeadsError::NotFound(gone.clone()))
    );
    assert_eq!(
        client.close(&gone, "").await,
        Err(BeadsError::NotFound(gone))
    );
    let Err(BeadsError::Http {
        status: 409,
        code,
        message,
        request,
    }) = client.claim(&id).await
    else {
        panic!("expected a refused claim");
    };
    assert_eq!(code, "already_claimed");
    assert_eq!(message, "issue is claimed by another actor: bob");
    assert_eq!(request, "POST /v0/beads/issues/t-1:claim");
    let new = NewBead {
        parent: Some(parent.clone()),
        ..NewBead::task("New")
    };
    assert_eq!(
        client.create(&new).await,
        Err(BeadsError::NotFound(parent.clone()))
    );
    let edit = BeadEdit {
        parent: Some(Some(parent.clone())),
        ..BeadEdit::default()
    };
    assert_eq!(
        client.edit(&id, &edit).await,
        Err(BeadsError::NotFound(parent))
    );
    // The caller writes metadata with the `bd` CLI.
    assert!(!client.writes_metadata());
    let edit = BeadEdit {
        metadata: [("key".to_owned(), None)].into(),
        ..BeadEdit::default()
    };
    assert!(matches!(
        client.edit(&id, &edit).await,
        Err(BeadsError::Unsupported(_))
    ));
    let writes = |seen: Vec<Seen>| seen.iter().filter(|r| r.method != "GET").count();
    assert_eq!(writes(server.seen()), 2, "no write with an unknown parent");
    let new = NewBead {
        parent: Some(race.clone()),
        ..NewBead::task("New")
    };
    assert_eq!(
        client.create(&new).await,
        Err(BeadsError::NotFound(race.clone()))
    );
    let edit = BeadEdit {
        parent: Some(Some(race.clone())),
        ..BeadEdit::default()
    };
    assert_eq!(
        client.edit(&id, &edit).await,
        Err(BeadsError::NotFound(race))
    );
    assert!(matches!(
        client.close(&id, "").await,
        Err(BeadsError::Http { status: 500, message, .. }) if message == "plain text"
    ));
    // A route that the server does not know is not an unknown bead.
    assert!(matches!(
        client.reopen(&id).await,
        Err(BeadsError::Http { status: 404, .. })
    ));

    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let nobody = HttpClient::new(HttpConfig {
        addr: closed,
        ..server.config()
    });
    assert!(matches!(
        nobody.list_all().await,
        Err(BeadsError::Io { .. })
    ));
}

#[tokio::test]
async fn a_write_of_more_than_one_bead_is_one_request_for_each_bead() {
    let server = FakeServe::start(|r| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/v0/beads/issues/t-gone:claim") => problem(
            404,
            json!({"code": "not_found", "detail": "no issue or wisp with that id"}),
        ),
        ("POST", "/v0/beads/issues/t-2:claim") => problem(
            409,
            json!({"code": "already_claimed", "detail": "issue is claimed by another actor",
                   "assignee": "bob"}),
        ),
        ("POST" | "PATCH", _) => ok(json!({"issue": detail("open", None)})),
        _ => no_route(),
    })
    .await;
    let client = server.client();
    let ids = ["t-1", "t-gone", "t-2", "t-3"].map(BeadId::from);

    // A refused bead does not stop the requests for the next beads.
    let err = client.claim_all(&ids).await.unwrap_err();
    let BeadsError::SomeFailed { total, failed } = &err else {
        panic!("unexpected {err:?}");
    };
    assert_eq!(*total, 4);
    let failed_ids: Vec<&str> = failed.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(failed_ids, ["t-gone", "t-2"]);
    assert!(
        failed[1].1.contains("claimed by another actor: bob"),
        "{err}"
    );

    let ok_ids = [ids[0].clone(), ids[3].clone()];
    client
        .set_status_all(&ok_ids, BeadStatus::Deferred)
        .await
        .unwrap();
    client.close_all(&ok_ids, " done ").await.unwrap();
    client.reopen_all(&ok_ids).await.unwrap();
    client.reopen_all(&[]).await.unwrap();
    // One bead gives the error of the write for one bead.
    assert_eq!(
        client.claim_all(&ids[1..2]).await,
        Err(BeadsError::NotFound(ids[1].clone()))
    );

    let sent: Vec<(String, String, Value)> = server
        .seen()
        .into_iter()
        .map(|r| (r.method, r.path, r.body))
        .collect();
    let actor = json!({"actor": "tester"});
    let patch = json!({"actor": "tester", "patch": {"status": "deferred"}});
    let reason = json!({"actor": "tester", "reason": "done"});
    let expected = [
        ("POST", "/v0/beads/issues/t-1:claim", &actor),
        ("POST", "/v0/beads/issues/t-gone:claim", &actor),
        ("POST", "/v0/beads/issues/t-2:claim", &actor),
        ("POST", "/v0/beads/issues/t-3:claim", &actor),
        ("PATCH", "/v0/beads/issues/t-1", &patch),
        ("PATCH", "/v0/beads/issues/t-3", &patch),
        ("POST", "/v0/beads/issues/t-1:close", &reason),
        ("POST", "/v0/beads/issues/t-3:close", &reason),
        ("POST", "/v0/beads/issues/t-1:reopen", &actor),
        ("POST", "/v0/beads/issues/t-3:reopen", &actor),
        ("POST", "/v0/beads/issues/t-gone:claim", &actor),
    ];
    let expected: Vec<(String, String, Value)> = expected
        .into_iter()
        .map(|(m, p, b)| (m.to_owned(), p.to_owned(), b.clone()))
        .collect();
    assert_eq!(sent, expected);
}

#[tokio::test]
async fn a_write_of_more_than_one_bead_stops_when_the_server_does_not_answer() {
    let server = FakeServe::start(|r| match r.method.as_str() {
        // The write check finds that the change is not in place.
        "GET" => ok(detail("open", None)),
        _ => Answer {
            delay: Duration::from_secs(5),
            ..ok(json!({}))
        },
    })
    .await;
    let client = HttpClient::new(HttpConfig {
        timeout: Duration::from_millis(300),
        ..server.config()
    });
    let ids = ["t-1", "t-2", "t-3"].map(BeadId::from);

    let err = client.close_all(&ids, "").await.unwrap_err();
    let BeadsError::SomeFailed { total: 3, failed } = &err else {
        panic!("unexpected {err:?}");
    };
    let failed_ids: Vec<&str> = failed.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(failed_ids, ["t-1", "t-2", "t-3"]);
    assert!(failed[0].1.contains("did not finish"), "{err}");
    assert!(failed[1].1.contains("sent no request"), "{err}");
    assert_eq!(failed[1].1, failed[2].1);
    let paths: Vec<String> = server.seen().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        ["/v0/beads/issues/t-1:close", "/v0/beads/issues/t-1"],
        "no request for the next beads"
    );
}

#[tokio::test]
async fn a_timed_out_write_is_checked_with_show() {
    let show_status = Arc::new(Mutex::new("in_progress"));
    let status = Arc::clone(&show_status);
    let server = FakeServe::start(move |r| match r.method.as_str() {
        "GET" => ok(detail(*status.lock().unwrap(), Some("tester"))),
        _ => Answer {
            delay: Duration::from_secs(5),
            ..ok(json!({}))
        },
    })
    .await;
    let client = HttpClient::new(HttpConfig {
        timeout: Duration::from_millis(300),
        ..server.config()
    });
    let id = BeadId::from("t-1");
    assert_eq!(client.claim(&id).await, Ok(()), "the claim is in place");

    *show_status.lock().unwrap() = "open";
    let result = client.claim(&id).await;
    assert!(
        matches!(&result, Err(BeadsError::Timeout { command, .. }) if command == "serve POST /v0/beads/issues/t-1:claim"),
        "{result:?}"
    );
    let methods: Vec<String> = server.seen().into_iter().map(|r| r.method).collect();
    assert_eq!(methods, ["POST", "GET", "POST", "GET"]);
}

#[tokio::test]
async fn check_compares_the_workspace_and_the_operations() {
    let workspace = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let served: PathBuf = workspace.path().join(".beads");
    std::fs::create_dir(&served).unwrap();
    let capabilities = Arc::new(Mutex::new(vec![
        "issues.list",
        "issues.get",
        "issues.create",
        "issues.update",
        "issues.claim",
        "issues.close",
        "issues.reopen",
        "ready.list",
        "events.read",
    ]));
    let route_capabilities = Arc::clone(&capabilities);
    let route_dir = served.clone();
    let server = FakeServe::start(move |r| match r.path.as_str() {
        "/v0/beads/context" => ok(json!({
            "api_version": "v0",
            "bd_version": "1.3.4",
            "beads_dir": route_dir,
            "capabilities": *route_capabilities.lock().unwrap(),
            "schema_version": 1,
        })),
        _ => no_route(),
    })
    .await;
    let client = server.client();

    client.check(&served).await.unwrap();
    assert_eq!(client.version().await.unwrap().version, "1.3.4");
    assert_eq!(client.where_info().await.unwrap().path, served);
    let Err(BeadsError::Server { message, .. }) = client.check(other.path()).await else {
        panic!("expected another workspace");
    };
    assert!(message.contains("serves the workspace"), "{message}");

    capabilities
        .lock()
        .unwrap()
        .retain(|c| *c != "issues.reopen");
    let Err(BeadsError::Server { message, .. }) = client.check(&served).await else {
        panic!("expected a missing operation");
    };
    assert!(message.ends_with("issues.reopen"), "{message}");
}

#[tokio::test]
async fn journal_poll_starts_at_the_head_and_reports_gaps() {
    let lines: Vec<Value> = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events_tail_v1_3.jsonl"),
    )
    .unwrap()
    .lines()
    .map(|l| serde_json::from_str(l).unwrap())
    .collect();
    let server = FakeServe::start(move |r| {
        let since = r
            .path
            .strip_prefix("/v0/beads/events?since=")
            .and_then(|rest| rest.strip_suffix("&limit=1000"))
            .unwrap_or_default();
        match since {
            "9223372036854775807" => ok(json!({"head": 5, "records": []})),
            "5" => ok(json!({"head": 7, "records": lines[5..7]})),
            "7" => problem(
                410,
                json!({"code": "events_journal_truncated", "floor": 9, "head": 10}),
            ),
            // A new journal: its head is below the last record.
            "10" => ok(json!({"head": 3, "records": []})),
            _ => no_route(),
        }
    })
    .await;
    let mut journal = server.client().follow_journal(None);
    let mut events = Vec::new();
    loop {
        let event = tokio::time::timeout(GENEROUS_TIMEOUT, journal.recv())
            .await
            .unwrap()
            .unwrap();
        let stop = matches!(event, JournalEvent::Stopped(_));
        events.push(event);
        if stop {
            break;
        }
    }
    let seqs: Vec<Option<u64>> = events
        .iter()
        .map(|e| match e {
            JournalEvent::Record(r) => Some(r.seq),
            _ => None,
        })
        .collect();
    assert_eq!(seqs, [Some(6), Some(7), None, None, None]);
    assert_eq!(events[2], JournalEvent::Gap);
    assert_eq!(events[3], JournalEvent::Gap);
    assert_eq!(events[4], JournalEvent::Stopped(JournalStop::Unsupported));
}

#[tokio::test]
async fn journal_poll_stops_when_the_journal_is_off() {
    let server = FakeServe::start(|_| {
        problem(
            409,
            json!({"code": "events_journal_disabled", "detail": "the events journal is off"}),
        )
    })
    .await;
    let mut journal = server.client().follow_journal(None);
    let event = tokio::time::timeout(GENEROUS_TIMEOUT, journal.recv())
        .await
        .unwrap();
    assert_eq!(event, Some(JournalEvent::Stopped(JournalStop::Disabled)));
}
