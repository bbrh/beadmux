//! The reads of the conversation history for the executor. Each request
//! of the browser starts one task. A task reads the provider files on a
//! blocking thread and sends its result as [`Event`] messages.
//!
//! No task runs before the operator opens the browser, and no task keeps
//! data after its last message. With `history.enabled = false`, a task
//! reads no provider file ([`beadmux_core::history::open`]).

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use beadmux_core::agent::sandbox::home_dir;
use beadmux_core::history::share::send_excerpt;
use beadmux_core::history::{self, Conversation, Filter, Query, Reader, Sources};
use beadmux_core::runtime::Runtime;
use beadmux_core::{Config, Paths};

use super::{Event, Hit, LIST_LIMIT, ListEnd, Request, Row, Setting};
use crate::tui::app::Msg;
use crate::tui::exec::MsgSender;

/// The rows of one [`Event::Rows`] message.
const CHUNK: usize = 25;

/// What a read of the conversation history needs.
#[derive(Debug, Clone)]
pub struct Jobs {
    paths: Paths,
    config: Arc<Config>,
    project_root: PathBuf,
    workspace: PathBuf,
    sources: Sources,
    /// The number of the newest list request. A task of an older request
    /// stops.
    newest: Arc<AtomicU64>,
}

impl Jobs {
    /// The jobs of the project in `project_root`. The directories of the
    /// providers come from the environment.
    pub fn new(paths: &Paths, config: &Config, project_root: &Path, workspace: &Path) -> Jobs {
        Jobs {
            paths: paths.clone(),
            config: Arc::new(config.clone()),
            project_root: project_root.to_path_buf(),
            workspace: workspace.to_path_buf(),
            sources: Sources::from_env(home_dir().as_deref()),
            newest: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The same jobs with other provider directories.
    #[cfg(test)]
    pub fn with_sources(mut self, sources: Sources) -> Jobs {
        self.sources = sources;
        self
    }

    /// The setting for the browser.
    pub fn setting(&self) -> Setting {
        Setting {
            enabled: self.config.history.enabled,
            config_file: self.paths.config_file(),
        }
    }

    /// Starts the task of `request`.
    pub fn run(&self, request: Request, runtime: Option<&Runtime>, tx: &MsgSender) {
        let send = {
            let tx = tx.clone();
            move |event: Event| {
                let _ = tx.send(Msg::History(Box::new(event)));
            }
        };
        match request {
            Request::List { seq, filter, query } => {
                self.newest.store(seq, Ordering::SeqCst);
                let (jobs, newest) = (self.clone(), Arc::clone(&self.newest));
                tokio::spawn(async move {
                    let result = match jobs.reader().await {
                        Ok((reader, notes)) => {
                            let rows = send.clone();
                            let work =
                                move || list(&reader, seq, &filter, query.as_ref(), &newest, &rows);
                            match tokio::task::spawn_blocking(work).await {
                                Ok(mut end) => {
                                    end.notes.splice(0..0, notes);
                                    Ok(end)
                                }
                                Err(err) => Err(format!("the read stopped: {err}")),
                            }
                        }
                        Err(err) => Err(err),
                    };
                    send(Event::Listed { seq, result });
                });
            }
            Request::Load { seq, conversation } => {
                let jobs = self.clone();
                tokio::spawn(async move {
                    let result = match jobs.reader().await {
                        Ok((reader, _)) => load(reader, *conversation).await,
                        Err(err) => Err(err),
                    };
                    send(Event::Loaded { seq, result });
                });
            }
            // No list request has the number 0.
            Request::Stop => self.newest.store(0, Ordering::SeqCst),
            Request::Share { recipient, message } => {
                let name = recipient.name().to_owned();
                let Some(runtime) = runtime.cloned() else {
                    let result = Err("tmux is not available.".to_owned());
                    send(Event::Shared { name, result });
                    return;
                };
                tokio::spawn(async move {
                    let result = send_excerpt(&runtime, &recipient, &message)
                        .await
                        .map_err(|err| err.to_string());
                    send(Event::Shared { name, result });
                });
            }
        }
    }

    /// The reader of the project and the notes of its open.
    async fn reader(&self) -> Result<(Reader, Vec<String>), String> {
        history::open(
            &self.paths,
            &self.config,
            &self.project_root,
            &self.workspace,
            self.sources.clone(),
        )
        .await
        .map(|access| (access.reader, access.notes))
        .map_err(|off| format!("{off}. Set `enabled = true` in the section [history]."))
    }
}

/// Reads the list or the matches of `query`, and sends the rows in parts.
/// The read stops at [`LIST_LIMIT`] rows, and when a newer request exists.
fn list(
    reader: &Reader,
    seq: u64,
    filter: &Filter,
    query: Option<&Query>,
    newest: &AtomicU64,
    send: &dyn Fn(Event),
) -> ListEnd {
    let mut part: Vec<Row> = Vec::new();
    let mut count = 0usize;
    let mut full = false;
    let mut push = |row: Row| -> ControlFlow<()> {
        if newest.load(Ordering::SeqCst) != seq {
            return ControlFlow::Break(());
        }
        if count >= LIST_LIMIT {
            full = true;
            return ControlFlow::Break(());
        }
        count += 1;
        part.push(row);
        if part.len() >= CHUNK {
            let rows = std::mem::take(&mut part);
            send(Event::Rows { seq, rows });
        }
        ControlFlow::Continue(())
    };
    let scan = match query {
        Some(query) => reader.search(query, filter, &mut |found| {
            push(Row {
                hit: Some(Hit {
                    entry: found.entry.index,
                    author: found.entry.author,
                    snippet: found.snippet,
                }),
                conversation: found.conversation,
            })
        }),
        None => reader.scan(filter, &mut |conversation| {
            push(Row {
                conversation,
                hit: None,
            })
        }),
    };
    if !part.is_empty() {
        send(Event::Rows { seq, rows: part });
    }
    ListEnd {
        notes: scan
            .problems
            .iter()
            .map(|problem| format!("skipped {problem}"))
            .collect(),
        more: full,
    }
}

async fn load(reader: Reader, conversation: Conversation) -> Result<history::Loaded, String> {
    let work = move || reader.load(&conversation).map_err(|err| err.to_string());
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| format!("the read stopped: {err}"))?
}
