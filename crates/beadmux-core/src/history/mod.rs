//! The conversation history of one project: the past conversations of the
//! agent CLIs ("providers") in the project root and in its worktrees.
//!
//! The module only reads the files of the providers. It writes no file: no
//! index, no cache and no copy of a conversation. Each call reads the
//! provider files again. A caller starts a read only when the operator
//! asks for it, and only with the setting `history.enabled`.
//!
//! - [`Sources`] has the directories of the providers.
//! - [`ProjectScope`] has the directories of the project. A conversation is
//!   in the project only when the working directory in its records is in
//!   the scope. The reader reads the text of a file only after this check.
//! - An [`Entry`] is a prompt, generated user text or a visible reply. The
//!   reasoning of the agent, tool calls, tool results, system prompts and
//!   instructions are never entries.
//! - A [`Problem`] is a directory or a file that gave no result. It never
//!   stops the other results.
//! - [`excerpt`] makes the quoted text of a share, and [`share`] sends it
//!   to one idle agent session. They are the only parts of the module
//!   that prepare or send text for an agent, and the other parts do not
//!   call them.

mod access;
mod catalog;
mod claude;
mod codex;
pub mod excerpt;
mod json;
mod model;
mod opencode;
mod opencode_db;
mod provider;
mod scope;
mod search;
mod settings;
pub mod share;
mod sources;
mod text;

pub use access::{Access, HistoryOff, open};
pub use catalog::{Filter, HistoryError, Reader, Scan};
pub use model::{
    Author, Certainty, Conversation, Entry, Link, Linked, Loaded, Place, Problem, Provider,
    SkippedLines, exchange_at, exchanges,
};
pub use scope::ProjectScope;
pub use search::{Match, Query};
pub use settings::HistoryConfig;
pub use sources::{
    CLAUDE_DIR_ENV, CODEX_DIR_ENV, SourceReport, SourceState, Sources, XDG_DATA_ENV,
};
pub use text::{ENTRY_LIMIT, escape_json, one_line, safe_label, safe_path, safe_text};
