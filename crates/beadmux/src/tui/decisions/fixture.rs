//! Decision records for the tests of the inbox, about the beads of
//! [`crate::tui::testutil::beads`].

use beadmux_beads::BeadId;
use beadmux_core::decisions::memory::MemoryBackend;
use beadmux_core::decisions::{
    Choice, DecisionOption, Decisions, Inspection, Kind, Question, Reply,
};
use chrono::{DateTime, TimeDelta, Utc};

/// The session of [`crate::tui::testutil::sessions`] that waits at a
/// dialog: the agent on `bdtest-hkd.1`.
pub const WAITING: &str = "bdm-bdtest-hkd_1";
/// The session that asks: the agent on `bdtest-hkd.2`.
pub const ASKER: &str = "bdm-bdtest-hkd_2";

/// A backend with three of the beads of the test tree.
pub fn backend() -> MemoryBackend {
    let backend = MemoryBackend::new();
    backend.add_task("bdtest-hkd.1", "Login form");
    backend.add_task("bdtest-hkd.2", "Session store");
    backend.add_task("bdtest-hkd.3", "Logout button");
    backend
}

pub fn service(backend: &MemoryBackend) -> Decisions<MemoryBackend> {
    let clock = backend.clone();
    Decisions::new(backend.clone(), "Operator").with_clock(move || clock.now())
}

/// A question about `target` from the session [`ASKER`].
pub fn question(target: &str) -> Question {
    let option = |id: &str, label: &str, consequence: Option<&str>| DecisionOption {
        id: id.to_owned(),
        label: label.to_owned(),
        consequence: consequence.map(str::to_owned),
    };
    Question {
        kind: Kind::TradeOff,
        title: "Store the sessions in redis or in the database?".to_owned(),
        context: "The store needs a TTL.\nThe database has no TTL.".to_owned(),
        target: Some(BeadId::from(target)),
        blocks: vec![BeadId::from(target)],
        options: vec![
            option("redis", "Use redis", Some("One more service to operate")),
            option("db", "Use the database", None),
        ],
        recommended: "redis".to_owned(),
        rationale: "redis has a TTL for each key.".to_owned(),
        proceed: "The login form.".to_owned(),
        evidence: vec!["src/session/store.rs:12".to_owned()],
        key: None,
        run: None,
        session: Some(ASKER.to_owned()),
        scope_token: None,
        supersedes: None,
    }
}

pub fn choose(option: &str) -> Reply {
    Reply {
        choice: Choice::Option(option.to_owned()),
        reason: Some("The team knows redis.".to_owned()),
    }
}

/// The time of the tests: 12 minutes after the last write of `backend`.
pub fn later(backend: &MemoryBackend) -> DateTime<Utc> {
    backend.now() + TimeDelta::minutes(12)
}

pub async fn load(decisions: &Decisions<MemoryBackend>) -> Vec<Inspection> {
    let records = decisions.list().await.unwrap();
    decisions.inspect_all(records).await.unwrap()
}

/// Three records: `d-1` is open and about `bdtest-hkd.2`, `d-2` is
/// deferred and about `bdtest-hkd.3`, and `d-3` has an answer that waits
/// for the session [`ASKER`].
pub async fn records(backend: &MemoryBackend) -> Vec<Inspection> {
    let decisions = service(backend);
    decisions.ask(&question("bdtest-hkd.2")).await.unwrap();
    let deferred = Question {
        title: "Remove the old logout page?".to_owned(),
        session: None,
        ..question("bdtest-hkd.3")
    };
    let deferred = decisions.ask(&deferred).await.unwrap().record.id;
    decisions
        .defer(&deferred, Some("After the release."))
        .await
        .unwrap();
    let answered = Question {
        title: "Keep the password rules?".to_owned(),
        ..question("bdtest-hkd.1")
    };
    let answered = decisions.ask(&answered).await.unwrap().record.id;
    decisions.answer(&answered, &choose("db")).await.unwrap();
    load(&decisions).await
}
