//! The beads integration of `bdd`: the bead model, the `bd` CLI client, the
//! bead tree and the change detection for the workspace.
//!
//! `bdd` reads beads data only through the `bd` CLI (`bd ... --json`).

#![warn(missing_docs)]

mod cli;
mod client;
mod error;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
mod model;
mod tree;
mod watch;

pub use cli::{BdCli, BdCliConfig};
pub use client::BeadsClient;
pub use error::BeadsError;
pub use model::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, Comment, DepKind, Dependency, LinkedBead,
    NewBead, VersionInfo, WhereInfo, natural_cmp,
};
pub use tree::{BeadTree, MarkSummary, Marks, StartTimes, TreeFilter, TreeRow, TreeState};
pub use watch::{ReloadReason, WatchConfig, WatchError, WorkspaceWatcher};
