//! The interface to beads data.

use async_trait::async_trait;

use crate::error::BeadsError;
use crate::journal::{Journal, JournalRecord, JournalStop};
use crate::model::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, Comment, DepKind, NewBead, VersionInfo,
    WhereInfo,
};

/// Reads and changes beads data. [`crate::BdCli`] runs the `bd` CLI, and
/// [`crate::HttpClient`] sends requests to `bd serve`. Tests can use the fake
/// client of the `fake` feature.
///
/// An unknown id gives [`BeadsError::NotFound`]. `BdCli` retries reads and
/// writes after a lock error, as [`crate::BdCliConfig::lock_retry_delays`]
/// tells.
///
/// # Writes of more than one bead
///
/// [`BeadsClient::claim_all`], [`BeadsClient::set_status_all`],
/// [`BeadsClient::close_all`] and [`BeadsClient::reopen_all`] apply one
/// change to each bead of `ids`. `BdCli` runs one `bd` process with all ids
/// after `--`, and `HttpClient` sends one request for each bead, in the
/// order of `ids`. An empty `ids` gives `Ok(())`, and no `bd` process runs.
///
/// With one bead, the result is that of the function for one bead. With more
/// than one bead, a bead that `bd` refuses does not stop the change of the
/// other beads, so some beads can have the change after an error. The error
/// names each bead that did not change. `BdCli` gives the
/// [`BeadsError::Failed`] of `bd`, because `bd` writes each failed id to
/// stderr. `HttpClient` gives [`BeadsError::SomeFailed`]. An unknown id is
/// in these errors, not in a [`BeadsError::NotFound`]. One exception:
/// `bd close` 1.3.4 stops before the first change when it does not know one
/// of the ids.
///
/// The write check (see [`BeadsClient::claim`]) reads each bead of `ids`
/// after a timeout. The result is `Ok(())` when all beads have the change.
#[async_trait]
pub trait BeadsClient: Send + Sync {
    /// Runs `bd where --json`: the workspace path and the id prefix.
    async fn where_info(&self) -> Result<WhereInfo, BeadsError>;

    /// Runs `bd version --json`.
    async fn version(&self) -> Result<VersionInfo, BeadsError>;

    /// Runs `bd list --all --limit 0 --json`: all beads, closed beads included.
    async fn list_all(&self) -> Result<Vec<Bead>, BeadsError>;

    /// Runs `bd list --all --limit 0 --id=<ids> --json`: the beads with these
    /// ids, in the shape of [`BeadsClient::list_all`]. An id that `bd` does not
    /// know has no bead in the result, for example the id of a deleted bead.
    /// An empty `ids` gives an empty list, and no `bd` process runs.
    async fn list_some(&self, ids: &[BeadId]) -> Result<Vec<Bead>, BeadsError>;

    /// Follows the events journal of the workspace (ARCHITECTURE 7.3). The
    /// follow runs in a background task until the [`Journal`] is dropped, so
    /// the call must be made inside a tokio runtime.
    ///
    /// `after` is the last record of a previous follow. `BdCli` starts after
    /// it when the journal still has it, else at the first kept record.
    /// `HttpClient` ignores it, because `bd serve` gives the newest record:
    /// that follow starts after the newest record.
    ///
    /// The default implementation has no journal: it reports
    /// [`JournalStop::Unsupported`] at once.
    fn follow_journal(&self, after: Option<JournalRecord>) -> Journal {
        let _ = after;
        Journal::stopped(JournalStop::Unsupported)
    }

    /// Runs `bd show <id> --json`: one bead with its embedded dependencies.
    async fn show(&self, id: &BeadId) -> Result<BeadDetail, BeadsError>;

    /// Runs `bd comments <id> --json`.
    async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError>;

    /// Runs `bd ready --limit 0 --json`: the open beads with no open
    /// blocker, epics included. A bead with an assignee is included when its
    /// status is `open`. `bd` sorts the beads by priority first.
    async fn ready(&self) -> Result<Vec<Bead>, BeadsError>;

    /// Runs `bd update --claim -- <id>`: the status becomes `in_progress`,
    /// and the assignee becomes the `bd` actor (`BEADS_ACTOR`, else the git
    /// `user.name`, else `USER`).
    ///
    /// `bd` refuses a closed bead, and a bead that has a different assignee.
    /// A claim of a bead that the actor already claimed succeeds.
    ///
    /// The write check: after a [`BeadsError::Timeout`], the change can be in
    /// place, because `bd` can write before the process stops. The client
    /// then reads the bead with [`BeadsClient::show`]. When the status is
    /// `in_progress` and the bead has an assignee, the result is `Ok(())`.
    /// Else the result is the timeout error. The check cannot tell this
    /// change from an earlier change with the same result, for example a
    /// claim by a different user.
    async fn claim(&self, id: &BeadId) -> Result<(), BeadsError> {
        self.claim_all(std::slice::from_ref(id)).await
    }

    /// Runs `bd update --claim -- <id>...`: [`BeadsClient::claim`] for each
    /// bead of `ids`. See "Writes of more than one bead" in the trait.
    async fn claim_all(&self, ids: &[BeadId]) -> Result<(), BeadsError>;

    /// Runs `bd update --status <status> -- <id>`. The status must be `open`,
    /// `in_progress`, `blocked` or `deferred`. Else the result is
    /// [`BeadsError::StatusNotAllowed`], and no `bd` process runs. Use
    /// [`BeadsClient::close`] to close a bead. `bd update --status closed`
    /// does not set a close reason.
    ///
    /// `open` on a closed bead also removes the close time and the close
    /// reason. The assignee does not change.
    ///
    /// The write check (see [`BeadsClient::claim`]): the stored status is
    /// `status`.
    async fn set_status(&self, id: &BeadId, status: BeadStatus) -> Result<(), BeadsError> {
        self.set_status_all(std::slice::from_ref(id), status).await
    }

    /// Runs `bd update --status <status> -- <id>...`:
    /// [`BeadsClient::set_status`] for each bead of `ids`. See "Writes of
    /// more than one bead" in the trait.
    async fn set_status_all(&self, ids: &[BeadId], status: BeadStatus) -> Result<(), BeadsError>;

    /// Runs `bd close --reason=<reason> -- <id>`. The client removes the
    /// spaces at the start and at the end of `reason`. When the result is
    /// empty, the client does not give `--reason`, and `bd` sets the reason
    /// `Closed`. A close of a closed bead succeeds, and `bd` sets the new
    /// reason and a new close time.
    ///
    /// The write check (see [`BeadsClient::claim`]): the status is `closed`.
    async fn close(&self, id: &BeadId, reason: &str) -> Result<(), BeadsError> {
        self.close_all(std::slice::from_ref(id), reason).await
    }

    /// Runs `bd close --reason=<reason> -- <id>...`: [`BeadsClient::close`]
    /// for each bead of `ids`, with the same reason. See "Writes of more
    /// than one bead" in the trait.
    async fn close_all(&self, ids: &[BeadId], reason: &str) -> Result<(), BeadsError>;

    /// Runs `bd reopen -- <id>`. The status becomes `open` from all other
    /// statuses, and `bd` removes the close time and the close reason. The
    /// assignee does not change. On an open bead, `bd` changes nothing and
    /// the result is `Ok(())`.
    ///
    /// The write check (see [`BeadsClient::claim`]): the status is not
    /// `closed`.
    async fn reopen(&self, id: &BeadId) -> Result<(), BeadsError> {
        self.reopen_all(std::slice::from_ref(id)).await
    }

    /// Runs `bd reopen -- <id>...`: [`BeadsClient::reopen`] for each bead of
    /// `ids`. See "Writes of more than one bead" in the trait.
    async fn reopen_all(&self, ids: &[BeadId]) -> Result<(), BeadsError>;

    /// Runs `bd create --title=<title> --type=<type> --priority=<p>
    /// [--parent=<id>] [--description=<text>] [--design=<text>]
    /// [--acceptance=<text>] [--notes=<text>] [--assignee=<name>]
    /// [--labels=<label>]... --json` and returns the id of the new bead. The
    /// status of the new bead is `open`.
    ///
    /// The client removes the spaces at the start and at the end of the
    /// title, the type, the text fields and the labels. A blank title, a
    /// blank type or a priority above [`NewBead::MAX_PRIORITY`] gives
    /// [`BeadsError::InvalidNewBead`], and no `bd` process runs. A blank text
    /// field gives no flag. Each label is a quoted CSV field, because `bd`
    /// reads the value of a label flag as CSV. `bd` also gives the new bead
    /// the labels of the parent. A parent that `bd` does not know gives
    /// [`BeadsError::NotFound`] with the parent id.
    ///
    /// No write check: after a [`BeadsError::Timeout`], the bead can exist,
    /// but the client does not know its id. The next reload shows it.
    async fn create(&self, bead: &NewBead) -> Result<BeadId, BeadsError>;

    /// False when [`BeadsClient::create`] and [`BeadsClient::edit`] refuse
    /// metadata with [`BeadsError::Unsupported`]. Then use
    /// [`crate::BdCli`] for such a write.
    fn writes_metadata(&self) -> bool {
        true
    }

    /// Runs `bd update [--title=<title>] [--type=<type>] [--status=<status>]
    /// [--priority=<p>] [--parent=<id>] [--description=<text>]
    /// [--design=<text>] [--acceptance=<text>] [--notes=<text>]
    /// [--assignee=<name>] [--set-labels=<label>]...
    /// [--set-metadata=<key>=<value>]... [--unset-metadata=<key>]... -- <id>`
    /// with a flag for each field of `edit` that is not `None`.
    ///
    /// The client removes the spaces at the start and at the end of the
    /// title, the type, the text fields and the labels. An edit with no
    /// field, a blank title, a blank type or a priority above
    /// [`NewBead::MAX_PRIORITY`] gives [`BeadsError::InvalidEdit`], and no
    /// `bd` process runs. A status that [`BeadsClient::set_status`] refuses
    /// gives [`BeadsError::StatusNotAllowed`], and no `bd` process runs. The
    /// status `open` on a closed bead also removes the close time and the
    /// close reason. `Some(None)` as the parent gives `--parent=`, and
    /// `bd` removes the parent. A blank text field gives an empty flag, for
    /// example `--description=`, and `bd` removes the value. The labels
    /// replace all labels: an empty list gives `--set-labels=`, and `bd`
    /// removes all labels. The id of the bead does not change. A parent that
    /// `bd` does not know gives [`BeadsError::NotFound`] with the parent id.
    /// `bd` refuses a parent that makes a cycle.
    ///
    /// The write check (see [`BeadsClient::claim`]): the bead has all the
    /// values of the edit.
    async fn edit(&self, id: &BeadId, edit: &BeadEdit) -> Result<(), BeadsError>;

    /// Claims the bead for `assignee` only when the bead is free. A free
    /// bead has the status `open` and no assignee. `Ok(true)`: the status is
    /// now `in_progress`, and the assignee is `assignee`. `Ok(false)`: the
    /// bead was not free, and nothing changed.
    ///
    /// Use this function when a claim must not take a bead that has an
    /// owner. [`BeadsClient::claim`] succeeds again for the same actor, so
    /// it cannot tell a free bead from a bead that the actor already has.
    ///
    /// The client removes the spaces at the start and at the end of
    /// `assignee`. A blank `assignee` gives [`BeadsError::InvalidEdit`], and
    /// no `bd` process runs.
    ///
    /// `BdCli` is atomic. It runs one process: `bd update --if-assignee ""
    /// --if-status open --assignee <assignee> --status in_progress -- <id>`.
    /// `bd` 1.3.4 checks the two conditions and writes in one step. When a
    /// condition is false, `bd` writes nothing and exits with the code 13,
    /// and the result is `Ok(false)`.
    ///
    /// The default implementation is not atomic. It reads the bead with
    /// [`BeadsClient::show`] and then writes with [`BeadsClient::edit`], so
    /// a different writer can take the bead between the read and the write.
    /// `HttpClient` uses the default implementation.
    ///
    /// The write check of `BdCli` (see [`BeadsClient::claim`]): the status
    /// is `in_progress`, and the assignee is `assignee`. The result is then
    /// `Ok(true)`. The check cannot tell this claim from an earlier claim
    /// for the same assignee.
    async fn claim_unassigned(&self, id: &BeadId, assignee: &str) -> Result<bool, BeadsError> {
        let assignee = checked_assignee(assignee)?;
        let detail = self.show(id).await?;
        if !is_free(detail.status, detail.assignee.as_deref()) {
            return Ok(false);
        }
        let edit = BeadEdit {
            status: Some(BeadStatus::InProgress),
            assignee: Some(assignee.to_owned()),
            ..BeadEdit::default()
        };
        self.edit(id, &edit).await?;
        Ok(true)
    }

    /// Releases the claim of `assignee` on the bead. `Ok(true)`: the status
    /// is now `open`, and the bead has no assignee. `Ok(false)`: the bead did
    /// not have the status `in_progress` and the assignee `assignee`, and
    /// nothing changed. Thus a release never removes the claim of another
    /// actor.
    ///
    /// The checks of `assignee`, the atomic write of `BdCli` and the default
    /// implementation are as for [`BeadsClient::claim_unassigned`]. `BdCli`
    /// runs `bd update --if-assignee=<assignee> --if-status=in_progress
    /// --assignee= --status=open -- <id>`.
    ///
    /// The write check of `BdCli` (see [`BeadsClient::claim`]): the status is
    /// `open`, and the bead has no assignee.
    async fn release_claim(&self, id: &BeadId, assignee: &str) -> Result<bool, BeadsError> {
        let assignee = checked_assignee(assignee)?;
        let detail = self.show(id).await?;
        if !is_claimed_by(detail.status, detail.assignee.as_deref(), assignee) {
            return Ok(false);
        }
        let edit = BeadEdit {
            status: Some(BeadStatus::Open),
            assignee: Some(String::new()),
            ..BeadEdit::default()
        };
        self.edit(id, &edit).await?;
        Ok(true)
    }

    /// Gives a bead with the status `from` the status `in_progress`.
    /// `Ok(true)`: the status is now `in_progress`, and the assignee is the
    /// same. `Ok(false)`: the bead did not have the status `from` and the
    /// assignee `assignee`, and nothing changed. `None` is a bead without an
    /// assignee.
    ///
    /// The atomic write of `BdCli` and the default implementation are as for
    /// [`BeadsClient::claim_unassigned`]. `BdCli` runs `bd update
    /// --if-assignee=<assignee> --if-status=<from> --status=in_progress --
    /// <id>`.
    ///
    /// The write check of `BdCli` (see [`BeadsClient::claim`]): the status is
    /// `in_progress`, and the assignee is `assignee`.
    async fn set_in_progress(
        &self,
        id: &BeadId,
        from: BeadStatus,
        assignee: Option<&str>,
    ) -> Result<bool, BeadsError> {
        let detail = self.show(id).await?;
        if detail.status != from || !has_assignee(detail.assignee.as_deref(), assignee) {
            return Ok(false);
        }
        self.set_status(id, BeadStatus::InProgress).await?;
        Ok(true)
    }

    /// Adds a `blocks` dependency: `bead` depends on `blocker`. `bd ready`
    /// does not give `bead` until `blocker` is closed. A second call with
    /// the same beads succeeds and adds no second dependency.
    ///
    /// `BdCli` first reads `blocker` with [`BeadsClient::show`], because
    /// `bd dep add` 1.3.4 accepts a blocker that it does not know and stores
    /// the dependency. Thus `blocker` must be a bead of the workspace. Then
    /// `BdCli` runs `bd dep add -- <bead> <blocker>`. An id that `bd` does
    /// not know gives [`BeadsError::NotFound`] with that id. `bd` refuses a
    /// bead that depends on itself and a dependency that makes a cycle.
    ///
    /// The default implementation gives [`BeadsError::Unsupported`].
    /// `HttpClient` uses the default implementation.
    ///
    /// The write check of `BdCli` (see [`BeadsClient::claim`]): `bead` has a
    /// `blocks` dependency on `blocker`.
    async fn add_dependency(&self, bead: &BeadId, blocker: &BeadId) -> Result<(), BeadsError> {
        let _ = (bead, blocker);
        Err(BeadsError::Unsupported("add a dependency".to_owned()))
    }
}

/// Returns `assignee` for [`BeadsClient::claim_unassigned`] and
/// [`BeadsClient::release_claim`], without the
/// spaces at the start and at the end. A blank `assignee` gives
/// [`BeadsError::InvalidEdit`].
pub(crate) fn checked_assignee(assignee: &str) -> Result<&str, BeadsError> {
    match assignee.trim() {
        "" => Err(BeadsError::InvalidEdit(
            "the assignee of the claim is empty".to_owned(),
        )),
        assignee => Ok(assignee),
    }
}

/// Returns true for a free bead: the status is `open`, and the bead has no
/// assignee.
pub(crate) fn is_free(status: BeadStatus, assignee: Option<&str>) -> bool {
    status == BeadStatus::Open && assignee.is_none_or(str::is_empty)
}

/// Returns true when `claimant` has the bead: the status is `in_progress`.
pub(crate) fn is_claimed_by(status: BeadStatus, assignee: Option<&str>, claimant: &str) -> bool {
    status == BeadStatus::InProgress && assignee == Some(claimant)
}

/// Returns true when `assignee` is `expected`. An empty assignee is no
/// assignee.
pub(crate) fn has_assignee(assignee: Option<&str>, expected: Option<&str>) -> bool {
    assignee.unwrap_or_default() == expected.unwrap_or_default()
}

/// The state of a bead after a write, for the write check after a timeout
/// (ARCHITECTURE 7.2).
#[derive(Debug, Clone)]
pub(crate) enum Done {
    Claimed,
    /// A claim for this assignee.
    ClaimedBy(String),
    /// No claim: the bead is free.
    Released,
    /// In progress again, with this assignee. Empty: no assignee.
    InProgressFor(String),
    Status(BeadStatus),
    Closed,
    Reopened,
    Edited(Box<BeadEdit>),
    /// A `blocks` dependency on this bead.
    DependsOn(BeadId),
}

impl Done {
    fn matches(&self, detail: &BeadDetail) -> bool {
        match self {
            Self::Claimed => {
                detail.status == BeadStatus::InProgress
                    && detail.assignee.as_deref().is_some_and(|a| !a.is_empty())
            }
            Self::ClaimedBy(assignee) => {
                detail.status == BeadStatus::InProgress
                    && detail.assignee.as_deref() == Some(assignee.as_str())
            }
            Self::InProgressFor(assignee) => {
                detail.status == BeadStatus::InProgress
                    && detail.assignee.as_deref().unwrap_or_default() == assignee
            }
            Self::Released => is_free(detail.status, detail.assignee.as_deref()),
            Self::Status(status) => detail.status == *status,
            Self::Closed => detail.status == BeadStatus::Closed,
            Self::Reopened => detail.status != BeadStatus::Closed,
            Self::Edited(edit) => edit.is_in(detail),
            Self::DependsOn(blocker) => detail
                .dependencies
                .iter()
                .any(|d| d.id == *blocker && d.kind == DepKind::Blocks),
        }
    }
}

/// The write check: after a [`BeadsError::Timeout`], reads each bead of
/// `ids` with `client` and returns `Ok(())` when the change of `done` is in
/// place in all of them. Other results do not change.
pub(crate) async fn check_write<C: BeadsClient + ?Sized>(
    client: &C,
    ids: &[BeadId],
    result: Result<(), BeadsError>,
    done: &Done,
) -> Result<(), BeadsError> {
    let Err(timeout @ BeadsError::Timeout { .. }) = result else {
        return result;
    };
    for id in ids {
        match client.show(id).await {
            Ok(detail) if done.matches(&detail) => {}
            Ok(_) => return Err(timeout),
            Err(error) => {
                tracing::warn!(%id, %error, "cannot check a write after a timeout");
                return Err(timeout);
            }
        }
    }
    tracing::warn!(?ids, %timeout, "write timed out, but the change is in place");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeBeadsClient, FakeOp, bead};

    /// A client with only the required functions of [`BeadsClient`], so the
    /// default implementations of the other functions run.
    struct Plain(FakeBeadsClient);

    #[async_trait]
    impl BeadsClient for Plain {
        async fn where_info(&self) -> Result<WhereInfo, BeadsError> {
            self.0.where_info().await
        }

        async fn version(&self) -> Result<VersionInfo, BeadsError> {
            self.0.version().await
        }

        async fn list_all(&self) -> Result<Vec<Bead>, BeadsError> {
            self.0.list_all().await
        }

        async fn list_some(&self, ids: &[BeadId]) -> Result<Vec<Bead>, BeadsError> {
            self.0.list_some(ids).await
        }

        async fn show(&self, id: &BeadId) -> Result<BeadDetail, BeadsError> {
            self.0.show(id).await
        }

        async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
            self.0.comments(id).await
        }

        async fn ready(&self) -> Result<Vec<Bead>, BeadsError> {
            self.0.ready().await
        }

        async fn claim_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
            self.0.claim_all(ids).await
        }

        async fn set_status_all(
            &self,
            ids: &[BeadId],
            status: BeadStatus,
        ) -> Result<(), BeadsError> {
            self.0.set_status_all(ids, status).await
        }

        async fn close_all(&self, ids: &[BeadId], reason: &str) -> Result<(), BeadsError> {
            self.0.close_all(ids, reason).await
        }

        async fn reopen_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
            self.0.reopen_all(ids).await
        }

        async fn create(&self, bead: &NewBead) -> Result<BeadId, BeadsError> {
            self.0.create(bead).await
        }

        async fn edit(&self, id: &BeadId, edit: &BeadEdit) -> Result<(), BeadsError> {
            self.0.edit(id, edit).await
        }
    }

    #[tokio::test]
    async fn default_claim_unassigned_reads_the_bead_and_edits_only_a_free_bead() {
        let mut taken = bead("x-2", "Taken");
        taken.assignee = Some("bob".to_owned());
        let mut busy = bead("x-3", "Busy");
        busy.status = BeadStatus::InProgress;
        let client = Plain(FakeBeadsClient::with_beads(vec![
            bead("x-1", "Free"),
            taken.clone(),
            busy.clone(),
        ]));
        let id = BeadId::from("x-1");

        assert_eq!(client.claim_unassigned(&id, " alice ").await, Ok(true));
        let claimed = client.show(&id).await.unwrap();
        assert_eq!(claimed.status, BeadStatus::InProgress);
        assert_eq!(claimed.assignee.as_deref(), Some("alice"));
        assert_eq!(client.0.calls(FakeOp::Edit), 1);

        assert_eq!(client.claim_unassigned(&id, "alice").await, Ok(false));
        for other in ["x-2", "x-3"] {
            let result = client.claim_unassigned(&BeadId::from(other), "alice").await;
            assert_eq!(result, Ok(false), "{other}");
        }
        let listed = client.list_all().await.unwrap();
        assert_eq!(listed[1..], [taken, busy]);
        assert_eq!(client.0.calls(FakeOp::Edit), 1, "no write of a taken bead");

        let missing = BeadId::from("nope");
        assert_eq!(
            client.claim_unassigned(&missing, "alice").await,
            Err(BeadsError::NotFound(missing))
        );
        let shows = client.0.calls(FakeOp::Show);
        let blank = client.claim_unassigned(&id, " ").await;
        assert!(
            matches!(blank, Err(BeadsError::InvalidEdit(_))),
            "{blank:?}"
        );
        assert_eq!(client.0.calls(FakeOp::Show), shows, "no read");
        assert_eq!(client.0.calls(FakeOp::ClaimUnassigned), 0);
    }

    #[tokio::test]
    async fn default_release_claim_changes_only_a_claim_of_the_assignee() {
        let claimed = |id: &str, assignee: &str| {
            let mut bead = bead(id, id);
            bead.status = BeadStatus::InProgress;
            bead.assignee = Some(assignee.to_owned());
            bead
        };
        let mut closed = claimed("x-3", "alice");
        closed.status = BeadStatus::Closed;
        let client = Plain(FakeBeadsClient::with_beads(vec![
            claimed("x-1", "alice"),
            claimed("x-2", "bob"),
            closed,
            bead("x-4", "Free"),
        ]));
        for other in ["x-2", "x-3", "x-4"] {
            let result = client.release_claim(&BeadId::from(other), "alice").await;
            assert_eq!(result, Ok(false), "{other}");
        }
        assert_eq!(client.0.calls(FakeOp::Edit), 0);
        let id = BeadId::from("x-1");
        assert_eq!(client.release_claim(&id, " alice ").await, Ok(true));
        let shown = client.show(&id).await.unwrap();
        assert!(is_free(shown.status, shown.assignee.as_deref()));
    }

    #[tokio::test]
    async fn default_set_in_progress_changes_only_a_bead_with_the_status_and_the_assignee() {
        let closed = |id: &str, assignee: Option<&str>| {
            let mut bead = bead(id, id);
            bead.status = BeadStatus::Closed;
            bead.assignee = assignee.map(str::to_owned);
            bead
        };
        let mut open = closed("x-3", Some("alice"));
        open.status = BeadStatus::Open;
        let client = Plain(FakeBeadsClient::with_beads(vec![
            closed("x-1", Some("alice")),
            closed("x-2", Some("bob")),
            open,
            closed("x-4", None),
        ]));
        for other in ["x-2", "x-3", "x-4"] {
            let id = BeadId::from(other);
            let result = client
                .set_in_progress(&id, BeadStatus::Closed, Some("alice"))
                .await;
            assert_eq!(result, Ok(false), "{other}");
        }
        assert_eq!(client.0.calls(FakeOp::SetStatus), 0);
        for (id, from, assignee) in [
            ("x-1", BeadStatus::Closed, Some("alice")),
            ("x-3", BeadStatus::Open, Some("alice")),
            ("x-4", BeadStatus::Closed, None),
        ] {
            let id = BeadId::from(id);
            let done = client.set_in_progress(&id, from, assignee).await;
            assert_eq!(done, Ok(true));
            let shown = client.show(&id).await.unwrap();
            assert_eq!(shown.status, BeadStatus::InProgress);
            assert_eq!(shown.assignee.as_deref(), assignee);
        }
    }

    #[tokio::test]
    async fn default_add_dependency_is_unsupported() {
        let client = Plain(FakeBeadsClient::with_beads(vec![
            bead("x-1", "A"),
            bead("x-2", "B"),
        ]));
        let err = client
            .add_dependency(&BeadId::from("x-1"), &BeadId::from("x-2"))
            .await
            .unwrap_err();
        assert_eq!(err, BeadsError::Unsupported("add a dependency".to_owned()));
        assert_eq!(
            err.to_string(),
            "this beads backend cannot add a dependency"
        );
        assert_eq!(client.0.calls(FakeOp::AddDependency), 0);
        assert_eq!(client.list_all().await.unwrap()[0].deps(), []);
    }

    #[test]
    fn write_check_states_of_a_claim_and_a_dependency() {
        let mut blocked = bead("x-1", "A");
        blocked.status = BeadStatus::InProgress;
        blocked.assignee = Some("alice".to_owned());
        blocked.dependencies = Some(vec![
            crate::fake::dependency("x-1", "x-2", DepKind::Blocks),
            crate::fake::dependency("x-1", "x-3", DepKind::ParentChild),
        ]);
        let all = [blocked.clone(), bead("x-2", "B"), bead("x-3", "C")];
        let detail = crate::fake::detail_from_bead(&blocked, &all);

        assert!(Done::ClaimedBy("alice".to_owned()).matches(&detail));
        assert!(!Done::ClaimedBy("bob".to_owned()).matches(&detail));
        assert!(Done::DependsOn(BeadId::from("x-2")).matches(&detail));
        assert!(
            !Done::DependsOn(BeadId::from("x-3")).matches(&detail),
            "the parent is not a blocker"
        );
        let mut open = detail.clone();
        open.status = BeadStatus::Open;
        assert!(!Done::ClaimedBy("alice".to_owned()).matches(&open));
    }
}
