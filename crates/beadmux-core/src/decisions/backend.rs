//! The beads commands that the decisions module uses.

use std::future::Future;

use beadmux_beads::{
    BdCli, BeadId, BeadsClient, BeadsError, Comment, Guarded, MetaBead, NewRecord, RecordUpdate,
};

use super::record::LABEL;

/// The beads data of the decision records. [`BdCli`] is the real backend.
/// Tests use [`super::memory::MemoryBackend`].
pub trait Backend: Send + Sync {
    /// All beads with the label [`LABEL`], closed beads included.
    fn records(&self) -> impl Future<Output = Result<Vec<MetaBead>, BeadsError>> + Send;

    /// The beads with these ids. An id that `bd` does not know has no bead
    /// in the result.
    fn beads(
        &self,
        ids: &[BeadId],
    ) -> impl Future<Output = Result<Vec<MetaBead>, BeadsError>> + Send;

    /// Makes the bead of a record and returns its id.
    fn create(&self, record: &NewRecord)
    -> impl Future<Output = Result<BeadId, BeadsError>> + Send;

    /// Changes a bead when the guard of `update` holds.
    fn update(
        &self,
        id: &BeadId,
        update: &RecordUpdate,
    ) -> impl Future<Output = Result<Guarded, BeadsError>> + Send;

    /// Adds a comment to a bead.
    fn comment(
        &self,
        id: &BeadId,
        text: &str,
    ) -> impl Future<Output = Result<(), BeadsError>> + Send;

    /// The comments of a bead, the oldest first.
    fn comments(
        &self,
        id: &BeadId,
    ) -> impl Future<Output = Result<Vec<Comment>, BeadsError>> + Send;
}

impl Backend for BdCli {
    async fn records(&self) -> Result<Vec<MetaBead>, BeadsError> {
        self.list_labeled(LABEL).await
    }

    async fn beads(&self, ids: &[BeadId]) -> Result<Vec<MetaBead>, BeadsError> {
        self.list_meta(ids).await
    }

    async fn create(&self, record: &NewRecord) -> Result<BeadId, BeadsError> {
        self.create_record(record).await
    }

    async fn update(&self, id: &BeadId, update: &RecordUpdate) -> Result<Guarded, BeadsError> {
        self.update_guarded(id, update).await
    }

    async fn comment(&self, id: &BeadId, text: &str) -> Result<(), BeadsError> {
        self.add_comment(id, text).await
    }

    async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        BeadsClient::comments(self, id).await
    }
}
