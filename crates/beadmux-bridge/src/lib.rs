//! The parts of `bdm-bridge`: select a project on the host and run `bdm`
//! inside its VM.
//!
//! The host has only the targets and the connection tools. This crate does
//! not read a repository and does not run a project command on the host.

pub mod config;
mod guest;
mod process;
pub mod tools;
pub mod transport;
