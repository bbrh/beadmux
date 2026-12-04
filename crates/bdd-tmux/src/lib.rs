//! An async wrapper over the tmux command line.
//!
//! `bdd` runs each agent in its own session on a private tmux server
//! (`tmux -L <socket>`). This crate starts, lists, reads, sends keys to and
//! stops these sessions. It runs tmux with argv elements, never with a shell,
//! and it finds sessions by exact name. A control mode client
//! ([`ControlClient`]) streams the output of the panes of one session.

mod client;
mod control;
mod error;
mod escape;
mod model;

pub use client::Tmux;
pub use control::{ControlClient, ControlEvent, ScreenCapture};
pub use error::TmuxError;
pub use model::{
    CaptureOpts, FIELD_SEPARATOR, NewSession, OPTION_AGENT, OPTION_BEAD, OPTION_PROJECT,
    PaneCursor, PaneInfo, PaneState, ScreenState, TmuxVersion, is_valid_session_name,
    session_name_for,
};
