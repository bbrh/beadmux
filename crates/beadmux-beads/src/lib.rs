//! The beads integration of `bdm`: the bead model, the `bd` CLI client, the
//! `bd serve` HTTP client, the bead tree and the change detection for the
//! workspace.
//!
//! `bdm` reads beads data only through `bd`: the CLI (`bd ... --json`) or the
//! HTTP API of `bd serve`.

#![warn(missing_docs)]

mod cli;
mod client;
mod counts;
mod error;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
mod http;
mod journal;
mod model;
mod tree;
mod watch;

pub use cli::{
    BdCli, BdCliConfig, ExternalBead, Guard, Guarded, LinearPull, MetaBead, NewRecord, RecordUpdate,
};
pub use client::BeadsClient;
pub use counts::BeadCounts;
pub use error::BeadsError;
pub use http::{HttpClient, HttpConfig, bd_actor};
pub use journal::{BeadChanges, Journal, JournalEvent, JournalRecord, JournalStop};
pub use model::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, Comment, DepKind, Dependency, LinkedBead,
    NewBead, VersionInfo, WhereInfo, clean_labels, natural_cmp,
};
pub use tree::{BeadTree, Marks, StartTimes, TreeFilter, TreeRow, TreeSort, TreeState};
pub use watch::{ReloadReason, WatchConfig, WatchError, WorkspaceWatcher};
