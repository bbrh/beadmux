//! `bdm history`: the conversation history of the project (ARCHITECTURE
//! 8.23). The commands `status`, `list`, `search` and `show` only read.
//! They do not open the agent runtime, so they work without tmux and
//! without a live agent. `bdm history share` is in [`super::history_share`].
//!
//! With the setting `history.enabled = false`, the default, `list`,
//! `search` and `show` read no file of a provider and give the exit
//! status 1. An agent session cannot run these commands: they give the exit
//! status 1.
//!
//! The text of a conversation is untrusted. The core gives it without
//! escape sequences and without control characters other than the line
//! break and the tab.

use std::fmt::Write as _;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use beadmux_core::agent::sandbox::home_dir;
use beadmux_core::history::{
    self, Author, Conversation, Entry, Filter, HistoryOff, Loaded, Match, Problem, Provider, Query,
    Reader, SourceState, Sources, escape_json, exchange_at, exchanges, one_line, safe_label,
    safe_path,
};
use beadmux_core::runtime::session_of_this_process;
use beadmux_core::{Config, Paths};
use beadmux_tmux::Tmux;
use chrono::{DateTime, Duration, FixedOffset, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use clap::{Args, Subcommand};
use serde_json::json;

use super::agent::{NO_CALLER, caller};
use super::history_share::{self, ShareArgs};
use crate::context::{LoadOptions, discover, project_root_of};

/// The width of one line of a prompt or a reply in the output of `search`.
const LINE_MAX: usize = 160;
/// The width of the first prompt in the output of `list`.
const TITLE_MAX: usize = 70;

#[derive(Debug, Subcommand)]
pub enum HistoryCommand {
    /// Show the setting, the directories of the providers and what bdm
    /// stores. With the history off, bdm does not look at the directories.
    Status {
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// List the conversations of the project, the newest first.
    ///
    /// A conversation is in the project when the working directory in its
    /// records is the project root, a worktree of the project or a
    /// directory in them. `?` after a bead or a session marks a value
    /// that bdm inferred from the directory, the run time or the branch.
    List {
        #[command(flatten)]
        filter: FilterArgs,
        /// The largest number of conversations.
        #[arg(long, value_name = "N", default_value_t = 30)]
        limit: usize,
        /// Write JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Search the prompts and the visible replies of the conversations of
    /// the project.
    ///
    /// An entry matches when it has each word, without a difference
    /// between upper case and lower case. bdm shows one match for each
    /// exchange: the prompt and the last reply. bdm never searches the
    /// reasoning of an agent, a tool call, a tool result or instructions.
    Search {
        /// The words.
        #[arg(required = true, value_name = "WORD")]
        query: Vec<String>,
        #[command(flatten)]
        filter: FilterArgs,
        /// Search only the prompts.
        #[arg(long, conflicts_with = "replies")]
        prompts: bool,
        /// Search only the replies.
        #[arg(long)]
        replies: bool,
        /// Search also the generated text of the user turn, for example the
        /// summary of a compaction.
        #[arg(long)]
        generated: bool,
        /// The largest number of matches.
        #[arg(long, value_name = "N", default_value_t = 20)]
        limit: usize,
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Show one conversation, or one exchange of it.
    ///
    /// The command does not resume the agent and sends nothing.
    Show {
        /// The key of a conversation from `list` or `search`, for example
        /// claude:1f0c9a2e, or the start of a session id.
        conversation: String,
        /// Show only the exchange with the entry of this number: the
        /// prompt and the entries up to the next prompt.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        at: Option<u64>,
        /// Show also the generated text of the user turn.
        #[arg(long)]
        generated: bool,
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Send selected entries of a conversation to one idle agent session
    /// as quoted context, after a preview and a confirmation.
    Share(ShareArgs),
}

/// The filters of `list` and `search`.
#[derive(Debug, Clone, Default, Args)]
pub struct FilterArgs {
    /// Only this provider: claude, codex or opencode.
    #[arg(long, value_name = "ID", value_parser = parse_provider)]
    provider: Option<Provider>,
    /// Only the conversations of this bead.
    #[arg(long, value_name = "ID")]
    bead: Option<String>,
    /// Only the conversations of this agent session of bdm, or with a
    /// provider session id that starts with this text.
    #[arg(long, value_name = "NAME")]
    session: Option<String>,
    /// Only the conversations with a change at or after this time: a date
    /// (2026-10-01), a time (2026-10-01T09:00:00Z) or a number of days
    /// (7d).
    #[arg(long, value_name = "TIME")]
    since: Option<String>,
    /// Only the conversations that started at or before this time: a date
    /// (the full day), a time or a number of days.
    #[arg(long, value_name = "TIME")]
    until: Option<String>,
}

impl FilterArgs {
    fn filter(&self, clock: &Clock) -> anyhow::Result<Filter> {
        let time = |text: &Option<String>, end: bool, option: &str| {
            text.as_deref()
                .map(|text| {
                    clock
                        .parse(text, end)
                        .with_context(|| format!("cannot use the value {text:?} of {option}"))
                })
                .transpose()
        };
        Ok(Filter {
            provider: self.provider,
            bead: self.bead.clone(),
            session: self.session.clone(),
            since: time(&self.since, false, "--since")?,
            until: time(&self.until, true, "--until")?,
        })
    }
}

fn parse_provider(id: &str) -> Result<Provider, String> {
    Provider::parse(id).ok_or_else(|| {
        let known: Vec<&str> = Provider::ALL.iter().map(|p| p.id()).collect();
        format!("the providers are {}", known.join(", "))
    })
}

/// The current time and the time zone of the output.
#[derive(Debug, Clone, Copy)]
pub(super) struct Clock {
    pub now: DateTime<Utc>,
    pub offset: FixedOffset,
}

impl Clock {
    pub(super) fn local() -> Clock {
        let now = Local::now();
        Clock {
            offset: *now.offset(),
            now: now.with_timezone(&Utc),
        }
    }

    /// A time of an option: `2026-10-01` (the start of the day, or its end
    /// with `end`), an RFC 3339 time, or `7d` (7 days before now).
    fn parse(&self, text: &str, end: bool) -> anyhow::Result<DateTime<Utc>> {
        if let Some(days) = text.strip_suffix('d').and_then(|n| n.parse::<u32>().ok()) {
            return Ok(self.now - Duration::days(i64::from(days)));
        }
        if let Ok(time) = DateTime::parse_from_rfc3339(text) {
            return Ok(time.with_timezone(&Utc));
        }
        let date = NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .context("give a date as 2026-10-01, a time as 2026-10-01T09:00:00Z or days as 7d")?;
        let time = if end {
            NaiveTime::from_hms_milli_opt(23, 59, 59, 999)
        } else {
            NaiveTime::from_hms_opt(0, 0, 0)
        };
        let local = date.and_time(time.context("the time of the day")?);
        self.offset
            .from_local_datetime(&local)
            .single()
            .map(|time| time.with_timezone(&Utc))
            .context("the date is not valid in the local time zone")
    }

    /// `2026-10-02 09:00` in the time zone of the output.
    pub(super) fn show(&self, time: Option<DateTime<Utc>>) -> String {
        time.map_or_else(
            || "not known".to_owned(),
            |time| {
                time.with_timezone(&self.offset)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            },
        )
    }
}

/// What a `bdm history` command needs, without the agent runtime.
pub(super) struct Env {
    pub paths: Paths,
    pub config: Config,
    pub project_root: PathBuf,
    /// The workspace: the beads directory of the project.
    pub workspace: PathBuf,
    pub sources: Sources,
    pub clock: Clock,
}

impl Env {
    /// Loads the configuration and finds the workspace, as the first
    /// steps of [`crate::context::AppContext::load`]. It does not check
    /// tmux or an agent CLI.
    pub(super) async fn load(options: &LoadOptions) -> anyhow::Result<Env> {
        let paths = Paths::from_env()?;
        let overrides = options.overrides();
        let (global, _) = Config::load(&paths, None, &overrides)?;
        let (_, workspace) = discover(&global, &options.dir).await?;
        let project_root = project_root_of(&workspace.path);
        let (config, _) = Config::load(&paths, Some(&project_root), &overrides)?;
        Ok(Env {
            paths,
            config,
            project_root,
            workspace: workspace.path,
            sources: Sources::from_env(home_dir().as_deref()),
            clock: Clock::local(),
        })
    }

    /// Opens the reader, or tells the operator how to turn the history on.
    pub(super) async fn reader(&self, notes: &mut String) -> anyhow::Result<Reader> {
        let opened = history::open(
            &self.paths,
            &self.config,
            &self.project_root,
            &self.workspace,
            self.sources.clone(),
        )
        .await;
        match opened {
            Ok(access) => {
                for note in access.notes {
                    let _ = writeln!(notes, "note: {note}");
                }
                Ok(access.reader)
            }
            Err(HistoryOff) => bail!(
                "the conversation history is off, so bdm reads no conversation. To turn it on, \
                 set `enabled = true` in the section [history] of {}",
                self.paths.config_file().display()
            ),
        }
    }
}

/// The agent session that runs a history command: the session of the agent
/// pane, else the value of `BDM_SESSION`. The commands need no tmux, so without
/// it, the reads and the dry run go by `BDM_SESSION`. A share that sends
/// (`sends`) then fails. This function opens no runtime, because a read writes
/// nothing.
async fn history_caller(options: &LoadOptions, sends: bool) -> anyhow::Result<Option<String>> {
    let paths = Paths::from_env()?;
    let (config, _) = Config::load(&paths, None, &options.overrides())?;
    let pane = match Tmux::new(config.tmux.socket).list_panes().await {
        Ok(panes) => session_of_this_process(&panes).await.context(NO_CALLER)?,
        Err(error) if sends => return Err(error).context(NO_CALLER),
        Err(error) => {
            tracing::warn!(%error, "cannot look for the agent pane");
            None
        }
    };
    Ok(pane.or_else(caller))
}

/// An agent session cannot read the conversation history.
fn check_caller(caller: Option<&str>) -> anyhow::Result<()> {
    match caller {
        Some(name) => bail!(
            "bdm history is a command of the operator. The agent session {name} cannot read \
             the conversation history"
        ),
        None => Ok(()),
    }
}

/// `bdm history <command>`.
pub async fn run(options: &LoadOptions, command: HistoryCommand) -> anyhow::Result<ExitCode> {
    let sends = matches!(&command, HistoryCommand::Share(args) if !args.dry_run);
    check_caller(history_caller(options, sends).await?.as_deref())?;
    let command = match command {
        HistoryCommand::Share(args) => return history_share::run(options, args).await,
        other => other,
    };
    let env = Env::load(options).await?;
    let Output { out, notes } = execute(&env, command).await?;
    print!("{out}");
    eprint!("{notes}");
    Ok(ExitCode::SUCCESS)
}

/// The text of a command for stdout, and the notes for stderr.
#[derive(Debug, Default)]
struct Output {
    out: String,
    notes: String,
}

/// Runs a read-only command.
async fn execute(env: &Env, command: HistoryCommand) -> anyhow::Result<Output> {
    let mut output = Output::default();
    if let HistoryCommand::Status { json } = command {
        output.out = status(env, json)?;
        return Ok(output);
    }
    let reader = env.reader(&mut output.notes).await?;
    let clock = env.clock;
    let result_file = {
        let paths = env.paths.clone();
        move |session: &str| paths.session_result_file(session)
    };
    // The reads of the provider files block.
    let (out, notes) = tokio::task::spawn_blocking(move || -> anyhow::Result<(String, String)> {
        let mut out = String::new();
        let mut notes = String::new();
        match command {
            HistoryCommand::List {
                filter,
                limit,
                json,
            } => {
                let filter = filter.filter(&clock)?;
                let (found, scan) = reader.list(&filter, Some(limit));
                note_problems(&mut notes, &scan.problems);
                if scan.stopped {
                    let _ = writeln!(notes, "note: more conversations exist. Give --limit.");
                }
                if json {
                    out = json_text(&found)?;
                } else {
                    out = list_table(&found, &clock);
                }
            }
            HistoryCommand::Search {
                query,
                filter,
                prompts,
                replies,
                generated,
                limit,
                json,
            } => {
                let filter = filter.filter(&clock)?;
                let mut query = Query::new(&query.join(" ")).context("the query has no word")?;
                query.prompts = !replies;
                query.replies = !prompts;
                query.generated = generated;
                let mut found: Vec<Match> = Vec::new();
                let scan = reader.search(&query, &filter, &mut |m| {
                    if found.len() >= limit {
                        return ControlFlow::Break(());
                    }
                    found.push(m);
                    ControlFlow::Continue(())
                });
                note_problems(&mut notes, &scan.problems);
                if scan.stopped {
                    let _ = writeln!(notes, "note: more matches exist. Give --limit.");
                }
                if json {
                    let rows: Vec<serde_json::Value> = found.iter().map(match_json).collect();
                    out = json_text(&rows)?;
                } else {
                    out = matches_text(&found, &clock);
                }
            }
            HistoryCommand::Show {
                conversation,
                at,
                generated,
                json,
            } => {
                let conversation = reader.find(&conversation)?;
                let loaded = reader.load(&conversation)?;
                let at = at.and_then(|at| usize::try_from(at).ok());
                let view = View::new(&conversation, &loaded, at)?;
                if json {
                    out = json_text(&view.json())?;
                } else {
                    let result = conversation
                        .link
                        .session
                        .as_ref()
                        .map(|session| result_file(&session.value))
                        .filter(|file| file.is_file());
                    out = view.text(&clock, generated, result);
                }
            }
            HistoryCommand::Status { .. } | HistoryCommand::Share(_) => {}
        }
        Ok((out, notes))
    })
    .await
    .context("the read of the conversation history stopped")??;
    output.out = out;
    output.notes.push_str(&notes);
    Ok(output)
}

/// `value` as JSON text for the terminal. A path can have a character that
/// a terminal acts on, and `serde_json` escapes only the control characters
/// below U+0020.
fn json_text(value: &impl serde::Serialize) -> anyhow::Result<String> {
    Ok(escape_json(&serde_json::to_string_pretty(value)?) + "\n")
}

fn note_problems(notes: &mut String, problems: &[Problem]) {
    for problem in problems {
        let _ = writeln!(notes, "note: skipped {problem}");
    }
}

/// `bdm history status`. With the history off, the command does not look
/// at the directories of the providers.
fn status(env: &Env, json: bool) -> anyhow::Result<String> {
    let enabled = env.config.history.enabled;
    let sources = env.sources.clone().only(&env.config.history.providers());
    let config_file = env.paths.config_file();
    if json {
        let providers: Vec<serde_json::Value> = if enabled {
            sources
                .inventory()
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<_, _>>()?
        } else {
            Provider::ALL
                .iter()
                .map(|provider| json!({"provider": provider, "path": sources.dir(*provider)}))
                .collect()
        };
        let value = json!({
            "enabled": enabled,
            "config_file": config_file,
            "project_root": env.project_root,
            "providers": providers,
            "index": false,
        });
        return json_text(&value);
    }
    let mut out = String::new();
    let state = if enabled { "on" } else { "off" };
    let _ = writeln!(out, "Conversation history: {state}");
    let _ = writeln!(out, "Project root: {}", env.project_root.display());
    if enabled {
        let _ = writeln!(out, "\nProviders:");
        for report in sources.inventory() {
            let path = report
                .path
                .as_ref()
                .map_or_else(|| "-".to_owned(), |path| path.display().to_string());
            let state = match &report.state {
                SourceState::Off => "off (history.providers)".to_owned(),
                other => other.label(),
            };
            let _ = writeln!(out, "  {:<12} {path}  {state}", report.provider.name());
        }
    } else {
        let _ = writeln!(
            out,
            "\nbdm reads no conversation. To turn the history on, set this in {}:\n\n  \
             [history]\n  enabled = true",
            config_file.display()
        );
        let _ = writeln!(out, "\nProviders (bdm did not look at the directories):");
        for provider in Provider::ALL {
            let path = sources.dir(provider).map_or_else(
                || "off (history.providers)".to_owned(),
                |p| p.display().to_string(),
            );
            let _ = writeln!(out, "  {:<12} {path}", provider.name());
        }
    }
    let _ = writeln!(
        out,
        "\nStorage: bdm keeps no index and no copy of a conversation. Each command reads the \
         files of the providers again, and writes nothing."
    );
    Ok(out)
}

/// `-` for a value that bdm does not know.
fn or_dash(value: Option<String>) -> String {
    value.unwrap_or_else(|| "-".to_owned())
}

/// The table of `bdm history list`.
fn list_table(conversations: &[Conversation], clock: &Clock) -> String {
    if conversations.is_empty() {
        return "No conversation of this project.\n".to_owned();
    }
    let rows: Vec<[String; 6]> = conversations
        .iter()
        .map(|c| {
            [
                clock.show(c.time()),
                c.provider.id().to_owned(),
                c.short_key(),
                or_dash(c.link.bead.as_ref().map(|bead| bead.label())),
                or_dash(c.link.session.as_ref().map(|session| session.label())),
                c.title
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |title| one_line(title, TITLE_MAX)),
            ]
        })
        .collect();
    let head = [
        "CHANGED",
        "PROVIDER",
        "CONVERSATION",
        "BEAD",
        "SESSION",
        "FIRST PROMPT",
    ];
    let width = |i: usize| {
        rows.iter()
            .map(|row| row[i].chars().count())
            .chain([head[i].len()])
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..5).map(width).collect();
    let mut out = String::new();
    let mut line = |cells: [&str; 6]| {
        for (i, cell) in cells.iter().enumerate() {
            match widths.get(i) {
                Some(width) => {
                    let _ = write!(out, "{cell:<width$}  ");
                }
                None => out.push_str(cell),
            }
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('\n');
    };
    line(head);
    for row in &rows {
        line(row.each_ref().map(String::as_str));
    }
    out
}

/// One line of the head of a match or of a conversation: the key, the
/// time, the bead and the session.
fn conversation_line(c: &Conversation, clock: &Clock) -> String {
    let mut line = format!("{} · {}", c.short_key(), clock.show(c.time()));
    if let Some(bead) = &c.link.bead {
        let _ = write!(line, " · bead {}", bead.label());
    }
    if let Some(session) = &c.link.session {
        let _ = write!(line, " · session {}", session.label());
    }
    line
}

/// The text of `bdm history search`.
fn matches_text(found: &[Match], clock: &Clock) -> String {
    if found.is_empty() {
        return "No match in the conversations of this project.\n".to_owned();
    }
    let mut out = String::new();
    for (i, m) in found.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "{}", conversation_line(&m.conversation, clock));
        let mut line = |entry: &Entry, text: &str| {
            let _ = writeln!(out, "  [{}] {}: {text}", entry.index, entry.author.label());
        };
        if let Some(prompt) = &m.prompt {
            line(prompt, &one_line(&prompt.text, LINE_MAX));
        }
        line(&m.entry, &m.snippet);
        if let Some(reply) = &m.reply {
            line(reply, &one_line(&reply.text, LINE_MAX));
        }
        let _ = writeln!(
            out,
            "  bdm history show {} --at {}",
            m.conversation.short_key(),
            m.entry.index
        );
    }
    out
}

fn match_json(m: &Match) -> serde_json::Value {
    json!({
        "conversation": m.conversation,
        "entry": m.entry,
        "snippet": m.snippet,
        "prompt": m.prompt,
        "reply": m.reply,
        "exchange": [m.exchange.0, m.exchange.1],
    })
}

/// The entries that `bdm history show` shows.
struct View<'a> {
    conversation: &'a Conversation,
    loaded: &'a Loaded,
    /// The positions of the shown entries in `loaded.entries`.
    shown: std::ops::Range<usize>,
    /// The number of the shown exchange and of all exchanges, with `--at`.
    exchange: Option<(usize, usize)>,
}

impl<'a> View<'a> {
    fn new(
        conversation: &'a Conversation,
        loaded: &'a Loaded,
        at: Option<usize>,
    ) -> anyhow::Result<View<'a>> {
        let entries = &loaded.entries;
        let (shown, exchange) = match at {
            None => (0..entries.len(), None),
            Some(at) => {
                if at > entries.len() {
                    bail!(
                        "the conversation {} has {} entries, so it has no entry {at}",
                        conversation.short_key(),
                        entries.len()
                    );
                }
                let shown = exchange_at(entries, at - 1);
                let all = exchanges(entries);
                let number = all
                    .iter()
                    .position(|range| *range == shown)
                    .map_or(1, |i| i + 1);
                (shown, Some((number, all.len())))
            }
        };
        Ok(View {
            conversation,
            loaded,
            shown,
            exchange,
        })
    }

    fn entries(&self) -> &'a [Entry] {
        &self.loaded.entries[self.shown.clone()]
    }

    fn json(&self) -> serde_json::Value {
        json!({
            "conversation": self.conversation,
            "entries": self.entries(),
            "entry_count": self.loaded.entries.len(),
            "skipped_lines": self.loaded.skipped,
        })
    }

    fn text(&self, clock: &Clock, generated: bool, result: Option<PathBuf>) -> String {
        let c = self.conversation;
        let mut out = String::new();
        let mut field = |name: &str, value: String| {
            let _ = writeln!(out, "{:<14}{value}", format!("{name}:"));
        };
        field("Conversation", c.key());
        field("Provider", c.provider.name().to_owned());
        field("Started", clock.show(c.started_at));
        field("Last change", clock.show(c.updated_at));
        field(
            "Directory",
            format!("{} ({})", safe_path(&c.cwd), c.place.label()),
        );
        if let Some(branch) = &c.branch {
            field("Branch", safe_label(branch));
        }
        let certainty = |label: String| match label.strip_suffix('?') {
            Some(value) => format!("{value} (inferred)"),
            None => label,
        };
        match &c.link.bead {
            Some(bead) => field(
                "Bead",
                format!("{}. See: bd show {}", certainty(bead.label()), bead.value),
            ),
            None => field("Bead", "not known".to_owned()),
        }
        match &c.link.session {
            Some(session) => field("Session", certainty(session.label())),
            None => field("Session", "not known".to_owned()),
        }
        if let Some(owner) = &c.link.owner {
            field("Owner", safe_label(owner));
        }
        if let (Some(file), Some(session)) = (result, &c.link.session) {
            field(
                "Result",
                format!("{}. See: bdm result {}", safe_path(&file), session.value),
            );
        }
        field("File", safe_path(&c.file));
        let skipped = self.loaded.skipped;
        let mut count = format!("{}", self.loaded.entries.len());
        if !skipped.is_empty() {
            let mut parts = Vec::new();
            if skipped.malformed > 0 {
                parts.push(format!("{} lines that bdm cannot read", skipped.malformed));
            }
            if skipped.too_long > 0 {
                parts.push(format!("{} lines above the size limit", skipped.too_long));
            }
            if skipped.partial {
                parts.push("a last line that is not complete".to_owned());
            }
            let _ = write!(count, " (skipped: {})", parts.join(", "));
        }
        field("Entries", count);
        for entry in self.entries() {
            let time = entry
                .time
                .map(|time| format!(" · {}", clock.show(Some(time))))
                .unwrap_or_default();
            let _ = write!(out, "\n[{}] {}{time}", entry.index, entry.author.label());
            if entry.author == Author::Generated && !generated {
                let lines = entry.text.lines().count();
                let noun = if lines == 1 { "line" } else { "lines" };
                let _ = writeln!(out, " ({lines} {noun}, --generated shows the text)");
                continue;
            }
            let _ = writeln!(out, "\n{}", entry.text);
            if entry.truncated {
                let _ = writeln!(out, "[the entry is longer: bdm shows its first part]");
            }
        }
        if self.loaded.entries.is_empty() {
            let _ = writeln!(
                out,
                "\nThe conversation has no prompt and no visible reply."
            );
        }
        if let Some((number, total)) = self.exchange {
            let _ = write!(out, "\nExchange {number} of {total}.");
            let key = c.short_key();
            if self.shown.start > 0 {
                let _ = write!(
                    out,
                    " Before: bdm history show {key} --at {}.",
                    self.shown.start
                );
            }
            if self.shown.end < self.loaded.entries.len() {
                let _ = write!(
                    out,
                    " Next: bdm history show {key} --at {}.",
                    self.shown.end + 1
                );
            }
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use beadmux_core::{AgentSession, SessionStore};
    use beadmux_testutil::history as fx;
    use std::path::Path;

    pub(in crate::cli) const EPIC_ID: &str = "11111111-1111-4111-8111-111111111111";

    /// A project with the history on, the epic conversation of Claude Code
    /// in the project root, a Codex rollout and conversations of two other
    /// projects.
    pub(in crate::cli) struct World {
        _dir: tempfile::TempDir,
        pub base: PathBuf,
        pub env: Env,
    }

    pub(in crate::cli) fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("src/my-app");
        std::fs::create_dir_all(root.join(".beads")).unwrap();
        let mut config = Config::default();
        config.history.enabled = true;
        let env = Env {
            paths: Paths::new(base.join("config"), base.join("data")),
            config,
            workspace: root.join(".beads"),
            project_root: root.clone(),
            sources: Sources {
                claude: Some(base.join("claude")),
                codex: Some(base.join("codex")),
                opencode: Some(base.join("opencode")),
            },
            clock: Clock {
                now: Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap(),
                offset: FixedOffset::east_opt(0).unwrap(),
            },
        };
        let claude = env.sources.claude.clone().unwrap();
        let codex = env.sources.codex.clone().unwrap();
        let text = fx::fill(fx::CLAUDE_EPIC, &root, EPIC_ID, "main");
        fx::set_mtime(
            &fx::write_claude(&claude, &root, EPIC_ID, &text),
            1_790_931_840,
        );
        let text = fx::fill(fx::CODEX_CURRENT, &root, "22222222-codex", "main");
        let file = fx::write_codex(&codex, "2026-11-05", "22222222-codex", &text);
        fx::set_mtime(&file, 1_793_867_700);
        let zebra = [("user", "The epic coordination of the ZEBRA project")];
        for (other, id) in [("src/my/app", "other-1"), ("src/my-app-2", "other-2")] {
            let cwd = base.join(other);
            let text = fx::claude_lines(&cwd, id, None, "2026-10-03T10:00", &zebra);
            fx::write_claude(&claude, &cwd, id, &text);
        }
        let cwd = base.join("src/other");
        let text = fx::codex_lines(&cwd, "other-3", None, "2026-11-05T08:30", &zebra);
        fx::write_codex(&codex, "2026-11-06", "other-3", &text);
        World {
            base,
            env,
            _dir: dir,
        }
    }

    /// Adds a record of the session store.
    pub(in crate::cli) fn add_session(env: &Env, name: &str, bead: &str, id: Option<&str>) {
        let session = AgentSession {
            name: name.to_owned(),
            bead_id: bead.to_owned(),
            agent: "claude".to_owned(),
            workdir: env.project_root.clone(),
            agent_session_id: id.map(str::to_owned),
            created_at: Utc.with_ymd_and_hms(2026, 10, 2, 8, 59, 0).unwrap(),
            resumed_at: None,
            start_prompt: false,
            ended_at: None,
            exit_code: None,
            review: None,
            branch_review: None,
            validation: None,
            reading: None,
            worktree: None,
            wrapper: None,
            sandbox: None,
            model: None,
            effort: None,
            custom_name: None,
            owner: None,
            promotion: None,
            paths: None,
            start_commit: None,
            root_start: None,
            root_lock: None,
            run: None,
        };
        SessionStore::for_workspace(&env.paths, &env.workspace)
            .update(|sessions| sessions.push(session))
            .unwrap();
    }

    fn list(filter: FilterArgs) -> HistoryCommand {
        HistoryCommand::List {
            filter,
            limit: 30,
            json: false,
        }
    }

    fn search(words: &str) -> HistoryCommand {
        HistoryCommand::Search {
            query: words.split(' ').map(str::to_owned).collect(),
            filter: FilterArgs::default(),
            prompts: false,
            replies: false,
            generated: false,
            limit: 20,
            json: false,
        }
    }

    fn show(conversation: &str, at: Option<u64>) -> HistoryCommand {
        HistoryCommand::Show {
            conversation: conversation.to_owned(),
            at,
            generated: false,
            json: false,
        }
    }

    #[tokio::test]
    async fn show_prints_a_directory_a_branch_and_a_bead_as_one_safe_line_each() {
        let w = world();
        // A directory name and a branch with an escape sequence, a
        // direction mark and a line break.
        let evil = "\u{1b}]0;title\u{7}\u{202e}\nBead: forged";
        let cwd = w.env.project_root.join(format!("sub{evil}"));
        let branch = format!("bead/y-7{evil}");
        let turns = [("user", "A question"), ("assistant", "An answer")];
        let text = fx::claude_lines(&cwd, "eeee", Some(&branch), "2026-10-03T10:00", &turns);
        let claude = w.env.sources.claude.clone().unwrap();
        fx::write_claude(&claude, &cwd, "eeee", &text);

        let output = execute(&w.env, show("claude:eeee", None)).await.unwrap();
        let out = output.out;
        assert!(out.chars().all(|c| c == '\n' || !c.is_control()), "{out:?}");
        assert!(!out.contains('\u{202e}'));
        let root = w.env.project_root.display();
        assert!(
            out.contains(&format!(
                "Directory:    {root}/sub Bead: forged (subdirectory)\n"
            )),
            "{out}"
        );
        assert!(
            out.contains("Branch:       bead/y-7 Bead: forged\n"),
            "{out}"
        );
        // The forged text starts no line of its own.
        let beads: Vec<&str> = out.lines().filter(|l| l.starts_with("Bead:")).collect();
        assert_eq!(
            beads,
            ["Bead:         y-7 Bead: forged (inferred). See: bd show y-7 Bead: forged"]
        );

        // The JSON keeps the values of the records, with escapes.
        let command = HistoryCommand::Show {
            conversation: "claude:eeee".to_owned(),
            at: None,
            generated: false,
            json: true,
        };
        let out = execute(&w.env, command).await.unwrap().out;
        assert!(out.chars().all(|c| c == '\n' || !c.is_control()), "{out:?}");
        assert!(!out.contains('\u{202e}'));
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            value["conversation"]["cwd"],
            cwd.to_string_lossy().into_owned()
        );
        assert_eq!(value["conversation"]["branch"], "bead/y-7 Bead: forged");
    }

    /// The names of the files below `dir`, for a check that a command
    /// wrote nothing.
    fn files_below(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(read) = std::fs::read_dir(dir) else {
            return found;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(files_below(&path));
            } else {
                found.push(path);
            }
        }
        found.sort();
        found
    }

    #[tokio::test]
    async fn the_list_has_the_conversations_of_the_project() {
        let w = world();
        add_session(&w.env, "bdm-x-1", "x-1", Some(EPIC_ID));
        let before = files_below(&w.base);
        let output = execute(&w.env, list(FilterArgs::default())).await.unwrap();
        assert_eq!(
            output.out,
            "CHANGED           PROVIDER  CONVERSATION     BEAD  SESSION  FIRST PROMPT\n\
             2026-11-05 08:35  codex     codex:22222222   -     -        Add a retry to the sync of the epic coordination status.\n\
             2026-10-02 09:04  claude    claude:11111111  x-1   bdm-x-1  How must the epic coordination work when two agents edit the same fil…\n"
        );
        assert_eq!(output.notes, "");
        // The command wrote no file.
        assert_eq!(files_below(&w.base), before);

        let filter = FilterArgs {
            bead: Some("x-1".to_owned()),
            since: Some("2026-10-02".to_owned()),
            until: Some("30d".to_owned()),
            provider: Some(Provider::Claude),
            session: Some("bdm-x-1".to_owned()),
        };
        let output = execute(&w.env, list(filter)).await.unwrap();
        assert_eq!(output.out.lines().count(), 2, "{}", output.out);
        let none = FilterArgs {
            bead: Some("y-9".to_owned()),
            ..FilterArgs::default()
        };
        let output = execute(&w.env, list(none)).await.unwrap();
        assert_eq!(output.out, "No conversation of this project.\n");
        let bad = FilterArgs {
            since: Some("last week".to_owned()),
            ..FilterArgs::default()
        };
        let err = format!("{:#}", execute(&w.env, list(bad)).await.unwrap_err());
        assert!(
            err.starts_with("cannot use the value \"last week\" of --since"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn the_list_as_json_has_the_link_with_its_certainty() {
        let w = world();
        add_session(&w.env, "bdm-x-1", "x-1", Some(EPIC_ID));
        let command = HistoryCommand::List {
            filter: FilterArgs::default(),
            limit: 1,
            json: true,
        };
        let output = execute(&w.env, command).await.unwrap();
        let rows: serde_json::Value = serde_json::from_str(&output.out).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["provider"], "codex");
        assert_eq!(rows[0]["place"]["kind"], "root");
        assert_eq!(rows[0]["link"]["session"], serde_json::Value::Null);
        assert_eq!(
            output.notes,
            "note: more conversations exist. Give --limit.\n"
        );
        let command = HistoryCommand::List {
            filter: FilterArgs {
                provider: Some(Provider::Claude),
                ..FilterArgs::default()
            },
            limit: 5,
            json: true,
        };
        let output = execute(&w.env, command).await.unwrap();
        let rows: serde_json::Value = serde_json::from_str(&output.out).unwrap();
        assert_eq!(
            rows[0]["link"]["bead"],
            json!({"value": "x-1", "certainty": "recorded"})
        );
        assert_eq!(rows[0]["id"], EPIC_ID);
    }

    #[tokio::test]
    async fn a_search_shows_the_exchange_and_the_command_to_open_it() {
        let w = world();
        let output = execute(&w.env, search("epic coordination")).await.unwrap();
        assert_eq!(
            output.out,
            "codex:22222222 · 2026-11-05 08:35\n  \
             [2] operator: Add a retry to the sync of the epic coordination status.\n  \
             [3] agent: The sync now tries three times, with a wait of one second.\n  \
             bdm history show codex:22222222 --at 2\n\
             \n\
             claude:11111111 · 2026-10-02 09:04\n  \
             [1] operator: How must the epic coordination work when two agents edit the same file?\n  \
             [3] agent: The epic coordination uses one coordinator session. It gives each child bead to one helper session, so two agents do not edit the same file.\n  \
             bdm history show claude:11111111 --at 1\n"
        );
        // No text of another project, and no hidden text.
        assert!(!output.out.contains("ZEBRA"));
        for hidden in [
            "ZEBRA",
            "HIDDEN-REASONING",
            "TOOL-PAYLOAD",
            "PRIVATE-INSTRUCTIONS",
        ] {
            let output = execute(&w.env, search(hidden)).await.unwrap();
            assert_eq!(
                output.out,
                "No match in the conversations of this project.\n"
            );
        }
        // A match in a reply shows its prompt first.
        let output = execute(&w.env, search("merge conflicts")).await.unwrap();
        assert!(
            output.out.contains(
                "  [7] operator: Then why did the plan change to one worktree for each child?\n  \
                 [8] agent: The plan changed because a shared worktree gave merge conflicts."
            ),
            "{}",
            output.out
        );
        let json = HistoryCommand::Search {
            query: vec!["retry".to_owned()],
            filter: FilterArgs::default(),
            prompts: true,
            replies: false,
            generated: false,
            limit: 1,
            json: true,
        };
        let output = execute(&w.env, json).await.unwrap();
        let rows: serde_json::Value = serde_json::from_str(&output.out).unwrap();
        assert_eq!(rows[0]["entry"]["index"], 2);
        assert_eq!(rows[0]["entry"]["author"], "operator");
        assert_eq!(rows[0]["exchange"], json!([2, 3]));
        assert_eq!(rows[0]["conversation"]["provider"], "codex");
    }

    #[tokio::test]
    async fn show_gives_one_exchange_with_the_source_and_the_next_commands() {
        let w = world();
        add_session(&w.env, "bdm-x-1", "x-1", Some(EPIC_ID));
        let result = w.env.paths.session_result_file("bdm-x-1");
        std::fs::create_dir_all(result.parent().unwrap()).unwrap();
        std::fs::write(&result, "The result.\n").unwrap();
        let output = execute(&w.env, show("claude:1111", Some(8))).await.unwrap();
        let file = w
            .base
            .join("claude/projects")
            .join(fx::claude_dir_name(&w.env.project_root))
            .join(format!("{EPIC_ID}.jsonl"));
        let expected = format!(
            "Conversation: claude:{EPIC_ID}\n\
             Provider:     Claude Code\n\
             Started:      2026-10-02 09:00\n\
             Last change:  2026-10-02 09:04\n\
             Directory:    {root} (project root)\n\
             Branch:       main\n\
             Bead:         x-1. See: bd show x-1\n\
             Session:      bdm-x-1\n\
             Result:       {result}. See: bdm result bdm-x-1\n\
             File:         {file}\n\
             Entries:      11\n\
             \n\
             [7] operator · 2026-10-02 09:02\n\
             Then why did the plan change to one worktree for each child?\n\
             \n\
             [8] agent · 2026-10-02 09:02\n\
             The plan changed because a shared worktree gave merge conflicts. Each child now has its own worktree.\n\
             \n\
             [9] generated · 2026-10-02 09:03 (1 line, --generated shows the text)\n\
             \n\
             Exchange 2 of 3. Before: bdm history show claude:11111111 --at 6. Next: bdm history show claude:11111111 --at 10.\n",
            root = w.env.project_root.display(),
            result = result.display(),
            file = file.display(),
        );
        assert_eq!(output.out, expected);

        // The first prompt of a bead session has no verified author.
        let output = execute(&w.env, show(EPIC_ID, Some(1))).await.unwrap();
        assert!(
            output
                .out
                .contains("\n[1] prompt? · 2026-10-02 09:00\nHow must")
        );
        assert!(
            output
                .out
                .contains("Exchange 1 of 3. Next: bdm history show")
        );
        assert!(!output.out.contains("Before:"));
        // The whole conversation, with the generated text.
        let all = HistoryCommand::Show {
            conversation: EPIC_ID.to_owned(),
            at: None,
            generated: true,
            json: false,
        };
        let output = execute(&w.env, all).await.unwrap();
        assert!(
            output
                .out
                .contains("\n[9] generated · 2026-10-02 09:03\nThis session is being continued")
        );
        assert!(
            output
                .out
                .contains("\n[11] agent · 2026-10-02 09:04\nDone.")
        );
        assert!(!output.out.contains("Exchange"));
        for hidden in ["HIDDEN-REASONING", "TOOL-PAYLOAD", "SIDECHAIN"] {
            assert!(!output.out.contains(hidden), "{hidden}");
        }
        let err = execute(&w.env, show(EPIC_ID, Some(12))).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "the conversation claude:11111111 has 11 entries, so it has no entry 12"
        );
    }

    #[tokio::test]
    async fn show_marks_what_bdm_does_not_know_and_what_it_skipped() {
        let w = world();
        let claude = w.env.sources.claude.clone().unwrap();
        let tree = w.env.project_root.join(".bdm/worktrees/bdm-y-2");
        let text = fx::fill(fx::CLAUDE_MALFORMED, &tree, "33333333-bad", "bead/y-2");
        fx::write_claude(&claude, &tree, "33333333-bad", &text);
        let json = HistoryCommand::Show {
            conversation: "codex:2222".to_owned(),
            at: None,
            generated: false,
            json: false,
        };
        let output = execute(&w.env, json).await.unwrap();
        assert!(
            output
                .out
                .contains("Bead:         not known\nSession:      not known\n")
        );
        assert!(!output.out.contains("Result:"));
        // The project is not a git repository, so the worktree directory
        // of bdm is not in the scope: the conversation is in a
        // subdirectory, with the bead of its branch.
        let output = execute(&w.env, show("3333", None)).await.unwrap();
        assert!(output.out.contains("(subdirectory)"), "{}", output.out);
        assert!(
            output
                .out
                .contains("Bead:         y-2 (inferred). See: bd show y-2\n")
        );
        assert!(output.out.contains(
            "Entries:      2 (skipped: 2 lines that bdm cannot read, a last line that is not complete)\n"
        ));
        assert!(!output.out.contains("PARTIAL-WRITE") && !output.out.contains("DUPLICATE-RECORD"));
        let as_json = HistoryCommand::Show {
            conversation: "3333".to_owned(),
            at: Some(2),
            generated: false,
            json: true,
        };
        let output = execute(&w.env, as_json).await.unwrap();
        let value: serde_json::Value = serde_json::from_str(&output.out).unwrap();
        assert_eq!(value["entry_count"], 2);
        assert_eq!(value["entries"].as_array().unwrap().len(), 2);
        assert_eq!(value["skipped_lines"]["malformed"], 2);
        assert_eq!(
            value["conversation"]["link"]["bead"]["certainty"],
            "inferred"
        );
    }

    #[tokio::test]
    async fn an_ambiguous_id_names_the_candidates() {
        let w = world();
        let claude = w.env.sources.claude.clone().unwrap();
        let root = &w.env.project_root;
        for id in ["44444444-a", "44444444-b"] {
            let text = fx::claude_lines(root, id, None, "2026-10-03T10:00", &[("user", "x")]);
            fx::write_claude(&claude, root, id, &text);
        }
        let err = execute(&w.env, show("4444", None))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("2 conversations have an id that starts with 4444: ")
                && err.contains("claude:44444444-a")
                && err.contains("claude:44444444-b"),
            "{err}"
        );
        let err = execute(&w.env, show("other-1", None)).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "no conversation of this project has the id other-1"
        );
    }

    #[tokio::test]
    async fn terminal_escapes_of_a_conversation_are_not_in_the_output() {
        let w = world();
        let claude = w.env.sources.claude.clone().unwrap();
        let text = fx::fill(
            fx::CLAUDE_ESCAPES,
            &w.env.project_root,
            "55555555-esc",
            "main",
        );
        fx::write_claude(&claude, &w.env.project_root, "55555555-esc", &text);
        let mut all = String::new();
        for command in [
            list(FilterArgs::default()),
            search("status"),
            show("5555", None),
        ] {
            all.push_str(&execute(&w.env, command).await.unwrap().out);
        }
        assert!(all.contains("Print the status red please"));
        assert!(all.contains("Status: ok done\n\tend"));
        assert!(!all.contains("PWNED-TITLE"));
        assert!(
            all.chars()
                .all(|c| !c.is_control() || matches!(c, '\n' | '\t')),
            "{all:?}"
        );
        assert!(!all.contains('\u{202e}'));
    }

    #[tokio::test]
    async fn with_the_history_off_only_status_works_and_no_provider_directory_is_read() {
        let mut w = world();
        w.env.config.history.enabled = false;
        // A provider directory that fails each read: with the history off,
        // no command comes to it.
        let claude = w.env.sources.claude.clone().unwrap();
        let mode = |mode| std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(claude.join("projects"), mode(0o000)).unwrap();
        let commands = [
            list(FilterArgs::default()),
            search("epic"),
            show(EPIC_ID, None),
        ];
        for command in commands {
            let err = execute(&w.env, command).await.unwrap_err().to_string();
            assert!(
                err.starts_with("the conversation history is off, so bdm reads no conversation.")
                    && err.contains("set `enabled = true` in the section [history] of")
                    && err.ends_with("config/config.toml"),
                "{err}"
            );
        }
        let output = execute(&w.env, HistoryCommand::Status { json: false })
            .await
            .unwrap();
        std::fs::set_permissions(claude.join("projects"), mode(0o755)).unwrap();
        assert!(
            output.out.starts_with("Conversation history: off\n"),
            "{}",
            output.out
        );
        assert!(
            output
                .out
                .contains("bdm reads no conversation. To turn the history on")
        );
        assert!(
            output
                .out
                .contains("Providers (bdm did not look at the directories):")
        );
        assert!(!output.out.contains("found") && !output.out.contains("not readable"));
        assert!(
            output
                .out
                .contains("Storage: bdm keeps no index and no copy of a conversation.")
        );
        let output = execute(&w.env, HistoryCommand::Status { json: true })
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&output.out).unwrap();
        assert_eq!(value["enabled"], false);
        assert_eq!(value["index"], false);
        assert_eq!(value["providers"][0].get("state"), None);
        // bdm made no data directory.
        assert!(!w.env.paths.data_dir().exists());
    }

    #[tokio::test]
    async fn status_reports_each_provider_with_the_history_on() {
        let mut w = world();
        let database = w.base.join("opencode/opencode.db");
        drop(fx::opencode_db(&database));
        let output = execute(&w.env, HistoryCommand::Status { json: false })
            .await
            .unwrap();
        let expected = format!(
            "Conversation history: on\n\
             Project root: {root}\n\
             \n\
             Providers:\n  \
             Claude Code  {base}/claude/projects  found\n  \
             Codex        {base}/codex/sessions  found\n  \
             OpenCode     {base}/opencode  found\n\
             \n\
             Storage: bdm keeps no index and no copy of a conversation. Each command reads the files of the providers again, and writes nothing.\n",
            root = w.env.project_root.display(),
            base = w.base.display(),
        );
        assert_eq!(output.out, expected);

        // A storage format that bdm cannot read.
        std::fs::write(&database, "not a database, but a file with a text").unwrap();
        let output = execute(&w.env, HistoryCommand::Status { json: false })
            .await
            .unwrap();
        let line = "opencode  found, but bdm cannot read the SQLite database opencode.db \
                    (file is not a database)\n";
        assert!(output.out.contains(line), "{}", output.out);
        let output = execute(&w.env, HistoryCommand::Status { json: true })
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&output.out).unwrap();
        assert_eq!(value["providers"][2]["state"], "not_supported");
        assert_eq!(
            value["providers"][2]["reason"],
            "the SQLite database opencode.db (file is not a database)"
        );

        w.env.config.history.providers = vec!["claude".to_owned()];
        let output = execute(&w.env, HistoryCommand::Status { json: true })
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&output.out).unwrap();
        assert_eq!(value["enabled"], true);
        assert_eq!(value["providers"][0]["state"], "found");
        assert_eq!(value["providers"][1]["state"], "off");
        assert_eq!(value["providers"][1]["path"], serde_json::Value::Null);
    }

    #[test]
    fn an_agent_session_cannot_run_the_command() {
        assert!(check_caller(None).is_ok());
        let err = check_caller(Some("bdm-x-1")).unwrap_err();
        assert_eq!(
            err.to_string(),
            "bdm history is a command of the operator. The agent session bdm-x-1 cannot read \
             the conversation history"
        );
    }

    #[test]
    fn the_command_line_has_the_browse_commands_and_the_share() {
        use super::super::{Cli, Command};
        use clap::Parser as _;
        let parse = |args: &[&str]| {
            let args = ["bdm", "history"].iter().chain(args).copied();
            match Cli::try_parse_from(args).map(|cli| cli.command) {
                Ok(Some(Command::History { command })) => Ok(command),
                Ok(other) => panic!("{other:?}"),
                Err(err) => Err(err.to_string()),
            }
        };
        assert!(matches!(
            parse(&["status", "--json"]),
            Ok(HistoryCommand::Status { json: true })
        ));
        match parse(&[
            "list",
            "--provider",
            "codex",
            "--bead",
            "x-1",
            "--since",
            "7d",
        ]) {
            Ok(HistoryCommand::List {
                filter,
                limit,
                json,
            }) => {
                assert_eq!(filter.provider, Some(Provider::Codex));
                assert_eq!(filter.bead.as_deref(), Some("x-1"));
                assert_eq!(filter.since.as_deref(), Some("7d"));
                assert_eq!((limit, json), (30, false));
            }
            other => panic!("{other:?}"),
        }
        let err = parse(&["list", "--provider", "cursor"]).unwrap_err();
        assert!(
            err.contains("the providers are claude, codex, opencode"),
            "{err}"
        );
        match parse(&[
            "search",
            "epic",
            "coordination",
            "--prompts",
            "--limit",
            "5",
        ]) {
            Ok(HistoryCommand::Search {
                query,
                prompts,
                replies,
                generated,
                limit,
                ..
            }) => {
                assert_eq!(query, ["epic", "coordination"]);
                assert!(prompts && !replies && !generated);
                assert_eq!(limit, 5);
            }
            other => panic!("{other:?}"),
        }
        assert!(parse(&["search"]).is_err());
        assert!(parse(&["search", "x", "--prompts", "--replies"]).is_err());
        assert!(matches!(
            parse(&["show", "claude:1f0c", "--at", "7"]),
            Ok(HistoryCommand::Show { at: Some(7), .. })
        ));
        assert!(parse(&["show", "claude:1f0c", "--at", "0"]).is_err());
        // A share needs the entries and the recipient.
        assert!(matches!(
            parse(&[
                "share",
                "claude:1f0c",
                "--entries",
                "7-8",
                "--to",
                "bdm-x-2"
            ]),
            Ok(HistoryCommand::Share(_))
        ));
        assert!(matches!(
            parse(&["share", "claude:1f0c", "--at", "7", "--dry-run"]),
            Ok(HistoryCommand::Share(_))
        ));
        assert!(parse(&["share", "claude:1f0c", "--to", "bdm-x-2"]).is_err());
        assert!(parse(&["share", "claude:1f0c", "--entries", "7"]).is_err());
        assert!(
            parse(&[
                "share",
                "claude:1f0c",
                "--entries",
                "7",
                "--at",
                "7",
                "--dry-run"
            ])
            .is_err()
        );
        // No browse command has an option that sends text.
        for browse in [
            &["list"][..],
            &["search", "word"],
            &["show", "claude:1f0c"],
            &["status"],
        ] {
            let args: Vec<&str> = browse.iter().copied().chain(["--to", "bdm-x-2"]).collect();
            let err = parse(&args).unwrap_err();
            assert!(err.contains("unexpected argument '--to'"), "{err}");
        }
    }

    #[test]
    fn a_time_option_is_a_date_a_time_or_a_number_of_days() {
        let clock = Clock {
            now: Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap(),
            offset: FixedOffset::east_opt(2 * 3600).unwrap(),
        };
        let parse = |text: &str, end: bool| clock.parse(text, end).unwrap().to_rfc3339();
        assert_eq!(parse("2026-10-01", false), "2026-09-30T22:00:00+00:00");
        assert_eq!(parse("2026-10-01", true), "2026-10-01T21:59:59.999+00:00");
        assert_eq!(
            parse("2026-10-01T09:00:00Z", true),
            "2026-10-01T09:00:00+00:00"
        );
        assert_eq!(parse("7d", false), "2026-11-24T12:00:00+00:00");
        assert_eq!(parse("0d", true), "2026-12-01T12:00:00+00:00");
        for bad in ["", "d", "yesterday", "2026-13-01", "-1d", "7"] {
            assert!(clock.parse(bad, false).is_err(), "{bad}");
        }
        let time = Utc.with_ymd_and_hms(2026, 10, 1, 23, 30, 0).unwrap();
        assert_eq!(clock.show(Some(time)), "2026-10-02 01:30");
        assert_eq!(clock.show(None), "not known");
    }
}
