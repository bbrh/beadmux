//! An async wrapper over the tmux command line.
//!
//! `bdm` runs each agent in its own session on a private tmux server
//! (`tmux -L <socket>`). This crate starts, lists, reads, sends keys to and
//! stops these sessions. It runs tmux with argv elements, never with a shell,
//! and it finds sessions by exact name. A control mode client
//! ([`ControlClient`]) streams the output of the panes of one session.
//! [`OuterTmux`] opens windows in the tmux server of the user, when `bdm`
//! runs inside tmux.

mod client;
mod control;
mod error;
mod escape;
mod model;
mod outer;

pub use client::Tmux;
pub use control::{ControlClient, ControlEvent, ScreenCapture};
pub use error::TmuxError;
pub use model::{
    CaptureOpts, CursorStyle, FIELD_SEPARATOR, NewSession, NewShell, OPTION_AGENT, OPTION_BEAD,
    OPTION_CUSTOM_NAME, OPTION_PROJECT, OPTION_TERMINAL, OPTION_WORKDIR, PaneCursor, PaneInfo,
    PaneMouse, PaneState, ScreenState, TmuxVersion, is_valid_session_name, session_name_for,
};
pub use outer::OuterTmux;
