//! The interface to beads data.

use async_trait::async_trait;

use crate::error::BeadsError;
use crate::model::{Bead, BeadDetail, BeadId, Comment, VersionInfo, WhereInfo};

/// Reads beads data. [`crate::BdCli`] runs the `bd` CLI. Tests can use the fake
/// client of the `fake` feature.
#[async_trait]
pub trait BeadsClient: Send + Sync {
    /// Runs `bd where --json`: the workspace path and the id prefix.
    async fn where_info(&self) -> Result<WhereInfo, BeadsError>;

    /// Runs `bd version --json`.
    async fn version(&self) -> Result<VersionInfo, BeadsError>;

    /// Runs `bd list --all --limit 0 --json`: all beads, closed beads included.
    async fn list_all(&self) -> Result<Vec<Bead>, BeadsError>;

    /// Runs `bd show <id> --json`: one bead with its embedded dependencies.
    async fn show(&self, id: &BeadId) -> Result<BeadDetail, BeadsError>;

    /// Runs `bd comments <id> --json`.
    async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError>;
}
