//! An in-memory [`BeadsClient`] for tests. Enable the cargo feature `fake`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::mpsc;

use crate::client::{BeadsClient, checked_assignee, has_assignee, is_claimed_by, is_free};
use crate::error::BeadsError;
use crate::journal::{Journal, JournalEvent, JournalRecord};
use crate::model::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, Comment, DepKind, Dependency, LinkedBead,
    NewBead, VersionInfo, WhereInfo,
};

/// One operation of [`BeadsClient`], to inject errors and count calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FakeOp {
    /// [`BeadsClient::where_info`].
    Where,
    /// [`BeadsClient::version`].
    Version,
    /// [`BeadsClient::list_all`].
    ListAll,
    /// [`BeadsClient::list_some`].
    ListSome,
    /// [`BeadsClient::show`].
    Show,
    /// [`BeadsClient::comments`].
    Comments,
    /// [`BeadsClient::ready`].
    Ready,
    /// [`BeadsClient::claim`] and [`BeadsClient::claim_all`].
    Claim,
    /// [`BeadsClient::set_status`] and [`BeadsClient::set_status_all`].
    SetStatus,
    /// [`BeadsClient::close`] and [`BeadsClient::close_all`].
    Close,
    /// [`BeadsClient::reopen`] and [`BeadsClient::reopen_all`].
    Reopen,
    /// [`BeadsClient::create`].
    Create,
    /// [`BeadsClient::edit`].
    Edit,
    /// [`BeadsClient::claim_unassigned`].
    ClaimUnassigned,
    /// [`BeadsClient::release_claim`].
    ReleaseClaim,
    /// [`BeadsClient::set_in_progress`].
    SetInProgress,
    /// [`BeadsClient::add_dependency`].
    AddDependency,
}

#[derive(Debug)]
struct State {
    where_info: WhereInfo,
    version: VersionInfo,
    beads: Vec<Bead>,
    details: HashMap<BeadId, BeadDetail>,
    comments: HashMap<BeadId, Vec<Comment>>,
    failures: HashMap<FakeOp, VecDeque<BeadsError>>,
    calls: HashMap<FakeOp, usize>,
    /// The ids of each `list_some` call.
    some_calls: Vec<Vec<BeadId>>,
    journal: Option<mpsc::UnboundedReceiver<JournalEvent>>,
    /// The `after` of each `follow_journal` call.
    follow_calls: Vec<Option<JournalRecord>>,
}

/// An in-memory [`BeadsClient`].
///
/// `show` returns the detail from [`FakeBeadsClient::set_detail`], or else a
/// detail made from the bead in the list. `comments` returns the comments from
/// [`FakeBeadsClient::set_comments`], or else no comments.
///
/// The writes change the bead in the list and the stored detail, like `bd`
/// 1.0.5 does: `claim` sets the assignee [`FAKE_USER`], `close` with a blank
/// reason sets the reason `Closed`, and `reopen` of an open bead changes
/// nothing. A write of an id that is not in the list and has no stored detail
/// gives [`BeadsError::NotFound`]. Like `bd`, `claim` fails on a bead with
/// an assignee other than [`FAKE_USER`] and on a closed bead, with the
/// [`BeadsError::Failed`] that `BdCli` gives. A second claim by [`FAKE_USER`]
/// succeeds. Unlike `bd` 1.3.4, the fake does not refuse a close of a bead
/// with open children or with a blocker that is not closed, and a close of a
/// closed bead sets a new reason.
///
/// A write of more than one bead is one call of its [`FakeOp`]. It changes
/// each bead that the write for one bead changes. When some beads fail, the
/// error is [`BeadsError::SomeFailed`] with each failed bead, as
/// `HttpClient` gives it. Unlike `bd close` 1.3.4, an unknown id does not
/// stop the close of the other beads.
/// `ready` returns the open beads that have no `blocks` dependency on a bead
/// that is not closed, sorted by priority and id.
///
/// `create` adds an open bead to the list. The id of a root bead is
/// `<prefix>-<n>`, with the prefix of `where_info`. The id of a child is
/// `<parent>.<n>`. `n` is the lowest number from 1 that no bead has. The
/// parent must be in the list.
///
/// `edit` changes the fields of the bead in the list and of the stored
/// detail, and sets the `parent-child` dependency of the list bead. A new
/// parent must be in the list. Unlike `bd`, the fake does not refuse a
/// parent that makes a cycle.
///
/// `claim_unassigned` claims only a free bead: the status is `open`, and
/// the bead has no assignee. The status becomes `in_progress`, the assignee
/// becomes the given assignee, and the result is `true`. For a bead that is
/// not free, the result is `false`, and nothing changes.
///
/// `release_claim` makes a bead free only when it has the status
/// `in_progress` and the given assignee. Else the result is `false`, and
/// nothing changes.
///
/// `set_in_progress` gives a bead with the given status and the given assignee
/// the status `in_progress`. Else the result is `false`, and nothing changes.
///
/// `add_dependency` adds one `blocks` dependency to the list bead, and to
/// the stored details of the two beads. A second call with the same beads
/// adds nothing. A bead that is not in the list and has no stored detail
/// gives [`BeadsError::NotFound`]. The fake checks the blocker first, as
/// `BdCli` does. Like `bd`, the fake refuses a bead that depends on itself,
/// with the [`BeadsError::Failed`] that `BdCli` gives. Unlike `bd`, the fake
/// does not refuse a dependency that makes a cycle.
#[derive(Debug)]
pub struct FakeBeadsClient {
    state: Mutex<State>,
}

impl Default for FakeBeadsClient {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeBeadsClient {
    /// Makes a client with no beads, the workspace `/fake/.beads` and the
    /// version `1.0.5`.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                where_info: WhereInfo {
                    path: PathBuf::from("/fake/.beads"),
                    database_path: None,
                    prefix: Some("fake".to_owned()),
                    schema_version: Some(1),
                },
                version: VersionInfo {
                    version: "1.0.5".to_owned(),
                    branch: None,
                    build: Some("fake".to_owned()),
                    schema_version: Some(1),
                },
                beads: Vec::new(),
                details: HashMap::new(),
                comments: HashMap::new(),
                failures: HashMap::new(),
                calls: HashMap::new(),
                some_calls: Vec::new(),
                journal: None,
                follow_calls: Vec::new(),
            }),
        }
    }

    /// Makes a client with these beads.
    pub fn with_beads(beads: Vec<Bead>) -> Self {
        let client = Self::new();
        client.set_beads(beads);
        client
    }

    /// Replaces all beads.
    pub fn set_beads(&self, beads: Vec<Bead>) {
        self.lock().beads = beads;
    }

    /// Sets the result of `show` for the id of the detail.
    pub fn set_detail(&self, detail: BeadDetail) {
        self.lock().details.insert(detail.id.clone(), detail);
    }

    /// Sets the result of `comments` for one bead.
    pub fn set_comments(&self, id: BeadId, comments: Vec<Comment>) {
        self.lock().comments.insert(id, comments);
    }

    /// Sets the result of `where_info`.
    pub fn set_where(&self, info: WhereInfo) {
        self.lock().where_info = info;
    }

    /// Sets the result of `version`.
    pub fn set_version(&self, version: VersionInfo) {
        self.lock().version = version;
    }

    /// Makes the next call of `op` fail with `error`. Errors queue up in order.
    pub fn fail_next(&self, op: FakeOp, error: BeadsError) {
        self.lock().failures.entry(op).or_default().push_back(error);
    }

    /// Returns the number of calls of `op`.
    pub fn calls(&self, op: FakeOp) -> usize {
        self.lock().calls.get(&op).copied().unwrap_or(0)
    }

    /// Returns the ids of each `list_some` call, the oldest call first.
    pub fn list_some_calls(&self) -> Vec<Vec<BeadId>> {
        self.lock().some_calls.clone()
    }

    /// Gives the journal to the next `follow_journal` call, and returns the
    /// sender of its messages. Without this call, `follow_journal` reports
    /// [`crate::JournalStop::Unsupported`].
    pub fn journal(&self) -> mpsc::UnboundedSender<JournalEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.lock().journal = Some(rx);
        tx
    }

    /// Returns the `after` of each `follow_journal` call, the oldest call
    /// first.
    pub fn follow_calls(&self) -> Vec<Option<JournalRecord>> {
        self.lock().follow_calls.clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn begin(&self, op: FakeOp) -> Result<MutexGuard<'_, State>, BeadsError> {
        let mut state = self.lock();
        *state.calls.entry(op).or_default() += 1;
        match state.failures.get_mut(&op).and_then(VecDeque::pop_front) {
            Some(error) => Err(error),
            None => Ok(state),
        }
    }

    /// Applies `change` to each bead of `ids`: to the bead in the list and
    /// to the detail from [`FakeBeadsClient::set_detail`], so `list_all` and
    /// `show` agree. One call of `op` counts for all beads.
    fn write(
        &self,
        op: FakeOp,
        ids: &[BeadId],
        change: impl Fn(Fields<'_>),
    ) -> Result<(), BeadsError> {
        self.write_checked(op, ids, |_, _| Ok(()), change)
    }

    /// Like [`FakeBeadsClient::write`], but `check` can refuse the write of
    /// a bead first. `check` gets the list bead, else the stored detail. A
    /// bead that fails does not stop the write of the other beads.
    fn write_checked(
        &self,
        op: FakeOp,
        ids: &[BeadId],
        check: impl Fn(&BeadId, &Fields<'_>) -> Result<(), BeadsError>,
        change: impl Fn(Fields<'_>),
    ) -> Result<(), BeadsError> {
        let mut guard = self.begin(op)?;
        let state = &mut *guard;
        let mut errors = Vec::new();
        for id in ids {
            let bead = state
                .beads
                .iter_mut()
                .find(|b| &b.id == id)
                .map(Fields::of_bead);
            let detail = state.details.get_mut(id).map(Fields::of_detail);
            let checked = match bead.as_ref().or(detail.as_ref()) {
                Some(fields) => check(id, fields),
                None => Err(BeadsError::NotFound(id.clone())),
            };
            match checked {
                Ok(()) => bead.into_iter().chain(detail).for_each(&change),
                Err(error) => errors.push((id.clone(), error)),
            }
        }
        if ids.len() == 1
            && let Some((_, error)) = errors.pop()
        {
            // One bead gives its own error, as the write for one bead does.
            return Err(error);
        }
        if errors.is_empty() {
            return Ok(());
        }
        Err(BeadsError::SomeFailed {
            total: ids.len(),
            failed: errors
                .into_iter()
                .map(|(id, error)| (id, error.to_string()))
                .collect(),
        })
    }
}

#[async_trait]
impl BeadsClient for FakeBeadsClient {
    async fn where_info(&self) -> Result<WhereInfo, BeadsError> {
        Ok(self.begin(FakeOp::Where)?.where_info.clone())
    }

    async fn version(&self) -> Result<VersionInfo, BeadsError> {
        Ok(self.begin(FakeOp::Version)?.version.clone())
    }

    async fn list_all(&self) -> Result<Vec<Bead>, BeadsError> {
        Ok(self.begin(FakeOp::ListAll)?.beads.clone())
    }

    async fn list_some(&self, ids: &[BeadId]) -> Result<Vec<Bead>, BeadsError> {
        let mut state = self.begin(FakeOp::ListSome)?;
        state.some_calls.push(ids.to_vec());
        Ok(state
            .beads
            .iter()
            .filter(|b| ids.contains(&b.id))
            .cloned()
            .collect())
    }

    fn follow_journal(&self, after: Option<JournalRecord>) -> Journal {
        let mut state = self.lock();
        state.follow_calls.push(after);
        match state.journal.take() {
            Some(rx) => Journal::from_channel(rx),
            None => Journal::stopped(crate::journal::JournalStop::Unsupported),
        }
    }

    async fn show(&self, id: &BeadId) -> Result<BeadDetail, BeadsError> {
        let state = self.begin(FakeOp::Show)?;
        shown(&state, id)
    }

    async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        let state = self.begin(FakeOp::Comments)?;
        if let Some(comments) = state.comments.get(id) {
            return Ok(comments.clone());
        }
        if state.beads.iter().any(|b| &b.id == id) {
            Ok(Vec::new())
        } else {
            Err(BeadsError::NotFound(id.clone()))
        }
    }

    async fn ready(&self) -> Result<Vec<Bead>, BeadsError> {
        let state = self.begin(FakeOp::Ready)?;
        let closed = |id: &BeadId| {
            state
                .beads
                .iter()
                .any(|b| &b.id == id && b.status == BeadStatus::Closed)
        };
        let mut ready: Vec<Bead> = state
            .beads
            .iter()
            .filter(|b| b.status == BeadStatus::Open)
            .filter(|b| {
                b.deps()
                    .iter()
                    .filter(|d| d.kind == DepKind::Blocks)
                    .all(|d| closed(&d.depends_on_id))
            })
            .cloned()
            .collect();
        ready.sort_by(|a, b| (a.priority, &a.id).cmp(&(b.priority, &b.id)));
        Ok(ready)
    }

    async fn claim_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
        self.write_checked(FakeOp::Claim, ids, refuse_claim, |f| {
            *f.status = BeadStatus::InProgress;
            *f.assignee = Some(FAKE_USER.to_owned());
        })
    }

    async fn set_status_all(&self, ids: &[BeadId], status: BeadStatus) -> Result<(), BeadsError> {
        if !status.is_settable() {
            drop(self.begin(FakeOp::SetStatus)?);
            return Err(BeadsError::StatusNotAllowed(status));
        }
        self.write(FakeOp::SetStatus, ids, |f| {
            if *f.status == BeadStatus::Closed {
                *f.closed_at = None;
                *f.close_reason = None;
            }
            *f.status = status;
        })
    }

    async fn close_all(&self, ids: &[BeadId], reason: &str) -> Result<(), BeadsError> {
        let reason = match reason.trim() {
            "" => DEFAULT_CLOSE_REASON,
            reason => reason,
        };
        let now = Utc::now();
        self.write(FakeOp::Close, ids, |f| {
            *f.status = BeadStatus::Closed;
            *f.closed_at = Some(now);
            *f.close_reason = Some(reason.to_owned());
        })
    }

    async fn reopen_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
        self.write(FakeOp::Reopen, ids, |f| {
            if *f.status != BeadStatus::Open {
                *f.status = BeadStatus::Open;
                *f.closed_at = None;
                *f.close_reason = None;
            }
        })
    }

    async fn create(&self, new: &NewBead) -> Result<BeadId, BeadsError> {
        let mut state = self.begin(FakeOp::Create)?;
        let new = new.checked()?;
        let base = match &new.parent {
            Some(parent) if state.beads.iter().any(|b| &b.id == parent) => format!("{parent}."),
            Some(parent) => return Err(BeadsError::NotFound(parent.clone())),
            None => {
                let prefix = state.where_info.prefix.as_deref().unwrap_or("fake");
                format!("{prefix}-")
            }
        };
        let id = free_id(&state, &base);
        let now = Utc::now();
        let mut created = bead(id.as_str(), &new.title);
        created.issue_type = new.issue_type;
        created.priority = new.priority;
        let text = |t: String| (!t.is_empty()).then_some(t);
        created.description = text(new.description);
        created.design = text(new.design);
        created.acceptance_criteria = text(new.acceptance_criteria);
        created.notes = text(new.notes);
        created.assignee = text(new.assignee);
        created.labels = new.labels;
        created.metadata = new.metadata;
        created.created_at = now;
        created.updated_at = now;
        if let Some(parent) = new.parent {
            created.dependencies = Some(vec![dependency(
                id.as_str(),
                parent.as_str(),
                DepKind::ParentChild,
            )]);
            created.parent = Some(parent);
        }
        state.beads.push(created);
        Ok(id)
    }

    async fn edit(&self, id: &BeadId, edit: &BeadEdit) -> Result<(), BeadsError> {
        let mut guard = self.begin(FakeOp::Edit)?;
        let state = &mut *guard;
        let edit = edit.checked()?;
        if let Some(Some(parent)) = &edit.parent
            && !state.beads.iter().any(|b| &b.id == parent)
        {
            return Err(BeadsError::NotFound(parent.clone()));
        }
        let bead = state.beads.iter_mut().find(|b| &b.id == id);
        if bead.is_none() && !state.details.contains_key(id) {
            return Err(BeadsError::NotFound(id.clone()));
        }
        if let Some(bead) = bead {
            edit_fields(&edit, Fields::of_bead(bead));
            if let Some(parent) = &edit.parent {
                let mut deps: Vec<Dependency> = bead
                    .deps()
                    .iter()
                    .filter(|d| d.kind != DepKind::ParentChild)
                    .cloned()
                    .collect();
                if let Some(parent) = parent {
                    deps.push(dependency(
                        id.as_str(),
                        parent.as_str(),
                        DepKind::ParentChild,
                    ));
                }
                bead.dependencies = (!deps.is_empty()).then_some(deps);
            }
        }
        if let Some(detail) = state.details.get_mut(id) {
            edit_fields(&edit, Fields::of_detail(detail));
        }
        Ok(())
    }

    async fn claim_unassigned(&self, id: &BeadId, assignee: &str) -> Result<bool, BeadsError> {
        let mut guard = self.begin(FakeOp::ClaimUnassigned)?;
        let state = &mut *guard;
        let assignee = checked_assignee(assignee)?;
        let bead = state
            .beads
            .iter_mut()
            .find(|b| &b.id == id)
            .map(Fields::of_bead);
        let detail = state.details.get_mut(id).map(Fields::of_detail);
        let Some(fields) = bead.as_ref().or(detail.as_ref()) else {
            return Err(BeadsError::NotFound(id.clone()));
        };
        if !is_free(*fields.status, fields.assignee.as_deref()) {
            return Ok(false);
        }
        for fields in bead.into_iter().chain(detail) {
            *fields.status = BeadStatus::InProgress;
            *fields.assignee = Some(assignee.to_owned());
        }
        Ok(true)
    }

    async fn release_claim(&self, id: &BeadId, assignee: &str) -> Result<bool, BeadsError> {
        let mut guard = self.begin(FakeOp::ReleaseClaim)?;
        let state = &mut *guard;
        let assignee = checked_assignee(assignee)?;
        let bead = state
            .beads
            .iter_mut()
            .find(|b| &b.id == id)
            .map(Fields::of_bead);
        let detail = state.details.get_mut(id).map(Fields::of_detail);
        let Some(fields) = bead.as_ref().or(detail.as_ref()) else {
            return Err(BeadsError::NotFound(id.clone()));
        };
        if !is_claimed_by(*fields.status, fields.assignee.as_deref(), assignee) {
            return Ok(false);
        }
        for fields in bead.into_iter().chain(detail) {
            *fields.status = BeadStatus::Open;
            *fields.assignee = None;
        }
        Ok(true)
    }

    async fn set_in_progress(
        &self,
        id: &BeadId,
        from: BeadStatus,
        assignee: Option<&str>,
    ) -> Result<bool, BeadsError> {
        let mut guard = self.begin(FakeOp::SetInProgress)?;
        let state = &mut *guard;
        let bead = state
            .beads
            .iter_mut()
            .find(|b| &b.id == id)
            .map(Fields::of_bead);
        let detail = state.details.get_mut(id).map(Fields::of_detail);
        let Some(fields) = bead.as_ref().or(detail.as_ref()) else {
            return Err(BeadsError::NotFound(id.clone()));
        };
        if *fields.status != from || !has_assignee(fields.assignee.as_deref(), assignee) {
            return Ok(false);
        }
        for fields in bead.into_iter().chain(detail) {
            *fields.status = BeadStatus::InProgress;
            *fields.closed_at = None;
            *fields.close_reason = None;
        }
        Ok(true)
    }

    async fn add_dependency(&self, bead: &BeadId, blocker: &BeadId) -> Result<(), BeadsError> {
        let mut guard = self.begin(FakeOp::AddDependency)?;
        let state = &mut *guard;
        // `BdCli` reads the blocker first.
        let blocker_link = link(&shown(state, blocker)?);
        let bead_link = link(&shown(state, bead)?);
        if bead == blocker {
            let message =
                format!("Error: cannot add self-dependency: {bead} cannot depend on itself");
            return Err(BeadsError::Failed {
                command: format!("dep add -- {bead} {blocker}"),
                code: Some(1),
                stderr: format!("{message}\n"),
                message,
            });
        }
        if let Some(listed) = state.beads.iter_mut().find(|b| &b.id == bead) {
            let deps = listed.dependencies.get_or_insert_default();
            if !deps
                .iter()
                .any(|d| d.kind == DepKind::Blocks && &d.depends_on_id == blocker)
            {
                deps.push(dependency(bead.as_str(), blocker.as_str(), DepKind::Blocks));
            }
        }
        if let Some(stored) = state.details.get_mut(bead) {
            add_link(&mut stored.dependencies, blocker_link);
        }
        if let Some(stored) = state.details.get_mut(blocker) {
            add_link(&mut stored.dependents, bead_link);
        }
        Ok(())
    }
}

/// The detail that `show` gives: the stored detail, or else a detail made
/// from the bead in the list.
fn shown(state: &State, id: &BeadId) -> Result<BeadDetail, BeadsError> {
    if let Some(detail) = state.details.get(id) {
        return Ok(detail.clone());
    }
    let bead = state
        .beads
        .iter()
        .find(|b| &b.id == id)
        .ok_or_else(|| BeadsError::NotFound(id.clone()))?;
    Ok(detail_from_bead(bead, &state.beads))
}

/// The entry of a bead in the `blocks` dependencies of a stored detail.
fn link(detail: &BeadDetail) -> LinkedBead {
    LinkedBead {
        id: detail.id.clone(),
        title: detail.title.clone(),
        status: detail.status,
        priority: detail.priority,
        issue_type: detail.issue_type.clone(),
        assignee: detail.assignee.clone(),
        kind: DepKind::Blocks,
    }
}

/// Adds `link` to `links`, if `links` does not have it.
fn add_link(links: &mut Vec<LinkedBead>, link: LinkedBead) {
    if !links.iter().any(|l| l.id == link.id && l.kind == link.kind) {
        links.push(link);
    }
}

/// Applies a checked edit to the fields of a bead.
fn edit_fields(edit: &BeadEdit, f: Fields<'_>) {
    if let Some(title) = &edit.title {
        f.title.clone_from(title);
    }
    if let Some(issue_type) = &edit.issue_type {
        f.issue_type.clone_from(issue_type);
    }
    if let Some(status) = edit.status {
        if *f.status == BeadStatus::Closed {
            *f.closed_at = None;
            *f.close_reason = None;
        }
        *f.status = status;
    }
    if let Some(priority) = edit.priority {
        *f.priority = priority;
    }
    if let Some(parent) = &edit.parent {
        f.parent.clone_from(parent);
    }
    let texts = [
        (&edit.description, f.description),
        (&edit.design, f.design),
        (&edit.acceptance_criteria, f.acceptance_criteria),
        (&edit.notes, f.notes),
        (&edit.assignee, f.assignee),
    ];
    for (text, field) in texts {
        if let Some(text) = text {
            *field = (!text.is_empty()).then(|| text.clone());
        }
    }
    if let Some(labels) = &edit.labels {
        f.labels.clone_from(labels);
    }
    for (key, value) in &edit.metadata {
        match value {
            Some(value) => f.metadata.insert(key.clone(), value.clone()),
            None => f.metadata.remove(key),
        };
    }
    *f.updated_at = Utc::now();
}

/// The first id `<base><n>`, with `n` from 1, that no bead has.
fn free_id(state: &State, base: &str) -> BeadId {
    let mut n = 1_usize;
    loop {
        let id = BeadId::new(format!("{base}{n}"));
        if !state.beads.iter().any(|b| b.id == id) && !state.details.contains_key(&id) {
            return id;
        }
        n += 1;
    }
}

/// The assignee that [`FakeBeadsClient`] sets on a claim.
pub const FAKE_USER: &str = "fake-user";

/// The reason that `bd` sets when a close has no reason.
const DEFAULT_CLOSE_REASON: &str = "Closed";

/// Refuses a claim like `bd` does: first a bead with an assignee other than
/// [`FAKE_USER`], then a closed bead. The error is the error of `BdCli` for
/// the stderr of `bd` 1.0.5.
fn refuse_claim(id: &BeadId, fields: &Fields<'_>) -> Result<(), BeadsError> {
    let reason = match fields.assignee.as_deref() {
        Some(other) if !other.is_empty() && other != FAKE_USER => {
            format!("issue already claimed by {other}")
        }
        _ if *fields.status == BeadStatus::Closed => {
            "issue not claimable: status closed".to_owned()
        }
        _ => return Ok(()),
    };
    let message = format!("Error claiming {id}: {reason}");
    Err(BeadsError::Failed {
        command: format!("update --claim -- {id}"),
        code: Some(1),
        stderr: format!("{message}\n"),
        message,
    })
}

/// The fields that a write changes, in a [`Bead`] or in a [`BeadDetail`].
struct Fields<'a> {
    title: &'a mut String,
    issue_type: &'a mut String,
    priority: &'a mut u8,
    parent: &'a mut Option<BeadId>,
    description: &'a mut Option<String>,
    design: &'a mut Option<String>,
    acceptance_criteria: &'a mut Option<String>,
    notes: &'a mut Option<String>,
    labels: &'a mut Vec<String>,
    metadata: &'a mut BTreeMap<String, String>,
    status: &'a mut BeadStatus,
    assignee: &'a mut Option<String>,
    updated_at: &'a mut DateTime<Utc>,
    closed_at: &'a mut Option<DateTime<Utc>>,
    close_reason: &'a mut Option<String>,
}

impl<'a> Fields<'a> {
    fn of_bead(b: &'a mut Bead) -> Self {
        Self {
            title: &mut b.title,
            issue_type: &mut b.issue_type,
            priority: &mut b.priority,
            parent: &mut b.parent,
            description: &mut b.description,
            design: &mut b.design,
            acceptance_criteria: &mut b.acceptance_criteria,
            notes: &mut b.notes,
            labels: &mut b.labels,
            metadata: &mut b.metadata,
            status: &mut b.status,
            assignee: &mut b.assignee,
            updated_at: &mut b.updated_at,
            closed_at: &mut b.closed_at,
            close_reason: &mut b.close_reason,
        }
    }

    fn of_detail(d: &'a mut BeadDetail) -> Self {
        Self {
            title: &mut d.title,
            issue_type: &mut d.issue_type,
            priority: &mut d.priority,
            parent: &mut d.parent,
            description: &mut d.description,
            design: &mut d.design,
            acceptance_criteria: &mut d.acceptance_criteria,
            notes: &mut d.notes,
            labels: &mut d.labels,
            metadata: &mut d.metadata,
            status: &mut d.status,
            assignee: &mut d.assignee,
            updated_at: &mut d.updated_at,
            closed_at: &mut d.closed_at,
            close_reason: &mut d.close_reason,
        }
    }
}

/// Makes a [`BeadDetail`] from a bead of a list, like `bd show` does.
pub fn detail_from_bead(bead: &Bead, all: &[Bead]) -> BeadDetail {
    let link = |id: &BeadId, kind: DepKind| {
        all.iter().find(|b| &b.id == id).map(|b| LinkedBead {
            id: b.id.clone(),
            title: b.title.clone(),
            status: b.status,
            priority: b.priority,
            issue_type: b.issue_type.clone(),
            assignee: b.assignee.clone(),
            kind,
        })
    };
    let dependencies = bead
        .deps()
        .iter()
        .filter_map(|d| link(&d.depends_on_id, d.kind))
        .collect();
    let dependents = all
        .iter()
        .flat_map(|b| b.deps().iter())
        .filter(|d| d.depends_on_id == bead.id)
        .filter_map(|d| link(&d.issue_id, d.kind))
        .collect();
    BeadDetail {
        id: bead.id.clone(),
        title: bead.title.clone(),
        description: bead.description.clone(),
        design: bead.design.clone(),
        acceptance_criteria: bead.acceptance_criteria.clone(),
        notes: bead.notes.clone(),
        status: bead.status,
        priority: bead.priority,
        issue_type: bead.issue_type.clone(),
        assignee: bead.assignee.clone(),
        owner: bead.owner.clone(),
        parent: bead.parent.clone(),
        labels: bead.labels.clone(),
        dependencies,
        dependents,
        comment_count: bead.comment_count,
        created_at: bead.created_at,
        updated_at: bead.updated_at,
        closed_at: bead.closed_at,
        close_reason: bead.close_reason.clone(),
        metadata: bead.metadata.clone(),
    }
}

/// Makes an open task bead with priority 2 and a fixed time, for tests.
pub fn bead(id: &str, title: &str) -> Bead {
    let time = DateTime::<Utc>::UNIX_EPOCH;
    Bead {
        id: BeadId::from(id),
        title: title.to_owned(),
        description: None,
        design: None,
        acceptance_criteria: None,
        notes: None,
        status: BeadStatus::Open,
        priority: 2,
        issue_type: "task".to_owned(),
        assignee: None,
        owner: None,
        parent: None,
        labels: Vec::new(),
        dependencies: None,
        comment_count: 0,
        created_at: time,
        updated_at: time,
        closed_at: None,
        close_reason: None,
        metadata: BTreeMap::new(),
    }
}

/// Makes a dependency edge from `from` to `to`, for tests.
pub fn dependency(from: &str, to: &str, kind: DepKind) -> Dependency {
    Dependency {
        issue_id: BeadId::from(from),
        depends_on_id: BeadId::from(to),
        kind,
        created_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_returns_data_and_injected_errors() {
        let mut child = bead("x-1.1", "Child");
        child.parent = Some(BeadId::from("x-1"));
        child.dependencies = Some(vec![dependency("x-1.1", "x-2", DepKind::Blocks)]);
        let client =
            FakeBeadsClient::with_beads(vec![bead("x-1", "Epic"), child, bead("x-2", "B")]);

        assert_eq!(client.list_all().await.unwrap().len(), 3);
        client.fail_next(FakeOp::ListAll, BeadsError::Closed);
        assert_eq!(client.list_all().await, Err(BeadsError::Closed));
        assert_eq!(client.list_all().await.unwrap().len(), 3);
        assert_eq!(client.calls(FakeOp::ListAll), 3);

        let detail = client.show(&BeadId::from("x-1.1")).await.unwrap();
        assert_eq!(detail.dependencies.len(), 1);
        assert_eq!(detail.dependencies[0].id, BeadId::from("x-2"));
        let blocker = client.show(&BeadId::from("x-2")).await.unwrap();
        assert_eq!(blocker.dependents[0].id, BeadId::from("x-1.1"));

        assert!(matches!(
            client.show(&BeadId::from("nope")).await,
            Err(BeadsError::NotFound(_))
        ));
        assert!(
            client
                .comments(&BeadId::from("x-1"))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            client.where_info().await.unwrap().prefix.as_deref(),
            Some("fake")
        );
        assert_eq!(client.version().await.unwrap().version, "1.0.5");
    }

    #[tokio::test]
    async fn writes_change_the_list_and_the_stored_detail() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "A"), bead("x-2", "B")]);
        let id = BeadId::from("x-1");
        let mut stored = detail_from_bead(&bead("x-1", "A"), &[]);
        stored.description = Some("Stored".to_owned());
        client.set_detail(stored);

        client.claim(&id).await.unwrap();
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.status, BeadStatus::InProgress);
        assert_eq!(shown.assignee.as_deref(), Some(FAKE_USER));
        assert_eq!(shown.description.as_deref(), Some("Stored"));
        let listed = client.list_all().await.unwrap();
        assert_eq!(listed[0].status, BeadStatus::InProgress);
        assert_eq!(listed[0].assignee.as_deref(), Some(FAKE_USER));

        client.set_status(&id, BeadStatus::Blocked).await.unwrap();
        assert_eq!(client.show(&id).await.unwrap().status, BeadStatus::Blocked);
        assert_eq!(
            client.list_all().await.unwrap()[0].status,
            BeadStatus::Blocked
        );

        client.close(&id, "  Done ").await.unwrap();
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.status, BeadStatus::Closed);
        assert_eq!(shown.close_reason.as_deref(), Some("Done"));
        assert!(shown.closed_at.is_some());
        let listed = client.list_all().await.unwrap();
        assert_eq!(listed[0].close_reason.as_deref(), Some("Done"));
        assert_eq!(listed[0].closed_at, shown.closed_at);

        client.reopen(&id).await.unwrap();
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.status, BeadStatus::Open);
        assert_eq!((shown.closed_at, shown.close_reason), (None, None));
        assert_eq!(shown.assignee.as_deref(), Some(FAKE_USER));

        let other = BeadId::from("x-2");
        client.close(&other, " ").await.unwrap();
        let shown = client.show(&other).await.unwrap();
        assert_eq!(shown.close_reason.as_deref(), Some("Closed"));
        client.set_status(&other, BeadStatus::Open).await.unwrap();
        let shown = client.show(&other).await.unwrap();
        assert_eq!(shown.status, BeadStatus::Open);
        assert_eq!((shown.closed_at, shown.close_reason), (None, None));

        assert_eq!(client.calls(FakeOp::Claim), 1);
        assert_eq!(client.calls(FakeOp::SetStatus), 2);
        assert_eq!(client.calls(FakeOp::Close), 2);
        assert_eq!(client.calls(FakeOp::Reopen), 1);
    }

    #[tokio::test]
    async fn a_write_of_more_than_one_bead_is_one_call_and_names_the_failed_beads() {
        let mut taken = bead("x-3", "C");
        taken.assignee = Some("bob".to_owned());
        let client =
            FakeBeadsClient::with_beads(vec![bead("x-1", "A"), bead("x-2", "B"), taken.clone()]);
        let ids = ["x-1", "nope", "x-3", "x-2"].map(BeadId::from);
        let status = |beads: &[Bead], id: &str| {
            let bead = beads.iter().find(|b| b.id.as_str() == id).unwrap();
            bead.status
        };

        let err = client.claim_all(&ids).await.unwrap_err();
        let BeadsError::SomeFailed { total, failed } = &err else {
            panic!("unexpected {err:?}");
        };
        assert_eq!(*total, 4);
        let failed_ids: Vec<&str> = failed.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(failed_ids, ["nope", "x-3"]);
        assert!(failed[1].1.contains("already claimed by bob"), "{err}");
        assert!(
            err.to_string()
                .starts_with("2 of 4 beads did not change: nope: "),
            "{err}"
        );
        let beads = client.list_all().await.unwrap();
        assert_eq!(status(&beads, "x-1"), BeadStatus::InProgress);
        assert_eq!(status(&beads, "x-2"), BeadStatus::InProgress);
        assert_eq!(beads[2], taken);

        let all = ["x-1", "x-2", "x-3"].map(BeadId::from);
        client
            .set_status_all(&all, BeadStatus::Blocked)
            .await
            .unwrap();
        client.close_all(&all[..2], "Done").await.unwrap();
        let beads = client.list_all().await.unwrap();
        assert_eq!(beads[0].close_reason.as_deref(), Some("Done"));
        assert_eq!(beads[1].close_reason.as_deref(), Some("Done"));
        assert_eq!(status(&beads, "x-3"), BeadStatus::Blocked);
        client.reopen_all(&all).await.unwrap();
        let beads = client.list_all().await.unwrap();
        assert_eq!(status(&beads, "x-1"), BeadStatus::Open);
        assert_eq!(status(&beads, "x-2"), BeadStatus::Open);

        // No beads: the call counts, and nothing changes.
        client.reopen_all(&[]).await.unwrap();
        // One bead gives the error of the write for one bead.
        let missing = [BeadId::from("nope")];
        assert_eq!(
            client.close_all(&missing, "x").await,
            Err(BeadsError::NotFound(BeadId::from("nope")))
        );

        assert_eq!(client.calls(FakeOp::Claim), 1);
        assert_eq!(client.calls(FakeOp::SetStatus), 1);
        assert_eq!(client.calls(FakeOp::Close), 2);
        assert_eq!(client.calls(FakeOp::Reopen), 2);
    }

    #[tokio::test]
    async fn writes_report_errors_and_then_change_nothing() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "A")]);
        let id = BeadId::from("x-1");
        let missing = BeadId::from("nope");
        let not_found = Err(BeadsError::NotFound(missing.clone()));
        assert_eq!(client.claim(&missing).await, not_found);
        assert_eq!(
            client.set_status(&missing, BeadStatus::Blocked).await,
            not_found
        );
        assert_eq!(client.close(&missing, "x").await, not_found);
        assert_eq!(client.reopen(&missing).await, not_found);

        for status in [BeadStatus::Closed, BeadStatus::Other] {
            assert_eq!(
                client.set_status(&id, status).await,
                Err(BeadsError::StatusNotAllowed(status))
            );
        }

        for op in [
            FakeOp::Ready,
            FakeOp::Claim,
            FakeOp::SetStatus,
            FakeOp::Close,
            FakeOp::Reopen,
        ] {
            client.fail_next(op, BeadsError::Closed);
        }
        assert_eq!(client.ready().await, Err(BeadsError::Closed));
        assert_eq!(client.claim(&id).await, Err(BeadsError::Closed));
        assert_eq!(
            client.set_status(&id, BeadStatus::Deferred).await,
            Err(BeadsError::Closed)
        );
        assert_eq!(client.close(&id, "x").await, Err(BeadsError::Closed));
        assert_eq!(client.reopen(&id).await, Err(BeadsError::Closed));
        assert_eq!(client.list_all().await.unwrap(), vec![bead("x-1", "A")]);

        assert_eq!(client.calls(FakeOp::Ready), 1);
        assert_eq!(client.calls(FakeOp::Claim), 2);
        assert_eq!(client.calls(FakeOp::SetStatus), 4);
        assert_eq!(client.calls(FakeOp::Close), 2);
        assert_eq!(client.calls(FakeOp::Reopen), 2);
    }

    #[tokio::test]
    async fn claims_fail_like_bd_on_a_closed_bead_and_on_a_bead_of_another_user() {
        let mut taken = bead("x-2", "B");
        taken.assignee = Some("bob".to_owned());
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "A"), taken.clone()]);
        let id = BeadId::from("x-1");
        let refused = |id: &str, reason: &str| {
            let message = format!("Error claiming {id}: {reason}");
            Err(BeadsError::Failed {
                command: format!("update --claim -- {id}"),
                code: Some(1),
                stderr: format!("{message}\n"),
                message,
            })
        };

        // A second claim by the same user succeeds.
        client.claim(&id).await.unwrap();
        client.claim(&id).await.unwrap();
        assert_eq!(
            client.show(&id).await.unwrap().assignee.as_deref(),
            Some(FAKE_USER)
        );

        let other = BeadId::from("x-2");
        assert_eq!(
            client.claim(&other).await,
            refused("x-2", "issue already claimed by bob")
        );
        assert_eq!(client.list_all().await.unwrap()[1], taken);

        client.close(&id, "").await.unwrap();
        assert_eq!(
            client.claim(&id).await,
            refused("x-1", "issue not claimable: status closed")
        );
        assert_eq!(client.show(&id).await.unwrap().status, BeadStatus::Closed);

        // A stored detail without a list bead is checked too.
        let mut closed = detail_from_bead(&bead("d-1", "D"), &[]);
        closed.status = BeadStatus::Closed;
        client.set_detail(closed);
        assert_eq!(
            client.claim(&BeadId::from("d-1")).await,
            refused("d-1", "issue not claimable: status closed")
        );
        assert_eq!(client.calls(FakeOp::Claim), 5);
    }

    #[tokio::test]
    async fn writes_change_a_stored_detail_without_a_list_bead() {
        let client = FakeBeadsClient::new();
        client.set_detail(detail_from_bead(&bead("d-1", "D"), &[]));
        let id = BeadId::from("d-1");
        client.claim(&id).await.unwrap();
        assert_eq!(
            client.show(&id).await.unwrap().status,
            BeadStatus::InProgress
        );
        assert!(client.list_all().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_adds_root_beads_and_children() {
        let client = FakeBeadsClient::with_beads(vec![bead("fake-1", "A")]);
        let root = client.create(&NewBead::task("  Root  ")).await.unwrap();
        assert_eq!(root, BeadId::from("fake-2"));
        let child = NewBead {
            title: "Child".to_owned(),
            issue_type: "bug".to_owned(),
            priority: 0,
            parent: Some(root.clone()),
            description: " Text ".to_owned(),
            design: " Plan ".to_owned(),
            acceptance_criteria: "Check".to_owned(),
            notes: String::new(),
            assignee: " alice ".to_owned(),
            labels: vec!["ui".to_owned(), " core".to_owned()],
            metadata: [("key".to_owned(), "value".to_owned())].into(),
        };
        let first = client.create(&child).await.unwrap();
        let second = client.create(&child).await.unwrap();
        assert_eq!(first, BeadId::from("fake-2.1"));
        assert_eq!(second, BeadId::from("fake-2.2"));

        let beads = client.list_all().await.unwrap();
        assert_eq!(beads.len(), 4);
        let made = &beads[1];
        assert_eq!(
            (made.title.as_str(), made.issue_type.as_str(), made.priority),
            ("Root", "task", 2)
        );
        assert_eq!(
            (made.parent.as_ref(), made.description.as_deref()),
            (None, None)
        );
        let made = &beads[2];
        assert_eq!(made.parent.as_ref(), Some(&root));
        assert_eq!(made.description.as_deref(), Some("Text"));
        assert_eq!(
            (
                made.design.as_deref(),
                made.acceptance_criteria.as_deref(),
                made.notes.as_deref(),
                made.assignee.as_deref(),
            ),
            (Some("Plan"), Some("Check"), None, Some("alice"))
        );
        assert_eq!(made.labels, ["core", "ui"]);
        assert_eq!(made.metadata["key"], "value");
        assert_eq!((made.issue_type.as_str(), made.priority), ("bug", 0));
        assert_eq!(made.status, BeadStatus::Open);
        assert_eq!(
            made.deps(),
            [dependency("fake-2.1", "fake-2", DepKind::ParentChild)]
        );
        let detail = client.show(&root).await.unwrap();
        assert_eq!(detail.dependents.len(), 2);
    }

    #[tokio::test]
    async fn create_refuses_bad_fields_and_unknown_parents() {
        let client = FakeBeadsClient::new();
        let blank = NewBead::task(" ");
        assert!(matches!(
            client.create(&blank).await,
            Err(BeadsError::InvalidNewBead(_))
        ));
        let mut low = NewBead::task("T");
        low.priority = 5;
        assert!(matches!(
            client.create(&low).await,
            Err(BeadsError::InvalidNewBead(_))
        ));
        let mut orphan = NewBead::task("T");
        orphan.parent = Some(BeadId::from("nope"));
        assert_eq!(
            client.create(&orphan).await,
            Err(BeadsError::NotFound(BeadId::from("nope")))
        );
        client.fail_next(FakeOp::Create, BeadsError::Closed);
        assert_eq!(
            client.create(&NewBead::task("T")).await,
            Err(BeadsError::Closed)
        );
        assert!(client.list_all().await.unwrap().is_empty());
        assert_eq!(client.calls(FakeOp::Create), 4);
    }

    #[tokio::test]
    async fn edit_changes_the_fields_and_the_parent() {
        let mut child = bead("x-2", "Child");
        child.parent = Some(BeadId::from("x-1"));
        child.description = Some("Old".to_owned());
        child.dependencies = Some(vec![
            dependency("x-2", "x-1", DepKind::ParentChild),
            dependency("x-2", "x-3", DepKind::Blocks),
        ]);
        let client =
            FakeBeadsClient::with_beads(vec![bead("x-1", "Epic"), child, bead("x-3", "Other")]);
        let id = BeadId::from("x-2");
        client.set_detail(detail_from_bead(&bead("x-2", "Child"), &[]));

        let edit = BeadEdit {
            title: Some("  New title ".to_owned()),
            issue_type: Some("bug".to_owned()),
            status: Some(BeadStatus::Deferred),
            priority: Some(0),
            parent: Some(Some(BeadId::from("x-3"))),
            description: Some(" New text ".to_owned()),
            design: Some("Plan".to_owned()),
            acceptance_criteria: Some("Check".to_owned()),
            notes: Some("Note".to_owned()),
            assignee: Some("bob".to_owned()),
            labels: Some(vec!["b".to_owned(), "a".to_owned()]),
            metadata: [("key".to_owned(), Some("value".to_owned()))].into(),
        };
        client.edit(&id, &edit).await.unwrap();
        let listed = client.list_all().await.unwrap();
        let made = &listed[1];
        assert_eq!(
            (made.title.as_str(), made.issue_type.as_str(), made.priority),
            ("New title", "bug", 0)
        );
        assert_eq!(made.status, BeadStatus::Deferred);
        assert_eq!(made.parent, Some(BeadId::from("x-3")));
        assert_eq!(made.description.as_deref(), Some("New text"));
        assert_eq!(
            made.deps(),
            [
                dependency("x-2", "x-3", DepKind::Blocks),
                dependency("x-2", "x-3", DepKind::ParentChild),
            ]
        );
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.title, "New title");
        assert_eq!(shown.status, BeadStatus::Deferred);
        assert_eq!(shown.parent, Some(BeadId::from("x-3")));
        assert_eq!(
            (
                shown.design.as_deref(),
                shown.acceptance_criteria.as_deref(),
                shown.notes.as_deref(),
                shown.assignee.as_deref(),
            ),
            (Some("Plan"), Some("Check"), Some("Note"), Some("bob"))
        );
        assert_eq!(shown.labels, ["a", "b"]);
        assert_eq!(shown.metadata["key"], "value");

        let remove = BeadEdit {
            parent: Some(None),
            description: Some(" ".to_owned()),
            design: Some(String::new()),
            assignee: Some(String::new()),
            labels: Some(Vec::new()),
            metadata: [("key".to_owned(), None)].into(),
            ..BeadEdit::default()
        };
        client.edit(&id, &remove).await.unwrap();
        let listed = client.list_all().await.unwrap();
        let made = &listed[1];
        assert_eq!(
            (made.parent.as_ref(), made.description.as_deref()),
            (None, None)
        );
        assert_eq!(made.deps(), [dependency("x-2", "x-3", DepKind::Blocks)]);
        assert_eq!(
            (made.design.as_deref(), made.assignee.as_deref()),
            (None, None)
        );
        assert!(made.labels.is_empty() && made.metadata.is_empty());
        assert_eq!(
            made.notes.as_deref(),
            Some("Note"),
            "a field without a change stays"
        );
        assert_eq!(made.title, "New title", "a field without a change stays");
        assert_eq!(
            made.status,
            BeadStatus::Deferred,
            "a field without a change stays"
        );

        // The status `open` reopens a closed bead.
        client.close(&id, "Done").await.unwrap();
        let reopen = BeadEdit {
            status: Some(BeadStatus::Open),
            ..BeadEdit::default()
        };
        client.edit(&id, &reopen).await.unwrap();
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.status, BeadStatus::Open);
        assert_eq!((shown.closed_at, shown.close_reason), (None, None));
        assert_eq!(client.calls(FakeOp::Edit), 3);
    }

    #[tokio::test]
    async fn edit_refuses_bad_changes_and_unknown_beads() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "A")]);
        let id = BeadId::from("x-1");
        let title = |t: &str| BeadEdit {
            title: Some(t.to_owned()),
            ..BeadEdit::default()
        };
        let bad = [
            BeadEdit::default(),
            title(" "),
            BeadEdit {
                issue_type: Some(String::new()),
                ..BeadEdit::default()
            },
            BeadEdit {
                priority: Some(5),
                ..BeadEdit::default()
            },
        ];
        for edit in bad {
            let result = client.edit(&id, &edit).await;
            assert!(
                matches!(result, Err(BeadsError::InvalidEdit(_))),
                "{edit:?}: {result:?}"
            );
        }
        let closed = BeadEdit {
            status: Some(BeadStatus::Closed),
            ..BeadEdit::default()
        };
        assert_eq!(
            client.edit(&id, &closed).await,
            Err(BeadsError::StatusNotAllowed(BeadStatus::Closed))
        );
        let missing = BeadId::from("nope");
        let orphan = BeadEdit {
            parent: Some(Some(missing.clone())),
            ..BeadEdit::default()
        };
        let not_found = Err(BeadsError::NotFound(missing.clone()));
        assert_eq!(client.edit(&id, &orphan).await, not_found);
        assert_eq!(client.edit(&missing, &title("T")).await, not_found);
        client.fail_next(FakeOp::Edit, BeadsError::Closed);
        assert_eq!(client.edit(&id, &title("T")).await, Err(BeadsError::Closed));
        assert_eq!(client.list_all().await.unwrap(), vec![bead("x-1", "A")]);
    }

    #[tokio::test]
    async fn claim_unassigned_takes_only_a_free_bead() {
        let mut taken = bead("x-2", "Taken");
        taken.assignee = Some("bob".to_owned());
        let mut busy = bead("x-3", "Busy");
        busy.status = BeadStatus::InProgress;
        let mut done = bead("x-4", "Done");
        done.status = BeadStatus::Closed;
        let client = FakeBeadsClient::with_beads(vec![
            bead("x-1", "Free"),
            taken.clone(),
            busy.clone(),
            done.clone(),
        ]);
        let id = BeadId::from("x-1");
        let mut stored = detail_from_bead(&bead("x-1", "Free"), &[]);
        stored.description = Some("Stored".to_owned());
        client.set_detail(stored);

        assert_eq!(client.claim_unassigned(&id, " alice ").await, Ok(true));
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.status, BeadStatus::InProgress);
        assert_eq!(shown.assignee.as_deref(), Some("alice"));
        assert_eq!(shown.description.as_deref(), Some("Stored"));
        let claimed = client.list_all().await.unwrap()[0].clone();
        assert_eq!(claimed.status, BeadStatus::InProgress);
        assert_eq!(claimed.assignee.as_deref(), Some("alice"));

        // A second call changes nothing, also for the same assignee.
        assert_eq!(client.claim_unassigned(&id, "alice").await, Ok(false));
        assert_eq!(client.claim_unassigned(&id, "carol").await, Ok(false));
        assert_eq!(client.show(&id).await.unwrap(), shown);

        // A bead with an assignee, and a bead that is not open.
        for other in ["x-2", "x-3", "x-4"] {
            let result = client.claim_unassigned(&BeadId::from(other), "alice").await;
            assert_eq!(result, Ok(false), "{other}");
        }
        assert_eq!(
            client.list_all().await.unwrap(),
            [claimed, taken, busy, done]
        );
        assert_eq!(client.calls(FakeOp::ClaimUnassigned), 6);
        assert_eq!(client.calls(FakeOp::Claim), 0);
    }

    #[tokio::test]
    async fn claim_unassigned_checks_a_stored_detail_without_a_list_bead() {
        let client = FakeBeadsClient::new();
        client.set_detail(detail_from_bead(&bead("d-1", "D"), &[]));
        let mut taken = detail_from_bead(&bead("d-2", "E"), &[]);
        taken.assignee = Some("bob".to_owned());
        client.set_detail(taken.clone());

        let id = BeadId::from("d-1");
        assert_eq!(client.claim_unassigned(&id, "alice").await, Ok(true));
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.status, BeadStatus::InProgress);
        assert_eq!(shown.assignee.as_deref(), Some("alice"));

        let other = BeadId::from("d-2");
        assert_eq!(client.claim_unassigned(&other, "alice").await, Ok(false));
        assert_eq!(client.show(&other).await.unwrap(), taken);
    }

    #[tokio::test]
    async fn claim_unassigned_reports_errors_and_then_changes_nothing() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "A")]);
        let id = BeadId::from("x-1");
        let missing = BeadId::from("nope");
        assert_eq!(
            client.claim_unassigned(&missing, "alice").await,
            Err(BeadsError::NotFound(missing))
        );
        let blank = client.claim_unassigned(&id, " \t").await;
        assert!(
            matches!(blank, Err(BeadsError::InvalidEdit(_))),
            "{blank:?}"
        );
        client.fail_next(FakeOp::ClaimUnassigned, BeadsError::Closed);
        assert_eq!(
            client.claim_unassigned(&id, "alice").await,
            Err(BeadsError::Closed)
        );
        assert_eq!(client.list_all().await.unwrap(), vec![bead("x-1", "A")]);
        assert_eq!(client.calls(FakeOp::ClaimUnassigned), 3);
    }

    #[tokio::test]
    async fn add_dependency_adds_one_blocks_edge_and_holds_the_bead() {
        let mut child = bead("x-1", "Dependent");
        child.dependencies = Some(vec![dependency("x-1", "x-0", DepKind::ParentChild)]);
        let client = FakeBeadsClient::with_beads(vec![
            bead("x-0", "Epic"),
            child,
            bead("x-2", "Blocker"),
            bead("x-3", "Other"),
        ]);
        let (id, blocker) = (BeadId::from("x-1"), BeadId::from("x-2"));
        let ids = |beads: Vec<Bead>| beads.into_iter().map(|b| b.id).collect::<Vec<_>>();
        let all: Vec<BeadId> = ["x-0", "x-1", "x-2", "x-3"].map(BeadId::from).into();
        assert_eq!(ids(client.ready().await.unwrap()), all);

        client.add_dependency(&id, &blocker).await.unwrap();
        client.add_dependency(&id, &blocker).await.unwrap();
        let listed = client.list_all().await.unwrap();
        assert_eq!(
            listed[1].deps(),
            [
                dependency("x-1", "x-0", DepKind::ParentChild),
                dependency("x-1", "x-2", DepKind::Blocks),
            ],
            "two calls add one edge"
        );
        assert_eq!(listed[2].deps(), [], "the blocker gets no edge");
        let shown = client.show(&id).await.unwrap();
        let blocks: Vec<&LinkedBead> = shown
            .dependencies
            .iter()
            .filter(|d| d.kind == DepKind::Blocks)
            .collect();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id, blocker);
        let dependents = client.show(&blocker).await.unwrap().dependents;
        assert_eq!(dependents.len(), 1);
        assert_eq!(
            (&dependents[0].id, dependents[0].kind),
            (&id, DepKind::Blocks)
        );

        // `ready` holds the bead while the blocker is not closed.
        let held: Vec<BeadId> = ["x-0", "x-2", "x-3"].map(BeadId::from).into();
        assert_eq!(ids(client.ready().await.unwrap()), held);
        client.close(&blocker, "").await.unwrap();
        let free: Vec<BeadId> = ["x-0", "x-1", "x-3"].map(BeadId::from).into();
        assert_eq!(ids(client.ready().await.unwrap()), free);

        // A second blocker is a second edge.
        client
            .add_dependency(&id, &BeadId::from("x-3"))
            .await
            .unwrap();
        assert_eq!(client.list_all().await.unwrap()[1].deps().len(), 3);
        assert_eq!(client.calls(FakeOp::AddDependency), 3);
    }

    #[tokio::test]
    async fn add_dependency_keeps_the_stored_details_consistent() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "A"), bead("x-2", "B")]);
        let (id, blocker) = (BeadId::from("x-1"), BeadId::from("x-2"));
        client.set_detail(detail_from_bead(&bead("x-1", "A"), &[]));
        client.set_detail(detail_from_bead(&bead("x-2", "B"), &[]));
        // A stored detail without a list bead.
        client.set_detail(detail_from_bead(&bead("d-1", "D"), &[]));
        let stored = BeadId::from("d-1");

        for _ in 0..2 {
            client.add_dependency(&id, &blocker).await.unwrap();
            client.add_dependency(&stored, &blocker).await.unwrap();
        }
        let shown = client.show(&id).await.unwrap();
        assert_eq!(shown.dependencies.len(), 1);
        let link = &shown.dependencies[0];
        assert_eq!(
            (link.id.as_str(), link.title.as_str(), link.kind),
            ("x-2", "B", DepKind::Blocks)
        );
        let shown = client.show(&stored).await.unwrap();
        assert_eq!(shown.dependencies.len(), 1);
        assert_eq!(shown.dependencies[0].id, blocker);
        let dependents = client.show(&blocker).await.unwrap().dependents;
        let dependent_ids: Vec<&str> = dependents.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(dependent_ids, ["x-1", "d-1"]);
        assert_eq!(
            client.list_all().await.unwrap()[0].deps(),
            [dependency("x-1", "x-2", DepKind::Blocks)]
        );
    }

    #[tokio::test]
    async fn add_dependency_refuses_unknown_beads_and_a_bead_on_itself() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "A"), bead("x-2", "B")]);
        let (id, blocker) = (BeadId::from("x-1"), BeadId::from("x-2"));
        let missing = BeadId::from("nope");
        let other = BeadId::from("gone");
        assert_eq!(
            client.add_dependency(&missing, &blocker).await,
            Err(BeadsError::NotFound(missing.clone()))
        );
        assert_eq!(
            client.add_dependency(&id, &missing).await,
            Err(BeadsError::NotFound(missing.clone()))
        );
        assert_eq!(
            client.add_dependency(&other, &missing).await,
            Err(BeadsError::NotFound(missing)),
            "the blocker is read first"
        );
        let err = client.add_dependency(&id, &id).await.unwrap_err();
        assert!(
            matches!(&err, BeadsError::Failed { message, .. } if message.contains("self-dependency")),
            "{err:?}"
        );
        client.fail_next(FakeOp::AddDependency, BeadsError::Closed);
        assert_eq!(
            client.add_dependency(&id, &blocker).await,
            Err(BeadsError::Closed)
        );
        assert_eq!(
            client.list_all().await.unwrap(),
            vec![bead("x-1", "A"), bead("x-2", "B")]
        );
        assert_eq!(client.calls(FakeOp::AddDependency), 5);
    }

    #[tokio::test]
    async fn ready_returns_open_beads_without_open_blockers() {
        let mut urgent = bead("x-2", "Urgent");
        urgent.priority = 0;
        let mut blocked = bead("x-3", "Blocked");
        blocked.dependencies = Some(vec![dependency("x-3", "x-4", DepKind::Blocks)]);
        let mut busy = bead("x-5", "Busy");
        busy.status = BeadStatus::InProgress;
        let mut later = bead("x-6", "Later");
        later.status = BeadStatus::Deferred;
        let client = FakeBeadsClient::with_beads(vec![
            bead("x-1", "A"),
            urgent,
            blocked,
            bead("x-4", "Blocker"),
            busy,
            later,
        ]);
        let ids = |beads: Vec<Bead>| beads.into_iter().map(|b| b.id).collect::<Vec<_>>();
        let expected: Vec<BeadId> = ["x-2", "x-1", "x-4"].map(BeadId::from).into();
        assert_eq!(ids(client.ready().await.unwrap()), expected);

        client.close(&BeadId::from("x-4"), "").await.unwrap();
        let expected: Vec<BeadId> = ["x-2", "x-1", "x-3"].map(BeadId::from).into();
        assert_eq!(ids(client.ready().await.unwrap()), expected);
    }
}
