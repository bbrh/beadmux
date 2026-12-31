//! The parts of `bdm-bridge`: select a project on the host and run `bdm`
//! inside its VM.
//!
//! The host has only the targets and the connection tools. This crate does
//! not read a repository and does not run a project command on the host.

pub mod capacity;
pub mod clock;
pub mod config;
mod guest;
pub mod overview;
mod process;
pub mod resources;
pub mod summary;
pub mod tools;
pub mod transport;
pub mod tui;
pub mod voyages;
