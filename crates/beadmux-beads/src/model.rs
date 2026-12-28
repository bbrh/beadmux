//! Bead data types. The field names follow the `bd --json` output of `bd` 1.0.5 and
//! `bd` 1.3.4.
//!
//! The types are tolerant: unknown fields are ignored, unknown enum values map
//! to `Other`, and missing optional fields get their default value.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::BeadsError;

/// The id of a bead, for example `bdtest-hkd.2`.
///
/// The order is the natural order: `x.2` comes before `x.10`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BeadId(pub String);

impl BeadId {
    /// Makes an id from a string.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the id as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns true for a reference to another project: `external:<project>:<capability>`.
    pub fn is_external(&self) -> bool {
        self.0.starts_with("external:")
    }
}

impl fmt::Display for BeadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for BeadId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for BeadId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl AsRef<str> for BeadId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Ord for BeadId {
    fn cmp(&self, other: &Self) -> Ordering {
        natural_cmp(&self.0, &other.0)
    }
}

impl PartialOrd for BeadId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compares two strings in natural order: digit runs compare as numbers.
///
/// Two different strings never compare as equal, so the order agrees with `Eq`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut left = Chunks::new(a);
    let mut right = Chunks::new(b);
    loop {
        match (left.next(), right.next()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = match (is_digits(x), is_digits(y)) {
                    (true, true) => cmp_digits(x, y),
                    _ => x.cmp(y),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn is_digits(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

fn cmp_digits(x: &str, y: &str) -> Ordering {
    let x = x.trim_start_matches('0');
    let y = y.trim_start_matches('0');
    x.len().cmp(&y.len()).then_with(|| x.cmp(y))
}

/// Splits a string into runs of ASCII digits and runs of other characters.
struct Chunks<'a> {
    rest: &'a str,
}

impl<'a> Chunks<'a> {
    fn new(s: &'a str) -> Self {
        Self { rest: s }
    }
}

impl<'a> Iterator for Chunks<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let first = self.rest.as_bytes().first()?;
        let digits = first.is_ascii_digit();
        let end = self
            .rest
            .find(|c: char| c.is_ascii_digit() != digits)
            .unwrap_or(self.rest.len());
        let (chunk, rest) = self.rest.split_at(end);
        self.rest = rest;
        Some(chunk)
    }
}

/// The stored status of a bead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadStatus {
    /// Ready for work.
    Open,
    /// Somebody works on the bead.
    InProgress,
    /// The status `blocked` was set on the bead.
    Blocked,
    /// The work is postponed.
    Deferred,
    /// The work is complete.
    Closed,
    /// A status that this version of `bdm` does not know.
    #[serde(other)]
    Other,
}

impl BeadStatus {
    /// Returns the `bd` name of the status, or `"other"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Deferred => "deferred",
            Self::Closed => "closed",
            Self::Other => "other",
        }
    }

    /// Returns true for a status that `bd update --status` can set: all
    /// statuses but `closed` and `other`. `bd update --status closed` does
    /// not set a close reason.
    pub fn is_settable(self) -> bool {
        !matches!(self, Self::Closed | Self::Other)
    }
}

/// The kind of a dependency between two beads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DepKind {
    /// The target must close before this bead is ready.
    Blocks,
    /// The target is the parent of this bead.
    ParentChild,
    /// A loose relation.
    Related,
    /// This bead was found during work on the target.
    DiscoveredFrom,
    /// This bead tracks the target.
    Tracks,
    /// A kind that this version of `bdm` does not know.
    #[serde(other)]
    Other,
}

/// One dependency edge from `bd list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    /// The bead that has the dependency.
    pub issue_id: BeadId,
    /// The target. It can be `external:<project>:<capability>`.
    pub depends_on_id: BeadId,
    /// The kind of the dependency.
    #[serde(rename = "type")]
    pub kind: DepKind,
    /// The time when the dependency was added.
    #[serde(default, deserialize_with = "lenient_time")]
    pub created_at: Option<DateTime<Utc>>,
}

/// One bead from `bd list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bead {
    /// The bead id.
    pub id: BeadId,
    /// The title.
    pub title: String,
    /// The description, as markdown.
    #[serde(default)]
    pub description: Option<String>,
    /// The design notes, as markdown.
    #[serde(default)]
    pub design: Option<String>,
    /// The acceptance criteria, as markdown.
    #[serde(default)]
    pub acceptance_criteria: Option<String>,
    /// Free notes, as markdown.
    #[serde(default)]
    pub notes: Option<String>,
    /// The stored status.
    pub status: BeadStatus,
    /// The priority. 0 is the highest.
    pub priority: u8,
    /// The type: task, bug, feature, epic, chore, and others.
    pub issue_type: String,
    /// The person or agent that works on the bead.
    #[serde(default)]
    pub assignee: Option<String>,
    /// The owner of the bead.
    #[serde(default)]
    pub owner: Option<String>,
    /// The parent bead.
    #[serde(default)]
    pub parent: Option<BeadId>,
    /// The labels.
    #[serde(default, deserialize_with = "null_as_default")]
    pub labels: Vec<String>,
    /// The dependency edges. `bd` gives `null` or no field when there are none.
    #[serde(default)]
    pub dependencies: Option<Vec<Dependency>>,
    /// The number of comments.
    #[serde(default, deserialize_with = "null_as_default")]
    pub comment_count: u32,
    /// The time of creation.
    pub created_at: DateTime<Utc>,
    /// The time of the last change.
    pub updated_at: DateTime<Utc>,
    /// The time when the bead was closed.
    #[serde(default, deserialize_with = "lenient_time")]
    pub closed_at: Option<DateTime<Utc>>,
    /// The reason that was given when the bead was closed.
    #[serde(default)]
    pub close_reason: Option<String>,
    /// The custom metadata, each value as a text. A value that is not a text,
    /// for example a number or `null`, is its JSON text.
    #[serde(
        default,
        deserialize_with = "value_texts",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub metadata: BTreeMap<String, String>,
}

impl Bead {
    /// Returns the dependency edges, or an empty slice.
    pub fn deps(&self) -> &[Dependency] {
        self.dependencies.as_deref().unwrap_or_default()
    }

    /// Returns the parent: the `parent` field, or else the target of a
    /// `parent-child` dependency.
    pub fn parent_id(&self) -> Option<&BeadId> {
        self.parent.as_ref().or_else(|| {
            self.deps()
                .iter()
                .find(|d| d.kind == DepKind::ParentChild && d.issue_id == self.id)
                .map(|d| &d.depends_on_id)
        })
    }
}

/// A bead that `bd show --json` embeds in a dependency list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedBead {
    /// The bead id.
    pub id: BeadId,
    /// The title.
    #[serde(default)]
    pub title: String,
    /// The stored status.
    pub status: BeadStatus,
    /// The priority. 0 is the highest.
    #[serde(default)]
    pub priority: u8,
    /// The type.
    #[serde(default)]
    pub issue_type: String,
    /// The person or agent that works on the bead.
    #[serde(default)]
    pub assignee: Option<String>,
    /// The kind of the dependency.
    #[serde(rename = "dependency_type")]
    pub kind: DepKind,
}

/// One bead from `bd show --json`, for the Details view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadDetail {
    /// The bead id.
    pub id: BeadId,
    /// The title.
    pub title: String,
    /// The description, as markdown.
    #[serde(default)]
    pub description: Option<String>,
    /// The design notes, as markdown.
    #[serde(default)]
    pub design: Option<String>,
    /// The acceptance criteria, as markdown.
    #[serde(default)]
    pub acceptance_criteria: Option<String>,
    /// Free notes, as markdown.
    #[serde(default)]
    pub notes: Option<String>,
    /// The stored status.
    pub status: BeadStatus,
    /// The priority. 0 is the highest.
    pub priority: u8,
    /// The type.
    pub issue_type: String,
    /// The person or agent that works on the bead.
    #[serde(default)]
    pub assignee: Option<String>,
    /// The owner of the bead.
    #[serde(default)]
    pub owner: Option<String>,
    /// The parent bead.
    #[serde(default)]
    pub parent: Option<BeadId>,
    /// The labels.
    #[serde(default, deserialize_with = "null_as_default")]
    pub labels: Vec<String>,
    /// The beads that this bead depends on. `bd` 1.0.5 and `bd` 1.3.4 do not
    /// include `external:` targets here.
    #[serde(default, deserialize_with = "null_as_default")]
    pub dependencies: Vec<LinkedBead>,
    /// The beads that depend on this bead, when `bd` gives them.
    #[serde(default, deserialize_with = "null_as_default")]
    pub dependents: Vec<LinkedBead>,
    /// The number of comments.
    #[serde(default, deserialize_with = "null_as_default")]
    pub comment_count: u32,
    /// The time of creation.
    pub created_at: DateTime<Utc>,
    /// The time of the last change.
    pub updated_at: DateTime<Utc>,
    /// The time when the bead was closed.
    #[serde(default, deserialize_with = "lenient_time")]
    pub closed_at: Option<DateTime<Utc>>,
    /// The reason that was given when the bead was closed.
    #[serde(default)]
    pub close_reason: Option<String>,
    /// The custom metadata, each value as a text. A value that is not a text,
    /// for example a number or `null`, is its JSON text.
    #[serde(
        default,
        deserialize_with = "value_texts",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub metadata: BTreeMap<String, String>,
}

/// One comment from `bd comments --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    /// The comment id. `bd` 1.0.5 and `bd` 1.3.4 give a UUID. A number is
    /// also accepted.
    #[serde(default, deserialize_with = "string_or_number")]
    pub id: String,
    /// The bead of the comment.
    pub issue_id: BeadId,
    /// The author.
    #[serde(default)]
    pub author: String,
    /// The text, as markdown.
    #[serde(default)]
    pub text: String,
    /// The time of creation.
    pub created_at: DateTime<Utc>,
}

/// The output of `bd where --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhereInfo {
    /// The workspace path, for example `<repo>/.beads`.
    pub path: PathBuf,
    /// The path of the database files.
    #[serde(default)]
    pub database_path: Option<PathBuf>,
    /// The id prefix of the workspace.
    #[serde(default)]
    pub prefix: Option<String>,
    /// The schema version of the JSON output.
    #[serde(default)]
    pub schema_version: Option<u32>,
}

/// The output of `bd version --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionInfo {
    /// The version, for example `1.0.5`.
    pub version: String,
    /// The source branch of the build.
    #[serde(default)]
    pub branch: Option<String>,
    /// The build kind, for example `Homebrew`.
    #[serde(default)]
    pub build: Option<String>,
    /// The schema version of the JSON output.
    #[serde(default)]
    pub schema_version: Option<u32>,
}

impl VersionInfo {
    /// Returns `(major, minor, patch)` when the version has this form.
    /// A suffix such as `-rc1` is ignored.
    pub fn semver(&self) -> Option<(u32, u32, u32)> {
        let core = self.version.trim_start_matches('v');
        let core = core.split(['-', '+']).next()?;
        let mut parts = core.split('.').map(str::parse::<u32>);
        let major = parts.next()?.ok()?;
        let minor = parts.next().unwrap_or(Ok(0)).ok()?;
        let patch = parts.next().unwrap_or(Ok(0)).ok()?;
        Some((major, minor, patch))
    }
}

/// The fields of a new bead, for [`crate::BeadsClient::create`]. The
/// default has a blank title and a blank type, so that `bd` refuses it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewBead {
    /// The title. It must not be blank.
    pub title: String,
    /// The type, for example `task`, `bug`, `feature`, `epic` or `chore`.
    /// It must not be blank. `bd` refuses a type that it does not know.
    pub issue_type: String,
    /// The priority from 0 (the highest) to [`NewBead::MAX_PRIORITY`].
    pub priority: u8,
    /// The parent of the new bead. `None` makes a root bead.
    pub parent: Option<BeadId>,
    /// The description. A blank description gives no description.
    pub description: String,
    /// The design notes. Blank: no design notes.
    pub design: String,
    /// The acceptance criteria. Blank: no acceptance criteria.
    pub acceptance_criteria: String,
    /// The notes. Blank: no notes.
    pub notes: String,
    /// The assignee. Blank: no assignee.
    pub assignee: String,
    /// The labels. `bd` also gives the new bead the labels of the parent.
    pub labels: Vec<String>,
    /// The custom metadata. `bd` keeps each value as a text.
    pub metadata: BTreeMap<String, String>,
}

impl NewBead {
    /// The lowest priority that `bd` accepts.
    pub const MAX_PRIORITY: u8 = 4;

    /// Makes an open task with priority 2, no parent and no other text.
    pub fn task(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            issue_type: "task".to_owned(),
            priority: 2,
            ..Self::default()
        }
    }

    /// Returns a copy without the spaces at the start and at the end of the
    /// text fields and the labels, or the reason why `bd` cannot create the
    /// bead. The labels of the copy are sorted, without blanks and doubles.
    pub(crate) fn checked(&self) -> Result<Self, BeadsError> {
        let title = self.title.trim();
        let issue_type = self.issue_type.trim();
        if title.is_empty() {
            return Err(BeadsError::InvalidNewBead("the title is empty".to_owned()));
        }
        if issue_type.is_empty() {
            return Err(BeadsError::InvalidNewBead("the type is empty".to_owned()));
        }
        if self.priority > Self::MAX_PRIORITY {
            return Err(BeadsError::InvalidNewBead(format!(
                "the priority must be 0 to {}, not {}",
                Self::MAX_PRIORITY,
                self.priority
            )));
        }
        Ok(Self {
            title: title.to_owned(),
            issue_type: issue_type.to_owned(),
            priority: self.priority,
            parent: self.parent.clone(),
            description: self.description.trim().to_owned(),
            design: self.design.trim().to_owned(),
            acceptance_criteria: self.acceptance_criteria.trim().to_owned(),
            notes: self.notes.trim().to_owned(),
            assignee: self.assignee.trim().to_owned(),
            labels: clean_labels(&self.labels),
            metadata: self.metadata.clone(),
        })
    }
}

/// The labels without the spaces at the start and at the end, sorted,
/// without blanks and doubles. `bd` keeps the labels in this order.
pub fn clean_labels(labels: &[String]) -> Vec<String> {
    let mut labels: Vec<String> = labels
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    labels.sort();
    labels.dedup();
    labels
}

/// The changes of a bead, for [`crate::BeadsClient::edit`]. A field with
/// the value `None` does not change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeadEdit {
    /// The new title. It must not be blank.
    pub title: Option<String>,
    /// The new type. It must not be blank. `bd` refuses a type that it does
    /// not know.
    pub issue_type: Option<String>,
    /// The new status: `open`, `in_progress`, `blocked` or `deferred`, as
    /// for [`crate::BeadsClient::set_status`].
    pub status: Option<BeadStatus>,
    /// The new priority, from 0 to [`NewBead::MAX_PRIORITY`].
    pub priority: Option<u8>,
    /// The new parent. `Some(None)` removes the parent.
    pub parent: Option<Option<BeadId>>,
    /// The new description. A blank description removes the description.
    pub description: Option<String>,
    /// The new design notes. Blank text removes the design notes.
    pub design: Option<String>,
    /// The new acceptance criteria. Blank text removes them.
    pub acceptance_criteria: Option<String>,
    /// The new notes. Blank text removes the notes.
    pub notes: Option<String>,
    /// The new assignee. A blank assignee removes the assignee.
    pub assignee: Option<String>,
    /// The new labels. They replace all labels. An empty list removes all
    /// labels.
    pub labels: Option<Vec<String>>,
    /// The changes of the custom metadata. `None` removes the key. `bd`
    /// keeps the other keys. `bd` stores a text that is a JSON number, for
    /// example `1.10`, as a number, so the text can change.
    pub metadata: BTreeMap<String, Option<String>>,
}

impl BeadEdit {
    /// Returns true when the edit changes no field.
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.issue_type.is_none()
            && self.status.is_none()
            && self.priority.is_none()
            && self.parent.is_none()
            && self.description.is_none()
            && self.design.is_none()
            && self.acceptance_criteria.is_none()
            && self.notes.is_none()
            && self.assignee.is_none()
            && self.labels.is_none()
            && self.metadata.is_empty()
    }

    /// Returns a copy without the spaces at the start and at the end of the
    /// text fields, with the labels as [`clean_labels`] gives them, or the
    /// reason why `bd` cannot make the change. A status that
    /// [`crate::BeadsClient::set_status`] refuses gives
    /// [`BeadsError::StatusNotAllowed`].
    pub(crate) fn checked(&self) -> Result<Self, BeadsError> {
        let invalid = |reason: &str| Err(BeadsError::InvalidEdit(reason.to_owned()));
        if self.is_empty() {
            return invalid("the edit changes no field");
        }
        let title = self.title.as_deref().map(str::trim);
        if title.is_some_and(str::is_empty) {
            return invalid("the title is empty");
        }
        let issue_type = self.issue_type.as_deref().map(str::trim);
        if issue_type.is_some_and(str::is_empty) {
            return invalid("the type is empty");
        }
        if let Some(priority) = self.priority.filter(|p| *p > NewBead::MAX_PRIORITY) {
            return invalid(&format!(
                "the priority must be 0 to {}, not {priority}",
                NewBead::MAX_PRIORITY
            ));
        }
        if let Some(status) = self.status.filter(|s| !s.is_settable()) {
            return Err(BeadsError::StatusNotAllowed(status));
        }
        // `bd` splits the value of `--set-metadata` at the first `=`.
        if self
            .metadata
            .keys()
            .any(|key| key.trim().is_empty() || key.contains('='))
        {
            return invalid("a metadata key is empty or contains `=`");
        }
        let trim = |text: &Option<String>| text.as_deref().map(|t| t.trim().to_owned());
        Ok(Self {
            title: title.map(str::to_owned),
            issue_type: issue_type.map(str::to_owned),
            status: self.status,
            priority: self.priority,
            parent: self.parent.clone(),
            description: trim(&self.description),
            design: trim(&self.design),
            acceptance_criteria: trim(&self.acceptance_criteria),
            notes: trim(&self.notes),
            assignee: trim(&self.assignee),
            labels: self.labels.as_deref().map(clean_labels),
            metadata: self.metadata.clone(),
        })
    }

    /// Returns true when the bead has all the values of the edit. The edit
    /// must come from [`BeadEdit::checked`].
    pub(crate) fn is_in(&self, detail: &BeadDetail) -> bool {
        fn same(edit: Option<&String>, value: Option<&String>) -> bool {
            edit.is_none_or(|e| e.as_str() == value.map_or("", String::as_str))
        }
        self.title.as_ref().is_none_or(|t| *t == detail.title)
            && self
                .issue_type
                .as_ref()
                .is_none_or(|t| *t == detail.issue_type)
            && self.status.is_none_or(|s| s == detail.status)
            && self.priority.is_none_or(|p| p == detail.priority)
            && self.parent.as_ref().is_none_or(|p| *p == detail.parent)
            && same(self.description.as_ref(), detail.description.as_ref())
            && same(self.design.as_ref(), detail.design.as_ref())
            && same(
                self.acceptance_criteria.as_ref(),
                detail.acceptance_criteria.as_ref(),
            )
            && same(self.notes.as_ref(), detail.notes.as_ref())
            && same(self.assignee.as_ref(), detail.assignee.as_ref())
            && self
                .labels
                .as_ref()
                .is_none_or(|l| *l == clean_labels(&detail.labels))
            && self
                .metadata
                .iter()
                .all(|(key, value)| detail.metadata.get(key) == value.as_ref())
    }
}

/// The output of `bd create --json`. The client reads only the id.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CreatedBead {
    pub id: BeadId,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// The values of a JSON object as texts. A value that is not an object gives
/// an empty map. No key is lost: a reader must see that a bead has a value,
/// also when the value has the wrong type.
fn value_texts<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(serde_json::Value::Object(map)) = value else {
        return Ok(BTreeMap::new());
    };
    Ok(map
        .into_iter()
        .map(|(key, value)| match value {
            serde_json::Value::String(text) => (key, text),
            value => (key, value.to_string()),
        })
        .collect())
}

fn lenient_time<'de, D>(deserializer: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc)))
}

fn string_or_number<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(
        match Option::<serde_json::Value>::deserialize(deserializer)? {
            Some(serde_json::Value::String(s)) => s,
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => String::new(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_metadata_keeps_each_value_as_a_text() {
        let read = |metadata: serde_json::Value| value_texts(metadata).unwrap();
        let map = read(serde_json::json!({
            "text": "main", "number": 7, "bool": true, "null": null, "object": {"a": 1},
        }));
        let texts: Vec<(&str, &str)> = map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            texts,
            [
                ("bool", "true"),
                ("null", "null"),
                ("number", "7"),
                ("object", "{\"a\":1}"),
                ("text", "main"),
            ]
        );
        assert!(read(serde_json::json!(null)).is_empty());
        assert!(read(serde_json::json!("text")).is_empty());
    }

    fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"))
    }

    fn id(s: &str) -> BeadId {
        BeadId::from(s)
    }

    #[test]
    fn parses_real_list_output() {
        let beads: Vec<Bead> = serde_json::from_str(&fixture("list.json")).unwrap();
        assert_eq!(beads.len(), 15);

        let epic = beads.iter().find(|b| b.id == id("ws1-ofc")).unwrap();
        assert_eq!(epic.issue_type, "epic");
        assert_eq!(epic.priority, 1);
        assert_eq!(epic.status, BeadStatus::Open);
        assert!(epic.dependencies.is_none());
        assert!(epic.deps().is_empty());
        assert_eq!(epic.parent_id(), None);

        let child_b = beads.iter().find(|b| b.id == id("ws1-ofc.2")).unwrap();
        assert_eq!(child_b.parent, Some(id("ws1-ofc")));
        let kinds: Vec<_> = child_b.deps().iter().map(|d| d.kind).collect();
        assert!(kinds.contains(&DepKind::Blocks));
        assert!(kinds.contains(&DepKind::ParentChild));
        assert!(child_b.deps().iter().all(|d| d.created_at.is_some()));

        let child_a = beads.iter().find(|b| b.id == id("ws1-ofc.1")).unwrap();
        assert_eq!(child_a.status, BeadStatus::InProgress);
        assert_eq!(child_a.assignee.as_deref(), Some("Test User"));

        let bug = beads.iter().find(|b| b.id == id("ws1-nz6")).unwrap();
        assert_eq!(bug.labels, vec!["urgent".to_owned()]);
        assert_eq!(bug.comment_count, 2);
        assert!(bug.deps().iter().any(|d| d.depends_on_id.is_external()));
        assert_eq!(
            bug.description.as_deref(),
            Some("Some *markdown* description")
        );

        let closed = beads.iter().find(|b| b.id == id("ws1-eml")).unwrap();
        assert_eq!(closed.status, BeadStatus::Closed);
        assert!(closed.closed_at.is_some());
        assert_eq!(closed.close_reason.as_deref(), Some("Finished it"));

        let deferred = beads.iter().find(|b| b.id == id("ws1-7on")).unwrap();
        assert_eq!(deferred.status, BeadStatus::Deferred);
        let blocked = beads.iter().find(|b| b.id == id("ws1-ofc.3")).unwrap();
        assert_eq!(blocked.status, BeadStatus::Blocked);
    }

    #[test]
    fn parses_real_show_output() {
        let details: Vec<BeadDetail> = serde_json::from_str(&fixture("show_blocked.json")).unwrap();
        assert_eq!(details.len(), 1);
        let d = &details[0];
        assert_eq!(d.id, id("ws1-ofc.2"));
        assert_eq!(d.parent, Some(id("ws1-ofc")));
        assert_eq!(d.dependencies.len(), 2);
        let blocker = d
            .dependencies
            .iter()
            .find(|l| l.kind == DepKind::Blocks)
            .unwrap();
        assert_eq!(blocker.id, id("ws1-ofc.1"));
        assert_eq!(blocker.status, BeadStatus::InProgress);
        assert!(d.dependents.is_empty());

        let labeled: Vec<BeadDetail> =
            serde_json::from_str(&fixture("show_with_labels.json")).unwrap();
        assert_eq!(labeled[0].labels, vec!["urgent".to_owned()]);
        assert_eq!(labeled[0].dependencies[0].kind, DepKind::Related);

        let closed: Vec<BeadDetail> = serde_json::from_str(&fixture("show_closed.json")).unwrap();
        assert_eq!(closed[0].status, BeadStatus::Closed);
        assert_eq!(closed[0].close_reason.as_deref(), Some("Finished it"));
        assert!(closed[0].dependencies.is_empty());
    }

    #[test]
    fn parses_real_ready_output() {
        let beads: Vec<Bead> = serde_json::from_str(&fixture("ready.json")).unwrap();
        let ids: Vec<&str> = beads.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["t-6s1", "t-bfg", "t-xvx", "t-bfg.1"]);
        assert!(beads.iter().all(|b| b.status == BeadStatus::Open));
        assert_eq!(beads[1].issue_type, "epic");
        assert_eq!(beads[2].assignee.as_deref(), Some("Test User"));
        let child = &beads[3];
        assert_eq!(child.parent, Some(id("t-bfg")));
        assert_eq!(child.labels, vec!["urgent".to_owned()]);
        assert_eq!(child.deps()[0].kind, DepKind::ParentChild);
        assert!(beads[0].deps().is_empty());
    }

    #[test]
    fn parses_real_comments_where_and_version() {
        let comments: Vec<Comment> = serde_json::from_str(&fixture("comments.json")).unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].issue_id, id("ws1-nz6"));
        assert_eq!(comments[0].author, "Test User");
        assert_eq!(comments[0].text, "First comment with **bold**");
        assert!(!comments[0].id.is_empty());
        let empty: Vec<Comment> = serde_json::from_str(&fixture("comments_empty.json")).unwrap();
        assert!(empty.is_empty());

        let info: WhereInfo = serde_json::from_str(&fixture("where.json")).unwrap();
        assert_eq!(info.path, PathBuf::from("/home/test/project/.beads"));
        assert_eq!(info.prefix.as_deref(), Some("ws1"));

        let version: VersionInfo = serde_json::from_str(&fixture("version.json")).unwrap();
        assert_eq!(version.version, "1.0.5");
        assert_eq!(version.semver(), Some((1, 0, 5)));
    }

    #[test]
    fn parses_real_bd_1_3_output() {
        // bd 1.3.4 adds the claim lease (`lease_expires_at`, `heartbeat_at`),
        // and `revision` and `comments_omitted` in `bd show`.
        let beads: Vec<Bead> = serde_json::from_str(&fixture("list_v1_3.json")).unwrap();
        assert_eq!(beads.len(), 4);
        let claimed = beads.iter().find(|b| b.id == id("v13-dao.1")).unwrap();
        assert_eq!(claimed.status, BeadStatus::InProgress);
        assert_eq!(claimed.assignee.as_deref(), Some("Test User"));
        assert_eq!(claimed.parent_id(), Some(&id("v13-dao")));
        let child = beads.iter().find(|b| b.id == id("v13-dao.2")).unwrap();
        assert!(child.deps().iter().any(|d| d.depends_on_id.is_external()));
        assert!(
            child
                .deps()
                .iter()
                .any(|d| d.kind == DepKind::Blocks && d.depends_on_id == id("v13-dao.1"))
        );
        let closed = beads.iter().find(|b| b.id == id("v13-w58")).unwrap();
        assert_eq!(closed.close_reason.as_deref(), Some("Finished it"));

        let details: Vec<BeadDetail> = serde_json::from_str(&fixture("show_v1_3.json")).unwrap();
        let d = &details[0];
        assert_eq!(d.parent, Some(id("v13-dao")));
        assert_eq!(d.labels, vec!["urgent".to_owned()]);
        let kinds: Vec<_> = d.dependencies.iter().map(|l| l.kind).collect();
        assert_eq!(kinds, [DepKind::Blocks, DepKind::ParentChild]);

        let version: VersionInfo = serde_json::from_str(&fixture("version_v1_3.json")).unwrap();
        assert_eq!(version.semver(), Some((1, 3, 4)));
    }

    #[test]
    fn tolerates_unknown_values_nulls_and_missing_fields() {
        let json = r#"[{
            "id": "x-1", "title": "T", "status": "pinned", "priority": 2,
            "issue_type": "molecule", "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00.123456Z", "brand_new_field": {"a": 1},
            "labels": null, "dependencies": null, "comment_count": null,
            "closed_at": "not a time"
        }, {
            "id": "x-2", "title": "U", "status": "open", "priority": 0,
            "issue_type": "task", "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "dependencies": [{"issue_id": "x-2", "depends_on_id": "x-1",
                              "type": "waits-for", "metadata": {"k": "v"}}]
        }]"#;
        let beads: Vec<Bead> = serde_json::from_str(json).unwrap();
        assert_eq!(beads[0].status, BeadStatus::Other);
        assert!(beads[0].labels.is_empty());
        assert!(beads[0].dependencies.is_none());
        assert_eq!(beads[0].closed_at, None);
        assert_eq!(beads[1].deps()[0].kind, DepKind::Other);
        assert_eq!(beads[1].deps()[0].created_at, None);

        let comment: Comment = serde_json::from_str(
            r#"{"id": 42, "issue_id": "x-1", "text": "hi", "created_at": "2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(comment.id, "42");
        assert_eq!(comment.author, "");
    }

    #[test]
    fn parent_falls_back_to_parent_child_edge() {
        let json = r#"{"id": "x-1.1", "title": "T", "status": "open", "priority": 2,
            "issue_type": "task", "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "dependencies": [{"issue_id": "x-1.1", "depends_on_id": "x-1", "type": "parent-child"}]}"#;
        let bead: Bead = serde_json::from_str(json).unwrap();
        assert_eq!(bead.parent, None);
        assert_eq!(bead.parent_id(), Some(&id("x-1")));
    }

    #[test]
    fn natural_order() {
        let mut ids: Vec<BeadId> = ["x.10", "x.2", "x.1", "x", "x.1.1", "w-9", "x.02"]
            .into_iter()
            .map(BeadId::from)
            .collect();
        ids.sort();
        let sorted: Vec<&str> = ids.iter().map(BeadId::as_str).collect();
        assert_eq!(sorted, ["w-9", "x", "x.1", "x.1.1", "x.02", "x.2", "x.10"]);
        assert_eq!(natural_cmp("a10b", "a9c"), Ordering::Greater);
        assert_eq!(natural_cmp("abc", "abc"), Ordering::Equal);
        assert_ne!(natural_cmp("x.02", "x.2"), Ordering::Equal);
    }

    #[test]
    fn semver_parsing() {
        let v = |s: &str| VersionInfo {
            version: s.to_owned(),
            branch: None,
            build: None,
            schema_version: None,
        };
        assert_eq!(v("v1.2.3-rc1").semver(), Some((1, 2, 3)));
        assert_eq!(v("2.0").semver(), Some((2, 0, 0)));
        assert_eq!(v("dev").semver(), None);
    }

    #[test]
    fn an_edit_with_text_fields_and_labels_is_in_the_bead() {
        let detail: BeadDetail = serde_json::from_value(serde_json::json!({
            "id": "t-1", "title": "T", "status": "open", "priority": 2,
            "issue_type": "task", "design": "Plan", "assignee": "alice",
            "labels": ["ui", "core"], "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        let is_in = |edit: BeadEdit| edit.checked().unwrap().is_in(&detail);
        let labels = |l: &[&str]| Some(l.iter().map(|s| (*s).to_owned()).collect());
        assert!(is_in(BeadEdit {
            design: Some(" Plan ".to_owned()),
            assignee: Some("alice".to_owned()),
            notes: Some(String::new()),
            labels: labels(&["ui", " core", "ui", " "]),
            ..BeadEdit::default()
        }));
        for edit in [
            BeadEdit {
                labels: labels(&["ui"]),
                ..BeadEdit::default()
            },
            BeadEdit {
                assignee: Some(" ".to_owned()),
                ..BeadEdit::default()
            },
            BeadEdit {
                acceptance_criteria: Some("Check".to_owned()),
                ..BeadEdit::default()
            },
        ] {
            assert!(!is_in(edit.clone()), "{edit:?}");
        }
    }
}
