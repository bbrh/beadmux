//! The `bd` commands for a bead that is a record: a bead with labels,
//! blocked beads and custom metadata, and with guarded updates. The decision
//! records of `bdm` use them (ARCHITECTURE 8.21).
//!
//! `bdm` runs these commands with the CLI also when the TUI uses `bd serve`.

use serde_json::Value;

use super::{BdCli, LIST_ARGS, argv, label_flag, not_found, parse};
use crate::error::BeadsError;
use crate::model::{Bead, BeadId, BeadStatus, CreatedBead, NewBead};

/// The exit code of `bd update` when a guard did not hold. `bd` wrote
/// nothing.
const GUARD_LOST_CODE: i32 = 13;

/// One bead from `bd list --json`, with its custom metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct MetaBead {
    /// The bead.
    pub bead: Bead,
    /// The custom metadata: a JSON object, or `None`.
    pub metadata: Option<Value>,
}

/// The input of [`BdCli::create_record`].
#[derive(Debug, Clone, PartialEq)]
pub struct NewRecord {
    /// The title. It must not be blank.
    pub title: String,
    /// The type, for example `decision`.
    pub issue_type: String,
    /// The priority, from 0 to 4.
    pub priority: u8,
    /// The description. Blank: no description.
    pub description: String,
    /// The labels.
    pub labels: Vec<String>,
    /// The beads that the record blocks. Each one gets a `blocks`
    /// dependency on the record, so `bd ready` does not show it.
    pub blocks: Vec<BeadId>,
    /// The metadata key of the record.
    pub metadata_key: String,
    /// The value of the metadata key.
    pub metadata: Value,
}

/// The condition of a guarded update. `bd` checks it and writes in one
/// step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    /// The stored status is this status: `--if-status=<status>`.
    Status(BeadStatus),
    /// The bead has no assignee: `--if-assignee=`.
    Unassigned,
}

/// The input of [`BdCli::update_guarded`]. `None`: no change.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordUpdate {
    /// The condition.
    pub guard: Guard,
    /// The new status. `closed` is permitted here: a record needs no close
    /// reason.
    pub status: Option<BeadStatus>,
    /// The new assignee. Blank: remove the assignee.
    pub assignee: Option<String>,
    /// One metadata key and its new value. `bd` keeps the other keys and
    /// stores the value as a JSON string.
    pub metadata: Option<(String, Value)>,
    /// A text that `bd` adds to the notes.
    pub append_notes: Option<String>,
}

/// The result of a guarded update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guarded {
    /// The guard held, and `bd` made the change.
    Done,
    /// The guard did not hold: a different actor changed the bead first.
    /// `bd` wrote nothing.
    Lost,
}

impl BdCli {
    /// Runs `bd list --all --limit 0 --label=<label> --json`: all beads
    /// with this label, closed beads included, with their metadata.
    pub async fn list_labeled(&self, label: &str) -> Result<Vec<MetaBead>, BeadsError> {
        let mut args = argv(&LIST_ARGS[..4]);
        args.push(label_flag("label", label));
        args.push("--json".to_owned());
        self.meta_beads(args).await
    }

    /// Runs `bd list --all --limit 0 --id=<ids> --json`: the beads with
    /// these ids, with their metadata. An id that `bd` does not know has no
    /// bead in the result. An empty `ids` gives an empty list, and no `bd`
    /// process runs.
    pub async fn list_meta(&self, ids: &[BeadId]) -> Result<Vec<MetaBead>, BeadsError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<&str> = ids.iter().map(BeadId::as_str).collect();
        let mut args = argv(&LIST_ARGS[..4]);
        args.push(format!("--id={}", ids.join(",")));
        args.push("--json".to_owned());
        self.meta_beads(args).await
    }

    async fn meta_beads(&self, args: Vec<String>) -> Result<Vec<MetaBead>, BeadsError> {
        let command = args.join(" ");
        let out = self.run(args).await?;
        let values: Vec<Value> = parse(&command, &out)?;
        values
            .into_iter()
            .map(|value| meta_bead(&command, value))
            .collect()
    }

    /// Runs `bd create --title=<title> --type=<type> --priority=<p>
    /// [--description=<text>] [--labels=<label>]... [--deps=blocks:<id>]...
    /// --metadata=<json> --json` and returns the id of the new bead.
    ///
    /// A blank title, a blank type, a blank metadata key, a priority above
    /// [`NewBead::MAX_PRIORITY`] or an id in `blocks` that is not a plain
    /// bead id gives [`BeadsError::InvalidNewBead`], and no `bd` process
    /// runs. An id in `blocks` that `bd` does not know gives
    /// [`BeadsError::NotFound`], and `bd` makes no bead.
    ///
    /// No write check: after a [`BeadsError::Timeout`], the bead can exist.
    pub async fn create_record(&self, record: &NewRecord) -> Result<BeadId, BeadsError> {
        let args = create_args(record)?;
        let command = args.join(" ");
        let out = self
            .run(args)
            .await
            .map_err(|error| record.blocks.iter().fold(error, not_found))?;
        let created: CreatedBead = parse(&command, &out)?;
        Ok(created.id)
    }

    /// Runs `bd update --if-status=<status>` or `bd update --if-assignee=`
    /// with the changes of `update`, then `-- <id>`. `bd` checks the guard
    /// and writes in one step. When the guard does not hold, `bd` writes
    /// nothing, and the result is [`Guarded::Lost`].
    ///
    /// An update with no change gives [`BeadsError::InvalidEdit`], and no
    /// `bd` process runs.
    ///
    /// No write check: after a [`BeadsError::Timeout`], the change can be
    /// in place. Read the bead again.
    pub async fn update_guarded(
        &self,
        id: &BeadId,
        update: &RecordUpdate,
    ) -> Result<Guarded, BeadsError> {
        let mut args = update_args(update)?;
        args.push("--".to_owned());
        args.push(id.as_str().to_owned());
        match self.run(args).await {
            Ok(_) => Ok(Guarded::Done),
            Err(BeadsError::Failed {
                code: Some(GUARD_LOST_CODE),
                ..
            }) => Ok(Guarded::Lost),
            Err(error) => Err(not_found(error, id)),
        }
    }
}

fn meta_bead(command: &str, mut value: Value) -> Result<MetaBead, BeadsError> {
    let metadata = value
        .get_mut("metadata")
        .map(Value::take)
        .filter(|metadata| !metadata.is_null());
    let bead = serde_json::from_value(value).map_err(|e| BeadsError::Parse {
        command: command.to_owned(),
        error: e.to_string(),
        excerpt: String::new(),
    })?;
    Ok(MetaBead { bead, metadata })
}

/// One element for each flag and its value, so a value that starts with
/// `-` stays a value.
fn create_args(record: &NewRecord) -> Result<Vec<String>, BeadsError> {
    let invalid = |text: &str| Err(BeadsError::InvalidNewBead(text.to_owned()));
    let title = record.title.trim();
    let issue_type = record.issue_type.trim();
    let key = record.metadata_key.trim();
    if title.is_empty() {
        return invalid("the title is empty");
    }
    if issue_type.is_empty() {
        return invalid("the type is empty");
    }
    if key.is_empty() {
        return invalid("the metadata key is empty");
    }
    if record.priority > NewBead::MAX_PRIORITY {
        return invalid("the priority is above 4");
    }
    if let Some(id) = record.blocks.iter().find(|id| !is_plain_id(id.as_str())) {
        return Err(BeadsError::InvalidNewBead(format!(
            "`{id}` is not a bead id"
        )));
    }
    let mut args = vec![
        "create".to_owned(),
        format!("--title={title}"),
        format!("--type={issue_type}"),
        format!("--priority={}", record.priority),
    ];
    let description = record.description.trim();
    if !description.is_empty() {
        args.push(format!("--description={description}"));
    }
    let labels = record.labels.iter().map(|label| label.trim());
    args.extend(
        labels
            .filter(|label| !label.is_empty())
            .map(|label| label_flag("labels", label)),
    );
    // `bd` reads the value of `--deps` as a list with commas. A plain id
    // has no comma.
    args.extend(record.blocks.iter().map(|id| format!("--deps=blocks:{id}")));
    let mut metadata = serde_json::Map::new();
    metadata.insert(key.to_owned(), record.metadata.clone());
    args.push(format!("--metadata={}", Value::Object(metadata)));
    args.push("--json".to_owned());
    Ok(args)
}

fn update_args(update: &RecordUpdate) -> Result<Vec<String>, BeadsError> {
    let mut args = vec!["update".to_owned()];
    args.push(match update.guard {
        Guard::Status(status) => format!("--if-status={}", status.as_str()),
        Guard::Unassigned => "--if-assignee=".to_owned(),
    });
    let guard_only = args.len();
    if let Some(status) = update.status {
        args.push(format!("--status={}", status.as_str()));
    }
    if let Some(assignee) = &update.assignee {
        args.push(format!("--assignee={}", assignee.trim()));
    }
    if let Some((key, value)) = &update.metadata {
        let key = key.trim();
        if key.is_empty() || key.contains('=') {
            return Err(BeadsError::InvalidEdit(
                "the metadata key is empty or contains `=`".to_owned(),
            ));
        }
        // `bd` splits the value at the first `=`.
        args.push(format!("--set-metadata={key}={value}"));
    }
    if let Some(notes) = &update.append_notes {
        let notes = notes.trim();
        if !notes.is_empty() {
            args.push(format!("--append-notes={notes}"));
        }
    }
    if args.len() == guard_only {
        return Err(BeadsError::InvalidEdit("no field changes".to_owned()));
    }
    Ok(args)
}

/// Returns true for a text that can be a bead id in a `--deps` value:
/// ASCII letters, digits, `.`, `_` and `-`, and not a `-` at the start.
fn is_plain_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn record() -> NewRecord {
        NewRecord {
            title: " Use A or B? ".to_owned(),
            issue_type: "decision".to_owned(),
            priority: 2,
            description: "-a text".to_owned(),
            labels: vec!["bdm-decision".to_owned(), "a,b".to_owned(), " ".to_owned()],
            blocks: vec![BeadId::from("x-1"), BeadId::from("x-2.3")],
            metadata_key: "bdm_decision".to_owned(),
            metadata: json!({"v": 1, "text": "a=b, c"}),
        }
    }

    #[test]
    fn create_gives_one_element_for_each_flag_and_value() {
        assert_eq!(
            create_args(&record()).unwrap(),
            [
                "create",
                "--title=Use A or B?",
                "--type=decision",
                "--priority=2",
                "--description=-a text",
                "--labels=\"bdm-decision\"",
                "--labels=\"a,b\"",
                "--deps=blocks:x-1",
                "--deps=blocks:x-2.3",
                "--metadata={\"bdm_decision\":{\"text\":\"a=b, c\",\"v\":1}}",
                "--json",
            ]
        );
    }

    #[test]
    fn create_refuses_bad_input_before_a_bd_process() {
        type Change = fn(&mut NewRecord);
        let cases: [(&str, Change); 6] = [
            ("the title is empty", |r| r.title = "  ".to_owned()),
            ("the type is empty", |r| r.issue_type = String::new()),
            ("the metadata key is empty", |r| {
                r.metadata_key = " ".to_owned();
            }),
            ("the priority is above 4", |r| r.priority = 5),
            ("`x-1,blocks:y` is not a bead id", |r| {
                r.blocks = vec![BeadId::from("x-1,blocks:y")];
            }),
            ("`--force` is not a bead id", |r| {
                r.blocks = vec![BeadId::from("--force")];
            }),
        ];
        for (text, change) in cases {
            let mut record = record();
            change(&mut record);
            assert_eq!(
                create_args(&record),
                Err(BeadsError::InvalidNewBead(text.to_owned()))
            );
        }
    }

    #[test]
    fn update_puts_the_guard_first_and_keeps_each_value_in_one_element() {
        let update = RecordUpdate {
            guard: Guard::Status(BeadStatus::Deferred),
            status: Some(BeadStatus::Closed),
            assignee: Some(String::new()),
            metadata: Some(("bdm_decision".to_owned(), json!({"answer": "a=b"}))),
            append_notes: Some(" -Answer: A ".to_owned()),
        };
        assert_eq!(
            update_args(&update).unwrap(),
            [
                "update",
                "--if-status=deferred",
                "--status=closed",
                "--assignee=",
                "--set-metadata=bdm_decision={\"answer\":\"a=b\"}",
                "--append-notes=-Answer: A",
            ]
        );
        let claim = RecordUpdate {
            guard: Guard::Unassigned,
            status: None,
            assignee: Some("bdm-x".to_owned()),
            metadata: None,
            append_notes: None,
        };
        assert_eq!(
            update_args(&claim).unwrap(),
            ["update", "--if-assignee=", "--assignee=bdm-x"]
        );
    }

    #[test]
    fn update_refuses_no_change_and_a_bad_metadata_key() {
        let mut update = RecordUpdate {
            guard: Guard::Unassigned,
            status: None,
            assignee: None,
            metadata: None,
            append_notes: Some("  ".to_owned()),
        };
        assert_eq!(
            update_args(&update),
            Err(BeadsError::InvalidEdit("no field changes".to_owned()))
        );
        update.metadata = Some(("a=b".to_owned(), json!(1)));
        assert!(matches!(
            update_args(&update),
            Err(BeadsError::InvalidEdit(_))
        ));
    }

    #[test]
    fn a_meta_bead_keeps_the_metadata_and_reads_the_bead() {
        let value = json!({
            "id": "x-1",
            "title": "Q",
            "status": "deferred",
            "priority": 2,
            "issue_type": "decision",
            "labels": ["bdm-decision"],
            "created_at": "2026-12-20T16:52:10Z",
            "updated_at": "2026-12-20T16:52:10Z",
            "metadata": {"bdm_decision": "{\"v\":1}", "other": 1},
        });
        let meta = meta_bead("list", value).unwrap();
        assert_eq!(meta.bead.id, BeadId::from("x-1"));
        assert_eq!(meta.bead.status, BeadStatus::Deferred);
        assert_eq!(
            meta.metadata,
            Some(json!({"bdm_decision": "{\"v\":1}", "other": 1}))
        );

        let plain = json!({
            "id": "x-2",
            "title": "T",
            "status": "open",
            "priority": 2,
            "issue_type": "task",
            "created_at": "2026-12-20T16:52:10Z",
            "updated_at": "2026-12-20T16:52:10Z",
            "metadata": null,
        });
        assert_eq!(meta_bead("list", plain).unwrap().metadata, None);
        assert!(matches!(
            meta_bead("list", json!({"id": "x-3"})),
            Err(BeadsError::Parse { .. })
        ));
    }
}
