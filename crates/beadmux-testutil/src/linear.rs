//! A fake Linear API for the tests with the real `bd`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

/// The id of the team of [`fake_linear`], for `linear.team_id`.
pub const FAKE_LINEAR_TEAM: &str = "22222222-2222-4222-8222-222222222222";

/// Starts a Linear server on a local port and returns its address, for
/// `linear.api_endpoint`. It has one issue, `ENG-123`. It accepts each key and
/// ends with the test process.
///
/// # Panics
///
/// Panics when no local port is free.
pub fn fake_linear() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let address = listener.local_addr().expect("the local address");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || answer(stream));
        }
    });
    format!("http://{address}/graphql")
}

/// Answers one request. An error ends only this connection.
fn answer(stream: TcpStream) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let body = String::from_utf8_lossy(&body).replace(char::is_whitespace, "");
    let state = r#"{"id":"s1","name":"Todo","type":"unstarted"}"#;
    let team = format!(
        r#"{{"id":"{FAKE_LINEAR_TEAM}","key":"ENG","name":"Eng","states":{{"nodes":[{state}]}}}}"#
    );
    let issue = format!(
        r#"{{"id":"11111111-1111-4111-8111-111111111111","identifier":"ENG-123","number":123,
        "title":"Export the report","description":"Make a CSV export.",
        "url":"https://linear.app/acme/issue/ENG-123/export-the-report","priority":2,
        "state":{state},"team":{team},"labels":{{"nodes":[]}},"relations":{{"nodes":[]}},
        "children":{{"nodes":[]}},"createdAt":"2026-01-01T00:00:00.000Z",
        "updatedAt":"2026-01-02T00:00:00.000Z"}}"#
    );
    // The import filters on the number of the issue.
    let nodes = if body.contains(r#""number":{"eq":123}"#) {
        issue.as_str()
    } else {
        ""
    };
    let data = format!(
        r#"{{"data":{{"issue":{issue},"team":{team},"teams":{{"nodes":[{team}]}},
        "issues":{{"nodes":[{nodes}],"pageInfo":{{"hasNextPage":false,"endCursor":""}}}}}}}}"#
    );
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\
         content-length: {}\r\n\r\n{data}",
        data.len()
    )
    .ok()
}
