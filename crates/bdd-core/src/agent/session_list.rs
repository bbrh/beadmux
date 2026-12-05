//! The session list of an agent that selects its own session id
//! (`session_list_args`, ARCHITECTURE 8.1), for example the output of
//! `opencode session list --format json`.
//!
//! The list has the sessions of all directories of the agent project, for
//! OpenCode all worktrees of the git repository. [`select_session`] finds
//! the session of one agent session: the oldest session in its directory
//! that the agent made during its run, with an id that no other record has.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::session::model::is_valid_agent_session_id;

/// One session in the session list of an agent.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListedSession {
    /// The agent session id, for example `ses_…`.
    pub id: String,
    /// The directory where the agent made the session.
    pub directory: PathBuf,
    /// The time when the agent made the session, in milliseconds since the
    /// Unix epoch.
    pub created: i64,
}

/// Parses a session list: a JSON array of objects with `id`, `directory`
/// and `created`. Other fields are ignored, and so is an entry without these
/// fields. An output with only white space is an empty list: OpenCode
/// writes nothing when the project has no sessions.
pub fn parse_session_list(text: &str) -> Result<Vec<ListedSession>, serde_json::Error> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let entries: Vec<Value> = serde_json::from_str(text)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

/// The conditions of [`select_session`].
#[derive(Debug, Clone, Copy)]
pub struct SessionQuery<'a> {
    /// The canonical working directory of the agent session.
    pub workdir: &'a Path,
    /// The start of the run of the agent session.
    pub after: DateTime<Utc>,
    /// The end of the run, when it ended.
    pub before: Option<DateTime<Utc>>,
    /// The agent session ids of the other records.
    pub claimed: &'a HashSet<String>,
}

/// Selects the session of an agent session from the list: the oldest
/// session with a valid id that no other record claims, made in the run,
/// in the working directory. `canonical` gives the canonical form of a
/// listed directory. It runs only for a session in the run.
pub fn select_session<'a>(
    listed: &'a [ListedSession],
    query: &SessionQuery<'_>,
    canonical: impl Fn(&Path) -> PathBuf,
) -> Option<&'a ListedSession> {
    let after = query.after.timestamp_millis();
    let before = query.before.map(|at| at.timestamp_millis());
    listed
        .iter()
        .filter(|s| s.created >= after && before.is_none_or(|before| s.created <= before))
        .filter(|s| is_valid_agent_session_id(&s.id) && !query.claimed.contains(&s.id))
        .filter(|s| s.directory == query.workdir || canonical(&s.directory) == query.workdir)
        .min_by_key(|s| s.created)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    /// The output of `opencode session list --format json` of OpenCode 1.18.3.
    const OPENCODE: &str = r#"[
  {
    "id": "ses_dbcbbc96cffe909Gt17990mrAk",
    "title": "Listing files in current directory",
    "updated": 1796424903555,
    "created": 1796424873619,
    "projectId": "21a3327836a0b6a81212e0f83ad935199c3100e1",
    "directory": "/repo/.bdd/worktrees/bdd-x_1"
  },
  {
    "id": "ses_dbcbc5d3cffeSSC6mHvmBJWQTz",
    "title": "New session - 2026-12-04T22:53:55.779Z",
    "updated": 1796424835990,
    "created": 1796424835779,
    "projectId": "21a3327836a0b6a81212e0f83ad935199c3100e1",
    "directory": "/repo"
  }
]"#;

    fn at(millis: i64) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(millis).single().unwrap()
    }

    fn listed(id: &str, directory: &str, created: i64) -> ListedSession {
        ListedSession {
            id: id.to_owned(),
            directory: PathBuf::from(directory),
            created,
        }
    }

    #[test]
    fn parses_the_opencode_list() {
        let sessions = parse_session_list(OPENCODE).unwrap();
        assert_eq!(
            sessions,
            vec![
                listed(
                    "ses_dbcbbc96cffe909Gt17990mrAk",
                    "/repo/.bdd/worktrees/bdd-x_1",
                    1_796_424_873_619
                ),
                listed("ses_dbcbc5d3cffeSSC6mHvmBJWQTz", "/repo", 1_796_424_835_779),
            ]
        );
        assert_eq!(parse_session_list(" \n").unwrap(), vec![]);
        assert_eq!(parse_session_list("[]").unwrap(), vec![]);
        let partial = r#"[{"id": "a"}, {"id": "b", "directory": "/d", "created": 5}]"#;
        assert_eq!(
            parse_session_list(partial).unwrap(),
            vec![listed("b", "/d", 5)]
        );
        assert!(parse_session_list("Error: no project").is_err());
        assert!(parse_session_list(r#"{"id": "a"}"#).is_err());
    }

    #[test]
    fn selects_the_oldest_free_session_of_the_run_in_the_directory() {
        let list = vec![
            listed("ses_old", "/repo", 900),
            listed("ses_other_dir", "/repo/wt", 1_100),
            listed("ses_late", "/repo", 1_500),
            listed("ses_first", "/repo", 1_200),
            listed("-bad", "/repo", 1_050),
            listed("ses_after_end", "/repo", 2_500),
        ];
        let claimed = HashSet::new();
        let mut query = SessionQuery {
            workdir: Path::new("/repo"),
            after: at(1_000),
            before: None,
            claimed: &claimed,
        };
        let select = |query: &SessionQuery<'_>| {
            select_session(&list, query, Path::to_path_buf).map(|s| s.id.as_str())
        };
        assert_eq!(select(&query), Some("ses_first"));

        let claimed: HashSet<String> = ["ses_first".to_owned()].into();
        query.claimed = &claimed;
        assert_eq!(select(&query), Some("ses_late"));

        query.before = Some(at(1_400));
        assert_eq!(select(&query), None);

        query.workdir = Path::new("/repo/wt");
        query.before = None;
        assert_eq!(select(&query), Some("ses_other_dir"));
    }

    #[test]
    fn compares_the_canonical_directories() {
        let list = vec![listed("ses_a", "/tmp/w", 10)];
        let claimed = HashSet::new();
        let query = SessionQuery {
            workdir: Path::new("/private/tmp/w"),
            after: at(0),
            before: None,
            claimed: &claimed,
        };
        assert_eq!(select_session(&list, &query, Path::to_path_buf), None);
        let canonical = |dir: &Path| Path::new("/private").join(dir.strip_prefix("/").unwrap());
        assert_eq!(
            select_session(&list, &query, canonical).map(|s| s.id.as_str()),
            Some("ses_a")
        );
    }
}
