//! Agents: definitions, launch plans, sandbox rules, prompts, hook records,
//! session lists, model lists, the plugin, status detection and pane titles.

pub(crate) mod ancestry;
pub mod def;
pub mod exec;
pub mod hook;
pub mod launch;
pub mod models;
pub mod plugin;
pub mod prompt;
pub mod root_lock;
pub mod sandbox;
pub mod session_list;
pub mod status;
pub(crate) mod title;
