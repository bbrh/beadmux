//! The interface to beads data.

use async_trait::async_trait;

use crate::error::BeadsError;
use crate::journal::{Journal, JournalRecord, JournalStop};
use crate::model::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, Comment, NewBead, VersionInfo, WhereInfo,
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

    /// Runs `bd update [--title=<title>] [--type=<type>] [--status=<status>]
    /// [--priority=<p>] [--parent=<id>] [--description=<text>]
    /// [--design=<text>] [--acceptance=<text>] [--notes=<text>]
    /// [--assignee=<name>] [--set-labels=<label>]... -- <id>` with a flag for
    /// each field of `edit` that is not `None`.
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
}

/// The state of a bead after a write, for the write check after a timeout
/// (ARCHITECTURE 7.2).
#[derive(Debug, Clone)]
pub(crate) enum Done {
    Claimed,
    Status(BeadStatus),
    Closed,
    Reopened,
    Edited(Box<BeadEdit>),
}

impl Done {
    fn matches(&self, detail: &BeadDetail) -> bool {
        match self {
            Self::Claimed => {
                detail.status == BeadStatus::InProgress
                    && detail.assignee.as_deref().is_some_and(|a| !a.is_empty())
            }
            Self::Status(status) => detail.status == *status,
            Self::Closed => detail.status == BeadStatus::Closed,
            Self::Reopened => detail.status != BeadStatus::Closed,
            Self::Edited(edit) => edit.is_in(detail),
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
