//! An in-memory [`Backend`] for tests. It follows the facts about `bd`
//! 1.3.4 that the contract tests of `beadmux-beads` confirm.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use beadmux_beads::{
    Bead, BeadId, BeadStatus, BeadsError, Comment, DepKind, Dependency, Guard, Guarded, MetaBead,
    NewRecord, RecordUpdate,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::backend::Backend;
use super::record::LABEL;

/// One operation of the [`MemoryBackend`], for [`MemoryBackend::fail_next`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// [`Backend::records`].
    Records,
    /// [`Backend::beads`].
    Beads,
    /// [`Backend::create`].
    Create,
    /// [`Backend::update`].
    Update,
    /// [`Backend::comment`].
    Comment,
    /// [`Backend::comments`].
    Comments,
}

type Change = Box<dyn FnOnce(&mut MetaBead) + Send>;

struct Inner {
    beads: Vec<MetaBead>,
    before_update: VecDeque<Change>,
    comments: Vec<Comment>,
    next_id: u32,
    now: DateTime<Utc>,
    failures: VecDeque<(Op, BeadsError)>,
    hidden_lists: usize,
    writes: usize,
}

/// Beads in memory. Clones share the same beads, so a second service on a
/// clone sees the data of the first service, as a second process does.
///
/// Each write moves the clock one second forward.
#[derive(Clone)]
pub struct MemoryBackend {
    inner: Arc<Mutex<Inner>>,
}

impl Default for MemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryBackend {
    /// Makes an empty backend. The clock starts at 2026-12-20 10:00 UTC.
    pub fn new() -> Self {
        let now = DateTime::from_timestamp(1_797_760_800, 0).unwrap_or(DateTime::UNIX_EPOCH);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                beads: Vec::new(),
                before_update: VecDeque::new(),
                comments: Vec::new(),
                next_id: 1,
                now,
                failures: VecDeque::new(),
                hidden_lists: 0,
                writes: 0,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The time of the clock.
    pub fn now(&self) -> DateTime<Utc> {
        self.lock().now
    }

    /// Adds an open task with this id and title, and returns its id.
    pub fn add_task(&self, id: &str, title: &str) -> BeadId {
        let mut inner = self.lock();
        let bead = plain_bead(id, title, "task", inner.now);
        inner.beads.push(MetaBead {
            bead,
            metadata: None,
        });
        BeadId::from(id)
    }

    /// Returns a bead.
    pub fn bead(&self, id: &BeadId) -> Option<MetaBead> {
        self.lock().beads.iter().find(|m| &m.bead.id == id).cloned()
    }

    /// Changes a bead without a guard, as a different `bd` user does.
    pub fn change(&self, id: &BeadId, change: impl FnOnce(&mut MetaBead)) {
        let mut inner = self.lock();
        let now = inner.now;
        if let Some(meta) = inner.beads.iter_mut().find(|m| &m.bead.id == id) {
            change(meta);
            meta.bead.updated_at = now;
        }
    }

    /// Removes a bead, as `bd delete` does.
    pub fn delete(&self, id: &BeadId) {
        self.lock().beads.retain(|m| &m.bead.id != id);
    }

    /// The texts of the comments of a bead, the oldest first.
    pub fn comment_texts(&self, id: &BeadId) -> Vec<String> {
        let inner = self.lock();
        let of_bead = inner.comments.iter().filter(|c| &c.issue_id == id);
        of_bead.map(|c| c.text.clone()).collect()
    }

    /// Returns true when `bd ready` shows the bead: its status is `open`,
    /// and each bead that blocks it is closed.
    pub fn is_ready(&self, id: &BeadId) -> bool {
        let inner = self.lock();
        let Some(meta) = inner.beads.iter().find(|m| &m.bead.id == id) else {
            return false;
        };
        let closed = |id: &BeadId| {
            let bead = inner.beads.iter().find(|m| &m.bead.id == id);
            bead.is_none_or(|m| m.bead.status == BeadStatus::Closed)
        };
        meta.bead.status == BeadStatus::Open
            && meta
                .bead
                .deps()
                .iter()
                .filter(|d| d.kind == DepKind::Blocks && &d.issue_id == id)
                .all(|d| closed(&d.depends_on_id))
    }

    /// The number of creates, updates and comments that changed the data.
    pub fn writes(&self) -> usize {
        self.lock().writes
    }

    /// Makes the next call of `op` fail with `error`.
    pub fn fail_next(&self, op: Op, error: BeadsError) {
        self.lock().failures.push_back((op, error));
    }

    /// Changes the bead of the next [`Backend::update`] before `bd` checks
    /// the guard, as a different process that writes first.
    pub fn before_next_update(&self, change: impl FnOnce(&mut MetaBead) + Send + 'static) {
        self.lock().before_update.push_back(Box::new(change));
    }

    /// Makes the next [`Backend::records`] call return no bead, as a list
    /// that ran before the create of a different process.
    pub fn hide_next_list(&self) {
        self.lock().hidden_lists += 1;
    }
}

impl Inner {
    fn failure(&mut self, op: Op) -> Result<(), BeadsError> {
        match self.failures.iter().position(|(failed, _)| *failed == op) {
            Some(index) => Err(self
                .failures
                .remove(index)
                .map_or(BeadsError::Closed, |f| f.1)),
            None => Ok(()),
        }
    }

    fn tick(&mut self) -> DateTime<Utc> {
        self.now += Duration::seconds(1);
        self.writes += 1;
        self.now
    }

    fn find(&mut self, id: &BeadId) -> Result<&mut MetaBead, BeadsError> {
        self.beads
            .iter_mut()
            .find(|m| &m.bead.id == id)
            .ok_or_else(|| BeadsError::NotFound(id.clone()))
    }
}

fn plain_bead(id: &str, title: &str, issue_type: &str, now: DateTime<Utc>) -> Bead {
    Bead {
        id: BeadId::from(id),
        title: title.to_owned(),
        description: None,
        design: None,
        acceptance_criteria: None,
        notes: None,
        status: BeadStatus::Open,
        priority: 2,
        issue_type: issue_type.to_owned(),
        assignee: None,
        owner: None,
        parent: None,
        labels: Vec::new(),
        dependencies: None,
        comment_count: 0,
        created_at: now,
        updated_at: now,
        closed_at: None,
        close_reason: None,
        metadata: std::collections::BTreeMap::new(),
    }
}

impl Backend for MemoryBackend {
    async fn records(&self) -> Result<Vec<MetaBead>, BeadsError> {
        let mut inner = self.lock();
        inner.failure(Op::Records)?;
        if inner.hidden_lists > 0 {
            inner.hidden_lists -= 1;
            return Ok(Vec::new());
        }
        let labeled = inner.beads.iter().filter(|m| {
            let labels = &m.bead.labels;
            labels.iter().any(|label| label == LABEL)
        });
        Ok(labeled.cloned().collect())
    }

    async fn beads(&self, ids: &[BeadId]) -> Result<Vec<MetaBead>, BeadsError> {
        let mut inner = self.lock();
        inner.failure(Op::Beads)?;
        let found = inner.beads.iter().filter(|m| ids.contains(&m.bead.id));
        Ok(found.cloned().collect())
    }

    async fn create(&self, record: &NewRecord) -> Result<BeadId, BeadsError> {
        let mut inner = self.lock();
        inner.failure(Op::Create)?;
        if let Some(unknown) = record
            .blocks
            .iter()
            .find(|id| !inner.beads.iter().any(|m| &m.bead.id == *id))
        {
            return Err(BeadsError::NotFound(unknown.clone()));
        }
        let id = BeadId::new(format!("d-{}", inner.next_id));
        inner.next_id += 1;
        let now = inner.tick();
        let mut bead = plain_bead(id.as_str(), record.title.trim(), &record.issue_type, now);
        bead.priority = record.priority;
        bead.description = Some(record.description.trim().to_owned()).filter(|d| !d.is_empty());
        bead.labels = record.labels.clone();
        // `bd` sorts the labels.
        bead.labels.sort();
        for blocked in &record.blocks {
            let edge = Dependency {
                issue_id: blocked.clone(),
                depends_on_id: id.clone(),
                kind: DepKind::Blocks,
                created_at: Some(now),
            };
            let meta = inner.find(blocked)?;
            meta.bead.dependencies.get_or_insert_default().push(edge);
        }
        let mut metadata = serde_json::Map::new();
        metadata.insert(record.metadata_key.clone(), record.metadata.clone());
        inner.beads.push(MetaBead {
            bead,
            metadata: Some(Value::Object(metadata)),
        });
        Ok(id)
    }

    async fn update(&self, id: &BeadId, update: &RecordUpdate) -> Result<Guarded, BeadsError> {
        let mut inner = self.lock();
        inner.failure(Op::Update)?;
        let change = inner.before_update.pop_front();
        let meta = inner.find(id)?;
        if let Some(change) = change {
            change(meta);
        }
        let holds = match update.guard {
            Guard::Status(status) => meta.bead.status == status,
            Guard::Unassigned => meta.bead.assignee.as_deref().is_none_or(str::is_empty),
        };
        if !holds {
            return Ok(Guarded::Lost);
        }
        let now = inner.tick();
        let meta = inner.find(id)?;
        if let Some(status) = update.status {
            meta.bead.status = status;
            meta.bead.closed_at = (status == BeadStatus::Closed).then_some(now);
        }
        if let Some(assignee) = &update.assignee {
            meta.bead.assignee = Some(assignee.trim().to_owned()).filter(|a| !a.is_empty());
        }
        if let Some((key, value)) = &update.metadata {
            // `bd update --set-metadata` stores the value as a JSON string
            // and keeps the other keys.
            let metadata = meta.metadata.get_or_insert_with(|| json!({}));
            if let Some(map) = metadata.as_object_mut() {
                map.insert(key.clone(), Value::String(value.to_string()));
            }
        }
        if let Some(notes) = update.append_notes.as_deref().map(str::trim) {
            let old = meta.bead.notes.take().unwrap_or_default();
            let joined = [old.as_str(), notes].join("\n");
            meta.bead.notes = Some(joined.trim().to_owned()).filter(|n| !n.is_empty());
        }
        meta.bead.updated_at = now;
        Ok(Guarded::Done)
    }

    async fn comment(&self, id: &BeadId, text: &str) -> Result<(), BeadsError> {
        let mut inner = self.lock();
        inner.failure(Op::Comment)?;
        inner.find(id)?;
        let now = inner.tick();
        let number = inner.comments.len() + 1;
        inner.comments.push(Comment {
            id: number.to_string(),
            issue_id: id.clone(),
            author: "test".to_owned(),
            text: text.to_owned(),
            created_at: now,
        });
        Ok(())
    }

    async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        let mut inner = self.lock();
        inner.failure(Op::Comments)?;
        inner.find(id)?;
        let of_bead = inner.comments.iter().filter(|c| &c.issue_id == id);
        Ok(of_bead.cloned().collect())
    }
}
