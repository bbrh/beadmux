//! An in-memory [`BeadsClient`] for tests. Enable the cargo feature `fake`.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::client::BeadsClient;
use crate::error::BeadsError;
use crate::model::{
    Bead, BeadDetail, BeadId, BeadStatus, Comment, DepKind, Dependency, LinkedBead, VersionInfo,
    WhereInfo,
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
    /// [`BeadsClient::show`].
    Show,
    /// [`BeadsClient::comments`].
    Comments,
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
}

/// An in-memory [`BeadsClient`].
///
/// `show` returns the detail from [`FakeBeadsClient::set_detail`], or else a
/// detail made from the bead in the list. `comments` returns the comments from
/// [`FakeBeadsClient::set_comments`], or else no comments.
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

    async fn show(&self, id: &BeadId) -> Result<BeadDetail, BeadsError> {
        let state = self.begin(FakeOp::Show)?;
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
}
