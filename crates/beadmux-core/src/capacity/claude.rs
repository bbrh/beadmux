//! The limits of Claude Code, from the JSON that it gives to its status line
//! command (<https://code.claude.com/docs/en/statusline>).
//!
//! Claude Code runs the command also without a new answer of its API, for
//! example after a change of the permission mode, and repeats the old
//! numbers. Thus the time of the run is not the time of the observation.
//! [`record`] accepts a sample only when the same session got an answer since
//! its last run: the time that it waited for the API grew, or a number
//! changed. The first run of a session only gives the values to compare with.
//! Claude Code runs the command at the start of each session, before the
//! first answer, so this loses no sample.
//!
//! The observation can be earlier than its record: Claude Code hides the
//! status line during a dialog, and runs the command later.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::cache::{self, CachedLimit, CachedWindow, Record, Sample};
use super::{CLOCK_SKEW, Provider, Reason, WindowKind, reset_time};
use crate::error::Result;
use crate::fsutil::{read_optional, write_private_json};
use crate::paths::Paths;

/// All windows of the status line belong to the account, so they are one
/// limit.
pub const LIMIT_ID: &str = "account";

/// The longest wait for another recorder. The status line must not wait
/// longer. The next run of the session then records the sample.
const LOCK_WAIT: Duration = Duration::from_millis(200);
const LOCK_POLL: Duration = Duration::from_millis(10);

/// The most sessions that the recorder remembers.
const MAX_SESSIONS: usize = 64;

/// What [`record`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// A new sample, or the reason why there is none, is in the cache.
    Stored,
    /// The session got no answer of the API since its last run.
    NothingNew,
    /// The input has no session or no API time.
    Unusable,
    /// Another recorder holds the lock.
    Busy,
}

#[derive(Deserialize)]
struct Input {
    session_id: Option<String>,
    cost: Option<Cost>,
    rate_limits: Option<Value>,
}

#[derive(Deserialize)]
struct Cost {
    total_api_duration_ms: Option<f64>,
}

/// The last run of the status line of one session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Seen {
    at: DateTime<Utc>,
    api_ms: f64,
    windows: Vec<CachedWindow>,
}

impl Seen {
    /// True when the session got an answer of the API after `self`. A window
    /// that is gone is no sign: Claude Code drops it at its reset time.
    fn answered(&self, api_ms: f64, windows: &[CachedWindow]) -> bool {
        let known = |new: &CachedWindow| {
            self.windows.iter().any(|old| {
                (old.kind, old.used_percent, old.resets_at)
                    == (new.kind, new.used_percent, new.resets_at)
            })
        };
        api_ms > self.api_ms || !windows.iter().all(known)
    }
}

/// Records the limits in `input`, the input of one run of the status line.
/// It blocks the thread for a short time.
pub fn record(paths: &Paths, input: &[u8], now: DateTime<Utc>) -> Result<Recorded> {
    let Ok(Input {
        session_id: Some(session),
        cost: Some(Cost {
            total_api_duration_ms: Some(api_ms),
        }),
        rate_limits,
    }) = serde_json::from_slice(input)
    else {
        return Ok(Recorded::Unusable);
    };
    let parsed = windows(rate_limits.as_ref(), now);
    let windows = parsed.clone().unwrap_or_default();

    let lock = cache::open_lock(paths, Provider::Claude)?;
    let start = Instant::now();
    while !cache::try_lock(paths, &lock)? {
        if start.elapsed() >= LOCK_WAIT {
            return Ok(Recorded::Busy);
        }
        std::thread::sleep(LOCK_POLL);
    }

    let file = sessions_file(paths);
    let mut sessions: BTreeMap<String, Seen> = read_optional(&file)?
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let old = sessions.get(&session);
    let answered = old.is_some_and(|old| old.answered(api_ms, &windows));
    let same = old.is_some_and(|old| {
        !answered
            && old.api_ms == api_ms
            && old.windows.len() == windows.len()
            && now - old.at < TimeDelta::hours(1)
    });
    if same {
        return Ok(Recorded::NothingNew);
    }
    let seen = Seen {
        at: now,
        api_ms,
        windows: windows.clone(),
    };
    sessions.insert(session, seen);
    while sessions.len() > MAX_SESSIONS {
        let oldest = sessions.iter().min_by_key(|(_, seen)| seen.at);
        let Some(id) = oldest.map(|(id, _)| id.clone()) else {
            break;
        };
        sessions.remove(&id);
    }
    // First the state, then the sample. A stop between them loses a sample.
    // The other order could record an old sample as a new one.
    // Thus this write waits for the disk, and the sample does not.
    write_private_json(&file, &sessions, true)?;
    if !answered {
        return Ok(Recorded::NothingNew);
    }

    let mut record = cache::load(paths, Provider::Claude)
        .ok()
        .flatten()
        .unwrap_or_default();
    record.checked_at = Some(now);
    record.problem = match parsed {
        Err(reason) => Some(reason),
        Ok(_) if windows.is_empty() => Some(Reason::UnsupportedLogin),
        Ok(_) => {
            merge(&mut record, windows, now);
            None
        }
    };
    cache::store(paths, Provider::Claude, record)?;
    Ok(Recorded::Stored)
}

fn sessions_file(paths: &Paths) -> PathBuf {
    paths.capacity_work_dir().join("claude-sessions.json")
}

/// Puts `new` into the sample. An older window that is not in `new` keeps its
/// own time, until its reset.
fn merge(record: &mut Record, mut new: Vec<CachedWindow>, now: DateTime<Utc>) {
    let old = record.sample.take();
    let old_time = old.as_ref().map(|sample| sample.observed_at);
    // Another session can have recorded a newer sample during the wait for
    // the lock. A time far in the future comes from a wrong clock.
    let newer = |time: DateTime<Utc>| time > now && time - now < CLOCK_SKEW;
    let limits = old.into_iter().flat_map(|sample| sample.limits);
    for window in limits.flat_map(|limit| limit.windows) {
        match new.iter_mut().find(|other| other.kind == window.kind) {
            Some(other) if newer(window.observed_at) => *other = window,
            Some(_) => {}
            None if window.ended(now) => {}
            None => new.push(window),
        }
    }
    record.sample = Some(Sample {
        observed_at: old_time.filter(|time| newer(*time)).unwrap_or(now),
        ordinary_usage_allowed: None,
        limits: vec![CachedLimit {
            id: LIMIT_ID.to_owned(),
            name: LIMIT_ID.to_owned(),
            reached: false,
            windows: new,
        }],
    });
}

/// The windows of the field `rate_limits`. No field gives no window.
fn windows(
    limits: Option<&Value>,
    now: DateTime<Utc>,
) -> std::result::Result<Vec<CachedWindow>, Reason> {
    const WINDOWS: [(&str, WindowKind, Option<u64>); 3] = [
        ("five_hour", WindowKind::FiveHour, Some(5 * 60)),
        ("seven_day", WindowKind::SevenDay, Some(7 * 24 * 60)),
        ("spend_limit", WindowKind::Spend, None),
    ];
    let limits = match limits {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(limits)) => limits,
        Some(_) => return Err(Reason::Malformed),
    };
    let mut found = Vec::new();
    for (key, kind, duration_minutes) in WINDOWS {
        let Some(window) = limits.get(key).filter(|window| !window.is_null()) else {
            continue;
        };
        let used_percent = window
            .get("used_percentage")
            .and_then(Value::as_f64)
            .filter(|used| *used >= 0.0)
            .ok_or(Reason::Malformed)?;
        let duration_minutes = duration_minutes.or_else(|| {
            match window.get("period").and_then(Value::as_str)? {
                "daily" => Some(24 * 60),
                "weekly" => Some(7 * 24 * 60),
                // The length of a month is not constant.
                _ => None,
            }
        });
        found.push(CachedWindow {
            kind,
            observed_at: now,
            used_percent,
            duration_minutes,
            resets_at: window
                .get("resets_at")
                .and_then(Value::as_i64)
                .and_then(|seconds| reset_time(seconds, now)),
        });
    }
    Ok(found)
}
