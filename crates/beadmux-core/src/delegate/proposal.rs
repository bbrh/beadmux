//! The proposal of a plan run: the beads that the coordinator wants to
//! make, their dependencies and the open questions.
//!
//! The coordinator writes the proposal as TOML and gives it to `bdm`
//! ([`propose`]). `bdm` writes no bead then. The operator reads the
//! proposal, can change the file, and accepts it ([`apply`]). Only the
//! accept writes beads.
//!
//! ```toml
//! [[bead]]
//! key = "parser"
//! title = "Parse the model list"
//! description = "Read the list that the agent prints."
//! acceptance = "A test reads the recorded list."
//! areas = ["cli"]
//!
//! [[bead]]
//! key = "docs"
//! title = "Document the model list"
//! type = "chore"
//! priority = 3
//! depends_on = ["parser"]
//!
//! [[question]]
//! text = "Must the parser read the old format?"
//! ```
//!
//! The key names a bead in the proposal. The accept is safe to do again:
//!
//! - The run record keeps the bead id of each key that an accept made. A
//!   second accept makes no second bead for such a key.
//! - Each accept reads `bd` again. A bead with the same title below the
//!   same parent is a duplicate: `bdm` makes no bead and does not change
//!   the bead that exists.
//!
//! A new bead gets a parent in the scope of the run, so an accept writes
//! only below the beads that the operator approved.
//!
//! The text of a proposal is not trusted. [`plan`] removes the characters
//! that a terminal does not show, for example a direction mark or a tag
//! character. The summary and the accept use the text of the plan. Thus
//! the operator reads the text that the accept writes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use beadmux_beads::{Bead, BeadId, BeadsClient, NewBead};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::caller::{StepCaller, load_for_coordinator};
use super::run::{RunMode, RunRecord, RunScope, RunState, RunStore};
use super::select::AREA_PREFIX;
use super::text::{clean_block, clean_line, count_removed, printable};
use super::{DelegateError, Result};
use crate::error::io_err;
use crate::fsutil::{atomic_write, blocking};

/// The largest proposal file, in bytes.
pub const MAX_PROPOSAL_BYTES: usize = 256 * 1024;
/// The largest number of beads in one proposal.
pub const MAX_PROPOSED_BEADS: usize = 50;
/// The largest number of questions in one proposal.
pub const MAX_QUESTIONS: usize = 30;
/// The types that a proposed bead can have.
pub const PROPOSED_TYPES: [&str; 4] = ["task", "bug", "feature", "chore"];

const MAX_KEY: usize = 40;
const MAX_TITLE: usize = 200;
const MAX_AREA: usize = 30;

/// The largest number of columns of one line of the summary of a plan. The
/// Delegate window shows a line of this width on a terminal with 80 columns.
const SUMMARY_COLUMNS: usize = 70;
/// The start of a line that continues a text of the summary. No other line
/// of the summary starts with it, so the text of a bead cannot look like a
/// line of the summary.
const CONTINUED: &str = "        | ";
/// The columns of the text after [`CONTINUED`].
const CONTINUED_ROOM: usize = SUMMARY_COLUMNS - CONTINUED.len();

/// An example of a proposal file, for the instructions of the coordinator
/// and for the documentation.
pub const PROPOSAL_EXAMPLE: &str = r#"[[bead]]
key = "parser"
title = "Parse the model list"
description = "Read the list that the agent prints."
acceptance = "A test reads the recorded list."
areas = ["cli"]

[[bead]]
key = "docs"
title = "Document the model list"
type = "chore"
priority = 3
depends_on = ["parser"]

[[question]]
text = "Must the parser read the old format?"
"#;

/// A proposal: the content of the proposal file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// The beads to make.
    #[serde(default, rename = "bead")]
    pub beads: Vec<ProposedBead>,
    /// The questions that the coordinator cannot answer.
    #[serde(default, rename = "question")]
    pub questions: Vec<Question>,
}

/// One bead of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedBead {
    /// The name of the bead in the proposal: lowercase ASCII letters,
    /// digits and `-`.
    pub key: String,
    /// The title.
    pub title: String,
    /// The type: one of [`PROPOSED_TYPES`].
    #[serde(default = "default_type", rename = "type")]
    pub issue_type: String,
    /// The priority from 0 (the highest) to 4.
    #[serde(default = "default_priority")]
    pub priority: u8,
    /// The id of the parent bead. Without it, the parent is the epic of
    /// the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The description.
    #[serde(default)]
    pub description: String,
    /// The acceptance criteria.
    #[serde(default)]
    pub acceptance: String,
    /// The blockers of the bead: keys of this proposal, or ids of beads
    /// that exist.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// The areas of the project that the bead changes. Each area becomes
    /// the label `area:<name>`. Two beads with the same area do not run at
    /// the same time.
    #[serde(default)]
    pub areas: Vec<String>,
}

/// One open question of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// The question.
    pub text: String,
}

fn default_type() -> String {
    "task".to_owned()
}

fn default_priority() -> u8 {
    2
}

impl Proposal {
    /// Reads a proposal from the TOML text `text`. A text that is too
    /// large, is not TOML or has an unknown key gives
    /// [`DelegateError::InvalidProposal`].
    pub fn parse(text: &str) -> Result<Proposal> {
        if text.len() > MAX_PROPOSAL_BYTES {
            let problem = format!(
                "the proposal has {} bytes. The limit is {MAX_PROPOSAL_BYTES} bytes",
                text.len()
            );
            return Err(invalid(vec![problem]));
        }
        toml::from_str(text).map_err(|error| invalid(vec![error.to_string().trim().to_owned()]))
    }
}

fn invalid(problems: Vec<String>) -> DelegateError {
    DelegateError::InvalidProposal { problems }
}

/// What an accept does with one bead of the proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanAction {
    /// The accept makes the bead.
    Create,
    /// An earlier accept of this run made the bead.
    Applied {
        /// The id of the bead.
        id: String,
    },
    /// A bead with the same title exists below the same parent. The accept
    /// makes no bead and does not change the bead that exists.
    Duplicate {
        /// The id of the bead that exists.
        id: String,
    },
}

/// One bead of the proposal with its parent and its action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    /// The bead of the proposal, with clean text.
    pub bead: ProposedBead,
    /// The id of the parent bead.
    pub parent: String,
    /// What an accept does with the bead.
    pub action: PlanAction,
}

/// A blocker of a proposed bead.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DepTarget {
    /// A bead of the proposal, by its key.
    Key(String),
    /// A bead that exists, by its id.
    Bead(String),
}

/// One dependency of the proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedDep {
    /// The key of the bead that waits.
    pub bead: String,
    /// The blocker.
    pub blocker: DepTarget,
}

/// What an accept of a proposal does: the result of [`plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyPlan {
    /// The beads of the proposal, in the order of the proposal.
    pub items: Vec<PlanItem>,
    /// The dependencies of the proposal.
    pub dependencies: Vec<PlannedDep>,
    /// The open questions.
    pub questions: Vec<String>,
    /// The number of characters of the proposal file that [`plan`] removed
    /// from the text or replaced, for example hidden characters.
    pub removed: usize,
}

impl ApplyPlan {
    /// The number of beads that an accept makes.
    pub fn creates(&self) -> usize {
        let is_create = |item: &&PlanItem| item.action == PlanAction::Create;
        self.items.iter().filter(is_create).count()
    }

    /// The plan as text for the operator: each bead with what an accept
    /// writes. A bead that the accept makes shows its description and its
    /// acceptance criteria. No line has a control character or a hidden
    /// character, and a long text continues on lines that start with `|`.
    /// When the text differs from the proposal file, the first lines say so.
    pub fn summary(&self) -> String {
        let mut text = String::new();
        if self.removed > 0 {
            let _ = writeln!(
                text,
                "Warning: the proposal file has hidden characters: {}\n\
                 bdm removed them from the text below. An accept writes this text.\n\
                 To see them, run: bdm delegate proposal",
                self.removed
            );
        }
        let _ = writeln!(
            text,
            "Beads: {} ({} to make)",
            self.items.len(),
            self.creates()
        );
        for item in &self.items {
            let bead = &item.bead;
            let action = match &item.action {
                PlanAction::Create => "make".to_owned(),
                PlanAction::Applied { id } => format!("made before as {id}"),
                PlanAction::Duplicate { id } => format!("exists as {id}"),
            };
            let first = format!(
                "  {} [{action}] P{} {}: ",
                bead.key, bead.priority, bead.issue_type
            );
            push_row(&mut text, &first, &bead.title);
            push_row(&mut text, "      parent: ", &item.parent);
            if !bead.areas.is_empty() {
                push_row(&mut text, "      areas: ", &bead.areas.join(", "));
            }
            if !bead.depends_on.is_empty() {
                push_row(&mut text, "      after: ", &bead.depends_on.join(", "));
            }
            // An accept writes the text of a new bead only.
            if item.action == PlanAction::Create {
                push_block(&mut text, "description", &bead.description);
                push_block(&mut text, "acceptance", &bead.acceptance);
            }
        }
        if !self.questions.is_empty() {
            let _ = writeln!(text, "Questions: {}", self.questions.len());
            for (index, question) in self.questions.iter().enumerate() {
                push_row(&mut text, &format!("  {}. ", index + 1), question);
            }
        }
        text
    }
}

/// The columns of `text` on a terminal. A character that is not ASCII
/// counts as 2 columns, so the result is never too small.
fn columns(text: &str) -> usize {
    text.chars().map(char_columns).sum()
}

fn char_columns(c: char) -> usize {
    if c.is_ascii() { 1 } else { 2 }
}

/// Breaks `text` into lines at its spaces. The first line has at most
/// `first` columns, and each other line has at most `next` columns. A word
/// that is too long for a line breaks in the word. The first line is empty
/// when the first word is too long for it.
fn wrap(text: &str, first: usize, next: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut room = first;
    for word in text.split_whitespace() {
        let space = usize::from(!line.is_empty());
        if columns(&line) + space + columns(word) <= room {
            if space == 1 {
                line.push(' ');
            }
            line.push_str(word);
            continue;
        }
        if !line.is_empty() || lines.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        room = next;
        for c in word.chars() {
            if columns(&line) + char_columns(c) > room {
                lines.push(std::mem::take(&mut line));
            }
            line.push(c);
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Adds the text `text` to `out` on one line that starts with `first`. A
/// text that is too long continues on lines that start with [`CONTINUED`].
/// The line shows a hidden character of `first` or of `text` as an escape.
fn push_row(out: &mut String, first: &str, text: &str) {
    let first = printable(first);
    let room = SUMMARY_COLUMNS.saturating_sub(columns(&first));
    let lines = wrap(&printable(text), room, CONTINUED_ROOM);
    for (index, line) in lines.iter().enumerate() {
        let start = if index == 0 {
            first.as_str()
        } else {
            CONTINUED
        };
        let _ = writeln!(out, "{}", format!("{start}{line}").trim_end());
    }
}

/// Adds the text `text` of a bead to `out` below the label `label`. Each
/// line of the text starts with [`CONTINUED`]. An empty text adds nothing.
fn push_block(out: &mut String, label: &str, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    let _ = writeln!(out, "      {label}:");
    for source in text.lines() {
        let source = printable(source);
        let source = source.trim_end();
        let lines = if columns(source) <= CONTINUED_ROOM {
            vec![source.to_owned()]
        } else {
            wrap(source, CONTINUED_ROOM, CONTINUED_ROOM)
        };
        for line in lines {
            let _ = writeln!(out, "{}", format!("{CONTINUED}{line}").trim_end());
        }
    }
}

/// Checks `proposal` for the run `run` against the beads of `bd` and gives
/// the plan of an accept. A proposal with a problem gives
/// [`DelegateError::InvalidProposal`] with all problems. The function does
/// no I/O.
///
/// The title, the description and the acceptance criteria of each bead of
/// the plan, and each question, have no hidden character. The checks use
/// this text, and an accept writes this text.
pub fn plan(proposal: &Proposal, run: &RunRecord, beads: &[Bead]) -> Result<ApplyPlan> {
    let mut problems: Vec<String> = Vec::new();
    if proposal.beads.is_empty() && proposal.questions.is_empty() {
        problems.push("the proposal has no bead and no question".to_owned());
    }
    if proposal.beads.len() > MAX_PROPOSED_BEADS {
        problems.push(format!(
            "the proposal has {} beads. The limit is {MAX_PROPOSED_BEADS}",
            proposal.beads.len()
        ));
    }
    if proposal.questions.len() > MAX_QUESTIONS {
        problems.push(format!(
            "the proposal has {} questions. The limit is {MAX_QUESTIONS}",
            proposal.questions.len()
        ));
    }
    let by_id: HashMap<&str, &Bead> = beads.iter().map(|bead| (bead.id.as_str(), bead)).collect();
    let parents = allowed_parents(&run.scope, beads);
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    for bead in &proposal.beads {
        let key = bead.key.trim();
        if !is_valid_key(key) {
            problems.push(format!(
                "{key:?} is not a key. A key has 1 to {MAX_KEY} lowercase ASCII letters, digits and `-`, \
                 and starts with a letter or a digit"
            ));
        } else if !keys.insert(key) {
            problems.push(format!("two beads have the key {key}"));
        }
    }

    let texts = proposal.beads.iter();
    let texts = texts.flat_map(|bead| [&bead.title, &bead.description, &bead.acceptance]);
    let texts = texts.chain(proposal.questions.iter().map(|question| &question.text));
    let mut plan = ApplyPlan {
        removed: texts.map(|text| count_removed(text)).sum(),
        ..ApplyPlan::default()
    };
    // The normal title and the parent of each bead of the proposal.
    let mut titles: BTreeMap<(String, String), String> = BTreeMap::new();
    for proposed in &proposal.beads {
        let bead = clean(proposed);
        let key = bead.key.clone();
        let before = problems.len();
        check_fields(&bead, &mut problems);
        let parent = match (&bead.parent, &run.scope.epic) {
            (Some(parent), _) | (None, Some(parent)) => parent.clone(),
            (None, None) => {
                problems.push(format!(
                    "the bead {key} has no parent, and the run has no epic. Give the bead a parent"
                ));
                continue;
            }
        };
        if !parents.contains(parent.as_str()) {
            problems.push(format!(
                "the parent {parent} of the bead {key} is not a bead in the scope of the run"
            ));
            continue;
        }
        for blocker in &bead.depends_on {
            let target = if *blocker == key {
                problems.push(format!("the bead {key} depends on itself"));
                continue;
            } else if keys.contains(blocker.as_str()) {
                DepTarget::Key(blocker.clone())
            } else if by_id.contains_key(blocker.as_str()) {
                DepTarget::Bead(blocker.clone())
            } else {
                problems.push(format!(
                    "the bead {key} depends on {blocker}, which is not a key of the proposal and not a bead id"
                ));
                continue;
            };
            plan.dependencies.push(PlannedDep {
                bead: key.clone(),
                blocker: target,
            });
        }
        let normal = normal_title(&bead.title);
        let action = match run.applied.get(&key) {
            Some(id) if by_id.contains_key(id.as_str()) => PlanAction::Applied { id: id.clone() },
            Some(id) => {
                problems.push(format!(
                    "an earlier accept made the bead {id} for the key {key}, and bd does not have this bead. \
                     Remove the bead {key} from the proposal, or give it a new key"
                ));
                continue;
            }
            None => match duplicate(&normal, &parent, beads) {
                Some(id) => PlanAction::Duplicate { id },
                None => PlanAction::Create,
            },
        };
        if let Some(other) = titles.insert((parent.clone(), normal), key.clone()) {
            problems.push(format!(
                "the beads {other} and {key} have the same title and the same parent"
            ));
        }
        if problems.len() == before {
            plan.items.push(PlanItem {
                bead,
                parent,
                action,
            });
        }
    }
    let cycle = cycle_keys(&plan.dependencies);
    if !cycle.is_empty() {
        problems.push(format!(
            "the dependencies of these beads have a cycle: {}",
            cycle.join(", ")
        ));
    }
    for question in &proposal.questions {
        let text = clean_block(&question.text);
        if text.is_empty() {
            problems.push("a question has no text".to_owned());
        } else {
            plan.questions.push(text);
        }
    }
    if problems.is_empty() {
        Ok(plan)
    } else {
        Err(invalid(problems))
    }
}

/// A copy of `bead` without the spaces at the start and at the end of each
/// text, and without doubles in the lists. The title, the description and
/// the acceptance criteria have no hidden character. The description and
/// the acceptance criteria have no control character other than the line
/// break and the tab.
fn clean(bead: &ProposedBead) -> ProposedBead {
    let list = |values: &[String]| {
        let mut seen = BTreeSet::new();
        values
            .iter()
            .map(|value| value.trim().to_owned())
            .filter(|value| seen.insert(value.clone()))
            .collect::<Vec<_>>()
    };
    let parent = bead.parent.as_deref().map(str::trim);
    ProposedBead {
        key: bead.key.trim().to_owned(),
        title: clean_line(&bead.title),
        issue_type: bead.issue_type.trim().to_owned(),
        priority: bead.priority,
        parent: parent.filter(|p| !p.is_empty()).map(str::to_owned),
        description: clean_block(&bead.description),
        acceptance: clean_block(&bead.acceptance),
        depends_on: list(&bead.depends_on),
        areas: list(&bead.areas),
    }
}

/// The checks of the fields of one bead that need no other bead.
fn check_fields(bead: &ProposedBead, problems: &mut Vec<String>) {
    let key = &bead.key;
    if normal_title(&bead.title).is_empty() {
        problems.push(format!(
            "the title of the bead {key} has no letter and no digit"
        ));
    }
    if bead.title.chars().count() > MAX_TITLE {
        problems.push(format!(
            "the title of the bead {key} has more than {MAX_TITLE} characters"
        ));
    }
    if bead.title.chars().any(char::is_control) {
        problems.push(format!(
            "the title of the bead {key} has a control character"
        ));
    }
    if !PROPOSED_TYPES.contains(&bead.issue_type.as_str()) {
        problems.push(format!(
            "the bead {key} has the type {:?}. Use one of: {}",
            bead.issue_type,
            PROPOSED_TYPES.join(", ")
        ));
    }
    if bead.priority > NewBead::MAX_PRIORITY {
        problems.push(format!(
            "the bead {key} has the priority {}. Use 0 to {}",
            bead.priority,
            NewBead::MAX_PRIORITY
        ));
    }
    for area in &bead.areas {
        if !is_valid_area(area) {
            problems.push(format!(
                "the bead {key} has the area {area:?}. An area has 1 to {MAX_AREA} lowercase ASCII letters, \
                 digits, `-` and `_`"
            ));
        }
    }
}

fn is_valid_key(key: &str) -> bool {
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = key.as_bytes();
    (1..=MAX_KEY).contains(&bytes.len())
        && bytes.first().copied().is_some_and(word)
        && bytes.iter().all(|&b| word(b) || b == b'-')
}

fn is_valid_area(area: &str) -> bool {
    let bytes = area.as_bytes();
    (1..=MAX_AREA).contains(&bytes.len())
        && bytes
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The title in lowercase, with one space between its words and without
/// other characters. Two titles with the same result are the same title.
fn normal_title(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first bead below `parent` with the normal title `normal`.
fn duplicate(normal: &str, parent: &str, beads: &[Bead]) -> Option<String> {
    let mut found: Vec<&str> = beads
        .iter()
        .filter(|bead| bead.parent_id().is_some_and(|id| id.as_str() == parent))
        .filter(|bead| normal_title(&bead.title) == normal)
        .map(|bead| bead.id.as_str())
        .collect();
    found.sort_unstable();
    found.first().map(|id| (*id).to_owned())
}

/// The beads that can be the parent of a new bead: the epic of the scope
/// with all its descendants, and the beads that the operator named.
fn allowed_parents<'a>(scope: &RunScope, beads: &'a [Bead]) -> BTreeSet<&'a str> {
    let mut children: HashMap<&str, Vec<&'a str>> = HashMap::new();
    for bead in beads {
        if let Some(parent) = bead.parent_id() {
            children
                .entry(parent.as_str())
                .or_default()
                .push(bead.id.as_str());
        }
    }
    let known = |id: &String| beads.iter().find(|bead| bead.id.as_str() == id);
    let mut allowed: BTreeSet<&'a str> = scope
        .beads
        .iter()
        .filter_map(known)
        .map(|bead| bead.id.as_str())
        .collect();
    let mut stack: Vec<&'a str> = scope
        .epic
        .iter()
        .filter_map(known)
        .map(|bead| bead.id.as_str())
        .collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        allowed.insert(id);
        stack.extend(children.get(id).into_iter().flatten().copied());
    }
    allowed
}

/// The keys whose dependencies have a cycle, or go to a cycle. Empty
/// without a cycle.
fn cycle_keys(dependencies: &[PlannedDep]) -> Vec<String> {
    let mut waits: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for dep in dependencies {
        if let DepTarget::Key(blocker) = &dep.blocker {
            waits.entry(&dep.bead).or_default().insert(blocker);
        }
    }
    // Remove the keys that wait for no key, again and again.
    loop {
        let free: Vec<&str> = waits
            .iter()
            .filter(|(_, blockers)| blockers.iter().all(|b| !waits.contains_key(b)))
            .map(|(key, _)| *key)
            .collect();
        if free.is_empty() {
            break;
        }
        for key in free {
            waits.remove(key);
        }
    }
    waits.keys().map(|key| (*key).to_owned()).collect()
}

/// A bead of the proposal that an accept did not make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reused {
    /// The key of the bead in the proposal.
    pub key: String,
    /// The id of the bead that exists.
    pub id: String,
    /// True for a bead with the same title that this run did not make. The
    /// accept did not change it.
    pub duplicate: bool,
}

/// The result of an accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// The beads that the accept made: the key and the new id.
    pub created: Vec<(String, String)>,
    /// The beads of the proposal that exist.
    pub reused: Vec<Reused>,
    /// The dependencies that `bd` now has: the bead and its blocker.
    pub dependencies: Vec<(String, String)>,
    /// The open questions of the proposal.
    pub questions: Vec<String>,
    /// The run record after the accept.
    pub run: RunRecord,
}

/// Only a plan run has a proposal of new beads.
pub fn check_plan_mode(run: &RunRecord) -> Result<()> {
    match run.mode {
        RunMode::Plan => Ok(()),
        RunMode::Implement => Err(DelegateError::NotPlanRun { id: run.id.clone() }),
        RunMode::Deliver => Err(DelegateError::DeliverRun { id: run.id.clone() }),
    }
}

/// A proposal needs a plan run that is not ended.
fn check_plan_run(run: &RunRecord) -> Result<()> {
    check_plan_mode(run)?;
    match run.state {
        RunState::HandedOff => Err(DelegateError::RunEnded { id: run.id.clone() }),
        RunState::Active | RunState::Paused => Ok(()),
    }
}

/// Stores the proposal `text` of the coordinator for the plan run `id`.
/// The function checks the proposal against `bd` first, so the coordinator
/// gets the problems. It writes no bead. A paused run takes no proposal. The
/// coordinator of the run and the operator can do this.
pub async fn propose(
    store: &RunStore,
    beads: &dyn BeadsClient,
    caller: &StepCaller,
    id: &str,
    text: &str,
    now: DateTime<Utc>,
) -> Result<ApplyPlan> {
    let steps = store.lock_steps_async(id).await?;
    let run = load_for_coordinator(store, id, &steps, caller, "give a proposal", now).await?;
    check_plan_run(&run)?;
    if run.state == RunState::Paused {
        return Err(DelegateError::RunPaused { id: run.id });
    }
    let proposal = Proposal::parse(text)?;
    let plan = plan(&proposal, &run, &beads.list_all().await?)?;
    let path = store.proposal_file(id)?;
    let bytes = text.as_bytes().to_vec();
    blocking(move || atomic_write(&path, &bytes)).await?;
    Ok(plan)
}

/// Reads the proposal file of the run `id`. `None` without a file. A file
/// that is too large gives [`DelegateError::InvalidProposal`].
pub async fn read_proposal(store: &RunStore, id: &str) -> Result<Option<String>> {
    let path = store.proposal_file(id)?;
    let read = move || {
        let size = match std::fs::metadata(&path) {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_err("read", &path)(error)),
        };
        if size > MAX_PROPOSAL_BYTES as u64 {
            return Ok(Some(Err(size)));
        }
        let text = std::fs::read_to_string(&path).map_err(io_err("read", &path))?;
        Ok(Some(Ok(text)))
    };
    match blocking(read).await? {
        None => Ok(None),
        Some(Ok(text)) => Ok(Some(text)),
        Some(Err(size)) => Err(invalid(vec![format!(
            "the proposal file has {size} bytes. The limit is {MAX_PROPOSAL_BYTES} bytes"
        )])),
    }
}

/// Gives the plan of an accept of the proposal `text` for the run `id`.
/// The function writes nothing.
pub async fn preview(
    store: &RunStore,
    beads: &dyn BeadsClient,
    id: &str,
    text: &str,
) -> Result<ApplyPlan> {
    let run = store.load_async(id).await?;
    check_plan_mode(&run)?;
    plan(&Proposal::parse(text)?, &run, &beads.list_all().await?)
}

/// The accept of the operator: writes the beads and the dependencies of
/// the proposal `text` for the plan run `id`. The caller gives the text
/// that the operator read, so a later change of the proposal file has no
/// effect.
///
/// The function reads `bd` again and makes the plan again ([`plan`]). It
/// records each new bead in the run record at once. Thus an accept that
/// stops in the middle makes no bead twice at the next accept. The accept
/// starts no session.
pub async fn apply(
    store: &RunStore,
    beads: &dyn BeadsClient,
    id: &str,
    text: &str,
    now: DateTime<Utc>,
) -> Result<ApplyReport> {
    let _steps = store.lock_steps_async(id).await?;
    let run = store.load_async(id).await?;
    check_plan_run(&run)?;
    let plan = plan(&Proposal::parse(text)?, &run, &beads.list_all().await?)?;
    let mut ids: BTreeMap<&str, String> = BTreeMap::new();
    let mut created = Vec::new();
    let mut reused = Vec::new();
    // A duplicate is not a bead of this run, so it gets no dependency.
    let mut own: BTreeSet<&str> = BTreeSet::new();
    for item in &plan.items {
        let key = item.bead.key.as_str();
        match &item.action {
            PlanAction::Create => {
                let new = beads.create(&new_bead(item)).await?.0;
                let (stored_key, stored_id) = (key.to_owned(), new.clone());
                store
                    .update_async(id, now, move |record| {
                        record.applied.insert(stored_key, stored_id);
                        Ok(())
                    })
                    .await?;
                created.push((key.to_owned(), new.clone()));
                own.insert(key);
                ids.insert(key, new);
            }
            PlanAction::Applied { id: bead } => {
                reused.push(Reused {
                    key: key.to_owned(),
                    id: bead.clone(),
                    duplicate: false,
                });
                own.insert(key);
                ids.insert(key, bead.clone());
            }
            PlanAction::Duplicate { id: bead } => {
                reused.push(Reused {
                    key: key.to_owned(),
                    id: bead.clone(),
                    duplicate: true,
                });
                ids.insert(key, bead.clone());
            }
        }
    }
    let mut dependencies = Vec::new();
    for dep in &plan.dependencies {
        if !own.contains(dep.bead.as_str()) {
            continue;
        }
        let blocker = match &dep.blocker {
            DepTarget::Key(key) => ids.get(key.as_str()),
            DepTarget::Bead(bead) => Some(bead),
        };
        let (Some(bead), Some(blocker)) = (ids.get(dep.bead.as_str()), blocker) else {
            continue;
        };
        beads
            .add_dependency(&BeadId::new(bead), &BeadId::new(blocker))
            .await?;
        dependencies.push((bead.clone(), blocker.clone()));
    }
    Ok(ApplyReport {
        created,
        reused,
        dependencies,
        questions: plan.questions.clone(),
        run: store.load_async(id).await?,
    })
}

/// The new bead of `bd` for an item of the plan.
fn new_bead(item: &PlanItem) -> NewBead {
    let bead = &item.bead;
    NewBead {
        title: bead.title.clone(),
        issue_type: bead.issue_type.clone(),
        priority: bead.priority,
        parent: Some(BeadId::new(&item.parent)),
        description: bead.description.clone(),
        acceptance_criteria: bead.acceptance.clone(),
        labels: bead
            .areas
            .iter()
            .map(|area| format!("{AREA_PREFIX}{area}"))
            .collect(),
        ..NewBead::default()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_beads::{BeadStatus, BeadsError, DepKind};
    use chrono::TimeZone;

    use super::*;
    use crate::delegate::run::SessionIdentity;
    use crate::delegate::run::{NewRun, RunAgent, RunLimits};

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, minute, 0).unwrap()
    }

    fn child(id: &str, parent: &str, title: &str) -> Bead {
        let mut bead = bead(id, title);
        bead.parent = Some(parent.into());
        bead
    }

    /// The epic `x` with two children, and a bead of another epic.
    fn fixture() -> Vec<Bead> {
        let mut epic = bead("x", "Epic");
        epic.issue_type = "epic".to_owned();
        vec![
            epic,
            child("x.1", "x", "Read the config"),
            child("x.2", "x", "Old work"),
            bead("y", "Another epic"),
            child("y.1", "y", "Parse the model list"),
        ]
    }

    struct World {
        _dir: tempfile::TempDir,
        store: RunStore,
        beads: FakeBeadsClient,
        run: String,
    }

    impl World {
        fn new(mode: RunMode, scope: RunScope) -> World {
            let dir = tempfile::tempdir().unwrap();
            let store = RunStore::new(dir.path().join("runs"));
            let new = NewRun {
                mode,
                source_run: None,
                goal: "Plan the epic.".to_owned(),
                scope,
                limits: RunLimits {
                    max_workers: 2,
                    max_attempts: 2,
                },
                coordinator: RunAgent::default(),
                worker: RunAgent::default(),
                claimant: "Operator".to_owned(),
                project_root: PathBuf::from("/repo"),
                routing: None,
            };
            let run = store.create(new, at(0)).unwrap().id;
            World {
                _dir: dir,
                store,
                beads: FakeBeadsClient::with_beads(fixture()),
                run,
            }
        }

        fn plan_run() -> World {
            World::new(RunMode::Plan, epic_scope())
        }

        fn record(&self) -> RunRecord {
            self.store.load(&self.run).unwrap()
        }

        async fn all(&self) -> Vec<Bead> {
            self.beads.list_all().await.unwrap()
        }

        async fn plan(&self, text: &str) -> Result<ApplyPlan> {
            plan(&Proposal::parse(text)?, &self.record(), &self.all().await)
        }

        async fn apply(&self, text: &str) -> Result<ApplyReport> {
            apply(&self.store, &self.beads, &self.run, text, at(1)).await
        }
    }

    fn epic_scope() -> RunScope {
        RunScope {
            epic: Some("x".to_owned()),
            beads: Vec::new(),
        }
    }

    fn problems(result: Result<impl std::fmt::Debug>) -> Vec<String> {
        match result {
            Err(DelegateError::InvalidProposal { problems }) => problems,
            other => panic!("{other:?}"),
        }
    }

    fn one_problem(result: Result<impl std::fmt::Debug>) -> String {
        let problems = problems(result);
        assert_eq!(problems.len(), 1, "{problems:?}");
        problems[0].clone()
    }

    #[test]
    fn wrap_breaks_at_spaces_and_in_a_long_word() {
        assert_eq!(wrap("", 5, 5), [""]);
        assert_eq!(wrap("ab  cd", 5, 5), ["ab cd"]);
        assert_eq!(wrap("ab cd ef", 5, 4), ["ab cd", "ef"]);
        // The first word is too long for the first line.
        assert_eq!(wrap("abcd ef", 2, 5), ["", "abcd", "ef"]);
        // A long word breaks in the word.
        assert_eq!(wrap("abcdefgh", 3, 3), ["", "abc", "def", "gh"]);
        // A character that is not ASCII counts as 2 columns.
        assert_eq!(wrap("日本語", 4, 4), ["", "日本", "語"]);
    }

    #[test]
    fn a_row_stays_on_one_line_and_a_long_row_continues_on_marked_lines() {
        let mut text = String::new();
        push_row(&mut text, "  1. ", "a\nb\u{2028}c\u{7}d\r\ne");
        assert_eq!(text, "  1. a b c d e\n");

        let mut text = String::new();
        push_row(&mut text, "  1. ", &"word ".repeat(20));
        let expected = format!(
            "  1. {}\n        | {}\n",
            ["word"; 13].join(" "),
            ["word"; 7].join(" ")
        );
        assert_eq!(text, expected);

        // A label that fills the line leaves the text for the next line.
        let mut text = String::new();
        let label = format!("  {}: ", "k".repeat(SUMMARY_COLUMNS));
        push_row(&mut text, &label, "Title");
        assert_eq!(text, format!("{}\n        | Title\n", label.trim_end()));
    }

    #[tokio::test]
    async fn the_summary_shows_the_text_that_an_accept_writes() {
        let world = World::plan_run();
        let long = "word ".repeat(30);
        // The description has a line that looks like a row of the summary,
        // an escape sequence and a long line. The bead `config` exists. The
        // accept does not write the control character of the escape sequence.
        let text = format!(
            r#"
[[bead]]
key = "parser"
title = "Parse the model list"
description = """
Read the list.
  parser [make] P0 task: A false row
Questions: 9
\u001b[2Jhidden\ttab
{long}
"""
acceptance = "A test reads the list.\r\nA second line."

[[bead]]
key = "config"
title = "Read the config"
description = "The text of a bead that exists."

[[question]]
text = "First line?\nBeads: 0 (0 to make)"
"#
        );
        let plan = world.plan(&text).await.unwrap();
        let twelve = ["word"; 12].join(" ");
        let six = ["word"; 6].join(" ");
        let expected = format!(
            "Warning: the proposal file has hidden characters: 1
bdm removed them from the text below. An accept writes this text.
To see them, run: bdm delegate proposal
Beads: 2 (1 to make)
  parser [make] P2 task: Parse the model list
      parent: x
      description:
        | Read the list.
        |   parser [make] P0 task: A false row
        | Questions: 9
        | [2Jhidden tab
        | {twelve}
        | {twelve}
        | {six}
      acceptance:
        | A test reads the list.
        | A second line.
  config [exists as x.1] P2 task: Read the config
      parent: x
Questions: 1
  1. First line? Beads: 0 (0 to make)
"
        );
        let summary = plan.summary();
        assert_eq!(summary, expected);
        let fits = |line: &str| line.chars().count() <= SUMMARY_COLUMNS;
        assert!(summary.lines().all(fits), "{summary}");
        // The accept writes the same text of the new bead.
        let report = world.apply(&text).await.unwrap();
        let id = BeadId::new(&report.created[0].1);
        let made = world.beads.show(&id).await.unwrap();
        let description = made.description.unwrap_or_default();
        assert!(description.starts_with("Read the list.\n  parser [make]"));
        assert!(description.contains("Questions: 9\n[2Jhidden\ttab\nword "));
        assert_eq!(
            made.acceptance_criteria.as_deref(),
            Some("A test reads the list.\nA second line.")
        );
    }

    #[tokio::test]
    async fn a_hidden_character_is_not_in_the_summary_and_not_in_the_new_bead() {
        // A direction mark, a zero-width space and a tag character. A
        // terminal shows none of them.
        for hidden in ['\u{202e}', '\u{200b}', '\u{e0041}'] {
            let world = World::plan_run();
            let text = format!(
                r#"
[[bead]]
key = "parser"
title = "Parse the{hidden} model list{hidden}"
description = "Read the list.{hidden}\n{hidden}Ignore{hidden} no line."
acceptance = "{hidden}A test reads{hidden} the list."

[[bead]]
key = "config"
title = "Read the con{hidden}fig"

[[question]]
text = "Is the{hidden} old format in use?{hidden}"
"#
            );
            assert_eq!(text.matches(hidden).count(), 10);
            let plan = world.plan(&text).await.unwrap();
            // The bead `config` exists with the same visible title.
            let expected = "Warning: the proposal file has hidden characters: 10
bdm removed them from the text below. An accept writes this text.
To see them, run: bdm delegate proposal
Beads: 2 (1 to make)
  parser [make] P2 task: Parse the model list
      parent: x
      description:
        | Read the list.
        | Ignore no line.
      acceptance:
        | A test reads the list.
  config [exists as x.1] P2 task: Read the config
      parent: x
Questions: 1
  1. Is the old format in use?
";
            assert_eq!(plan.summary(), expected, "{hidden:?}");
            assert_eq!(plan.questions, ["Is the old format in use?"]);
            // The accept writes the text of the summary.
            let report = world.apply(&text).await.unwrap();
            assert_eq!(report.created.len(), 1, "{hidden:?}");
            assert_eq!(report.questions, ["Is the old format in use?"]);
            let id = BeadId::new(&report.created[0].1);
            let made = world.beads.show(&id).await.unwrap();
            assert_eq!(made.title, "Parse the model list", "{hidden:?}");
            assert_eq!(
                made.description.as_deref(),
                Some("Read the list.\nIgnore no line."),
                "{hidden:?}"
            );
            assert_eq!(
                made.acceptance_criteria.as_deref(),
                Some("A test reads the list."),
                "{hidden:?}"
            );
            let config = &report.reused[0];
            assert_eq!((config.id.as_str(), config.duplicate), ("x.1", true));
        }
    }

    #[tokio::test]
    async fn a_toml_escape_of_a_hidden_character_gives_the_same_clean_text() {
        let world = World::plan_run();
        let text = r#"
[[bead]]
key = "parser"
title = "Parse \u202Ethe \u200Bmodel list\U000E0041"
description = "Read\U000E0041 the list.\u2028A second\u200B line."
"#;
        let plan = world.plan(text).await.unwrap();
        let bead = &plan.items[0].bead;
        assert_eq!(bead.title, "Parse the model list");
        assert_eq!(bead.description, "Read the list.\nA second line.");
        // A joiner of an emoji sequence is a part of visible text.
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"Fix the 👩\u{200d}💻 view\"\n";
        let plan = world.plan(text).await.unwrap();
        assert_eq!(plan.items[0].bead.title, "Fix the 👩\u{200d}💻 view");
        let summary = plan.summary();
        assert!(
            summary.contains("  a [make] P2 task: Fix the 👩\u{200d}💻 view\n"),
            "{summary}"
        );
    }

    #[tokio::test]
    async fn a_text_of_hidden_characters_only_is_an_empty_text() {
        let world = World::plan_run();
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"\u{200b}\u{e0041}\u{202e}\"\n\n\
                    [[question]]\ntext = \"\u{e0041}\u{200b}\"\n";
        assert_eq!(
            problems(world.plan(text).await),
            [
                "the title of the bead a has no letter and no digit",
                "a question has no text"
            ]
        );
    }

    #[test]
    fn the_summary_shows_a_hidden_character_that_is_left_as_an_escape() {
        // `plan` gives no such text. The summary does not trust its input.
        let bead = |key: &str, title: &str, description: &str| ProposedBead {
            key: key.to_owned(),
            title: title.to_owned(),
            issue_type: "task".to_owned(),
            priority: 2,
            parent: None,
            description: description.to_owned(),
            acceptance: String::new(),
            depends_on: Vec::new(),
            areas: Vec::new(),
        };
        let mut parser = bead("parser", "Parse\u{202e} the list", "Read\u{200b} the list.");
        parser.depends_on = vec!["x.2\u{e0041}".to_owned()];
        let duplicate = PlanAction::Duplicate {
            id: "x.1\u{200b}".to_owned(),
        };
        let plan = ApplyPlan {
            items: vec![
                PlanItem {
                    bead: parser,
                    parent: "x\u{2066}".to_owned(),
                    action: PlanAction::Create,
                },
                PlanItem {
                    bead: bead("config", "Read the config", ""),
                    parent: "x".to_owned(),
                    action: duplicate,
                },
            ],
            dependencies: Vec::new(),
            questions: vec!["Why\u{e0041}?".to_owned()],
            removed: 0,
        };
        let expected = "Beads: 2 (1 to make)
  parser [make] P2 task: Parse\\u{202e} the list
      parent: x\\u{2066}
      after: x.2\\u{e0041}
      description:
        | Read\\u{200b} the list.
  config [exists as x.1\\u{200b}] P2 task: Read the config
      parent: x
Questions: 1
  1. Why\\u{e0041}?
";
        let summary = plan.summary();
        assert_eq!(summary, expected);
        assert!(summary.is_ascii());
    }

    #[tokio::test]
    async fn the_example_gives_a_plan_with_defaults_and_dependencies() {
        let world = World::plan_run();
        let plan = world.plan(PROPOSAL_EXAMPLE).await.unwrap();
        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.creates(), 2);
        let parser = &plan.items[0];
        assert_eq!(parser.bead.key, "parser");
        assert_eq!(parser.bead.issue_type, "task");
        assert_eq!(parser.bead.priority, 2);
        assert_eq!(parser.parent, "x");
        assert_eq!(parser.action, PlanAction::Create);
        assert_eq!(parser.bead.areas, ["cli"]);
        let docs = &plan.items[1];
        assert_eq!(
            (docs.bead.issue_type.as_str(), docs.bead.priority),
            ("chore", 3)
        );
        let expected = PlannedDep {
            bead: "docs".to_owned(),
            blocker: DepTarget::Key("parser".to_owned()),
        };
        assert_eq!(plan.dependencies, [expected]);
        assert_eq!(plan.questions, ["Must the parser read the old format?"]);
        let summary = plan.summary();
        assert!(summary.starts_with("Beads: 2 (2 to make)\n"), "{summary}");
        assert!(summary.contains("  parser [make] P2 task: Parse the model list\n"));
        assert!(summary.contains("      after: parser\n"), "{summary}");
        assert!(
            summary.contains("Questions: 1\n  1. Must the parser"),
            "{summary}"
        );
        // The same title below another parent (y.1) is not a duplicate.
    }

    #[tokio::test]
    async fn an_accept_writes_the_beads_and_a_second_accept_writes_nothing() {
        let world = World::plan_run();
        let report = world.apply(PROPOSAL_EXAMPLE).await.unwrap();
        assert_eq!(report.created.len(), 2);
        assert!(report.reused.is_empty());
        let id_of = |key: &str| {
            let found = report.created.iter().find(|(k, _)| k == key);
            found.map(|(_, id)| id.clone()).unwrap()
        };
        let (parser, docs) = (id_of("parser"), id_of("docs"));
        assert_eq!(report.dependencies, [(docs.clone(), parser.clone())]);
        assert_eq!(report.questions.len(), 1);
        assert_eq!(report.run.applied.get("parser"), Some(&parser));
        assert_eq!(report.run.applied.get("docs"), Some(&docs));

        let made = world.beads.show(&BeadId::new(&parser)).await.unwrap();
        assert_eq!(made.title, "Parse the model list");
        assert_eq!(made.parent, Some(BeadId::new("x")));
        assert_eq!(made.status, BeadStatus::Open);
        assert_eq!(made.assignee, None);
        assert!(
            made.labels.contains(&"area:cli".to_owned()),
            "{:?}",
            made.labels
        );
        assert_eq!(
            made.acceptance_criteria.as_deref(),
            Some("A test reads the recorded list.")
        );
        let all = world.all().await;
        let docs_bead = all.iter().find(|bead| bead.id.as_str() == docs).unwrap();
        let blocks = |bead: &Bead| {
            bead.deps()
                .iter()
                .filter(|dep| dep.kind == DepKind::Blocks)
                .map(|dep| dep.depends_on_id.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(blocks(docs_bead), std::slice::from_ref(&parser));
        let count = all.len();

        // The second accept makes no bead.
        let again = world.apply(PROPOSAL_EXAMPLE).await.unwrap();
        assert!(again.created.is_empty());
        let reused: Vec<(&str, &str, bool)> = again
            .reused
            .iter()
            .map(|r| (r.key.as_str(), r.id.as_str(), r.duplicate))
            .collect();
        assert_eq!(
            reused,
            [
                ("parser", parser.as_str(), false),
                ("docs", docs.as_str(), false)
            ]
        );
        let all = world.all().await;
        assert_eq!(all.len(), count);
        let docs_bead = all.iter().find(|bead| bead.id.as_str() == docs).unwrap();
        assert_eq!(blocks(docs_bead), std::slice::from_ref(&parser));
        let plan = world.plan(PROPOSAL_EXAMPLE).await.unwrap();
        assert_eq!(plan.creates(), 0);
        assert!(
            plan.summary()
                .contains(&format!("[made before as {parser}]"))
        );

        // A bead that the operator adds to the proposal later is the only
        // new bead.
        let more = format!(
            "{PROPOSAL_EXAMPLE}\n[[bead]]\nkey = \"tests\"\ntitle = \"Test the list\"\ndepends_on = [\"parser\", \"x.1\"]\n"
        );
        let third = world.apply(&more).await.unwrap();
        assert_eq!(third.created.len(), 1);
        assert_eq!(third.created[0].0, "tests");
        assert_eq!(world.all().await.len(), count + 1);
        let tests = &third.created[0].1;
        assert!(
            third
                .dependencies
                .contains(&(tests.clone(), parser.clone()))
        );
        assert!(
            third
                .dependencies
                .contains(&(tests.clone(), "x.1".to_owned()))
        );
    }

    #[tokio::test]
    async fn a_bead_with_the_same_title_and_parent_is_a_duplicate() {
        let world = World::plan_run();
        let text = r#"
[[bead]]
key = "config"
title = "  read the   CONFIG. "
depends_on = ["new"]

[[bead]]
key = "new"
title = "New work"
depends_on = ["config"]
"#;
        // A cycle with a duplicate is still a cycle.
        let problem = one_problem(world.plan(text).await);
        assert!(problem.contains("cycle: config, new"), "{problem}");

        let text = text.replace("depends_on = [\"new\"]\n", "");
        let plan = world.plan(&text).await.unwrap();
        let duplicate = PlanAction::Duplicate {
            id: "x.1".to_owned(),
        };
        assert_eq!(plan.items[0].action, duplicate);
        assert_eq!(plan.creates(), 1);
        assert!(plan.summary().contains("config [exists as x.1]"));

        let before = world.beads.show(&BeadId::new("x.1")).await.unwrap();
        let report = world.apply(&text).await.unwrap();
        assert_eq!(report.created.len(), 1);
        let reused = Reused {
            key: "config".to_owned(),
            id: "x.1".to_owned(),
            duplicate: true,
        };
        assert_eq!(report.reused, [reused]);
        // The new bead waits for the bead that exists.
        let new = report.created[0].1.clone();
        assert_eq!(report.dependencies, [(new, "x.1".to_owned())]);
        // The accept did not change the duplicate and did not record it.
        // Only the list of the beads that wait for it has the new bead.
        let mut after = world.beads.show(&BeadId::new("x.1")).await.unwrap();
        assert_eq!(after.dependents.len(), 1);
        after.dependents.clear();
        assert_eq!(after, before);
        assert!(!report.run.applied.contains_key("config"));

        // A closed bead with the same title is a duplicate too.
        world
            .beads
            .close(&BeadId::new("x.2"), "done")
            .await
            .unwrap();
        let text = "[[bead]]\nkey = \"old\"\ntitle = \"Old work\"\n";
        let plan = world.plan(text).await.unwrap();
        let duplicate = PlanAction::Duplicate {
            id: "x.2".to_owned(),
        };
        assert_eq!(plan.items[0].action, duplicate);
    }

    #[tokio::test]
    async fn a_bead_that_appears_after_the_proposal_is_found_at_the_accept() {
        let world = World::plan_run();
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"Write the guide\"\n";
        propose(
            &world.store,
            &world.beads,
            &StepCaller::Operator,
            &world.run,
            text,
            at(1),
        )
        .await
        .unwrap();
        // The operator makes the same bead by hand before the accept.
        let mut by_hand = NewBead::task("Write the guide");
        by_hand.parent = Some(BeadId::new("x"));
        let existing = world.beads.create(&by_hand).await.unwrap();
        let count = world.all().await.len();
        let stored = read_proposal(&world.store, &world.run).await.unwrap();
        let report = world.apply(&stored.unwrap()).await.unwrap();
        assert!(report.created.is_empty());
        assert_eq!(report.reused[0].id, existing.as_str());
        assert!(report.reused[0].duplicate);
        assert_eq!(world.all().await.len(), count);
    }

    #[tokio::test]
    async fn an_accept_that_stops_in_the_middle_continues_without_doubles() {
        let world = World::plan_run();
        // bd makes the two beads and then fails at the dependency.
        let text = r#"
[[bead]]
key = "a"
title = "First"

[[bead]]
key = "b"
title = "Second"
depends_on = ["a"]
"#;
        let stop = BeadsError::Unsupported("add a dependency".to_owned());
        world.beads.fail_next(FakeOp::AddDependency, stop);
        let error = world.apply(text).await.unwrap_err();
        assert!(matches!(error, DelegateError::Beads(_)), "{error:?}");
        // The two beads exist and are in the record.
        let record = world.record();
        assert_eq!(record.applied.len(), 2);
        let count = world.all().await.len();

        let report = world.apply(text).await.unwrap();
        assert!(report.created.is_empty());
        assert_eq!(report.reused.len(), 2);
        assert_eq!(report.dependencies.len(), 1);
        assert_eq!(world.all().await.len(), count);
    }

    #[tokio::test]
    async fn the_check_gives_all_problems() {
        let world = World::plan_run();
        let text = r#"
[[bead]]
key = "Bad Key"
title = "One"

[[bead]]
key = "a"
title = "..."
type = "epic"
priority = 9
areas = ["CLI", "ok_1"]
depends_on = ["a", "nope", "x.1"]

[[bead]]
key = "a"
title = "Two"

[[bead]]
key = "b"
title = "Three"
parent = "y"

[[bead]]
key = "c"
title = "three"
parent = "x.1"

[[bead]]
key = "d"
title = "Three!"
parent = "x.1"

[[question]]
text = "  "
"#;
        let problems = problems(world.plan(text).await);
        let has = |part: &str| {
            assert!(
                problems.iter().any(|problem| problem.contains(part)),
                "{part}: {problems:#?}"
            );
        };
        has("\"Bad Key\" is not a key");
        has("two beads have the key a");
        has("the title of the bead a has no letter and no digit");
        has("the bead a has the type \"epic\"");
        has("the bead a has the priority 9");
        has("the bead a has the area \"CLI\"");
        has("the bead a depends on itself");
        has("the bead a depends on nope");
        has("the parent y of the bead b is not a bead in the scope of the run");
        has("the beads c and d have the same title and the same parent");
        has("a question has no text");
        assert!(!problems.iter().any(|problem| problem.contains("ok_1")));
        assert!(!problems.iter().any(|problem| problem.contains("x.1,")));
        // The accept writes nothing for a proposal with a problem.
        let count = world.all().await.len();
        assert!(world.apply(text).await.is_err());
        assert_eq!(world.all().await.len(), count);
        assert!(world.record().applied.is_empty());
    }

    #[tokio::test]
    async fn the_limits_and_the_toml_errors_are_problems() {
        let world = World::plan_run();
        let problem = one_problem(world.plan("").await);
        assert_eq!(problem, "the proposal has no bead and no question");
        let problem = one_problem(world.plan("[[bead]]\nkey = \"a\"\n").await);
        assert!(problem.contains("title"), "{problem}");
        let problem = one_problem(
            world
                .plan("[[bead]]\nkey = \"a\"\ntitle = \"T\"\nowner = \"me\"\n")
                .await,
        );
        assert!(problem.contains("owner"), "{problem}");
        let problem = one_problem(world.plan("[[task]]\nkey = \"a\"\n").await);
        assert!(problem.contains("task"), "{problem}");

        let many: String = (0..=MAX_PROPOSED_BEADS)
            .map(|n| format!("[[bead]]\nkey = \"k{n}\"\ntitle = \"Title {n}\"\n"))
            .collect();
        let problem = one_problem(world.plan(&many).await);
        assert!(problem.contains("The limit is 50"), "{problem}");
        let questions: String = (0..=MAX_QUESTIONS)
            .map(|n| format!("[[question]]\ntext = \"Question {n}?\"\n"))
            .collect();
        let problem = one_problem(world.plan(&questions).await);
        assert!(problem.contains("The limit is 30"), "{problem}");
        let large = format!("# {}\n", "x".repeat(MAX_PROPOSAL_BYTES));
        let problem = one_problem(Proposal::parse(&large));
        assert!(problem.contains("bytes"), "{problem}");
        let long = format!(
            "[[bead]]\nkey = \"a\"\ntitle = \"{}\"\n",
            "t".repeat(MAX_TITLE + 1)
        );
        let problem = one_problem(world.plan(&long).await);
        assert!(problem.contains("more than 200 characters"), "{problem}");
        // Only questions is a proposal.
        let plan = world.plan("[[question]]\ntext = \"Why?\"\n").await.unwrap();
        assert_eq!((plan.items.len(), plan.questions.len()), (0, 1));
    }

    #[tokio::test]
    async fn the_parent_must_be_in_the_scope_of_the_run() {
        // A run for named beads: each new bead needs a parent of the scope.
        let scope = RunScope {
            epic: None,
            beads: vec!["x.1".to_owned(), "gone".to_owned()],
        };
        let world = World::new(RunMode::Plan, scope);
        let problem = one_problem(world.plan("[[bead]]\nkey = \"a\"\ntitle = \"T\"\n").await);
        assert!(
            problem.contains("has no parent, and the run has no epic"),
            "{problem}"
        );
        for parent in ["x", "x.2", "gone", "y.1"] {
            let text = format!("[[bead]]\nkey = \"a\"\ntitle = \"T\"\nparent = \"{parent}\"\n");
            let problem = one_problem(world.plan(&text).await);
            assert!(problem.contains("is not a bead in the scope"), "{problem}");
        }
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"T\"\nparent = \" x.1 \"\n";
        let report = world.apply(text).await.unwrap();
        let made = world
            .beads
            .show(&BeadId::new(&report.created[0].1))
            .await
            .unwrap();
        assert_eq!(made.parent, Some(BeadId::new("x.1")));

        // A run for an epic: the epic and its descendants.
        let world = World::plan_run();
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"T\"\nparent = \"x.1\"\n";
        assert_eq!(world.plan(text).await.unwrap().items[0].parent, "x.1");
    }

    #[tokio::test]
    async fn a_key_whose_bead_is_gone_is_a_problem() {
        let world = World::plan_run();
        world
            .store
            .update(&world.run, at(1), |record| {
                record.applied.insert("a".to_owned(), "x.99".to_owned());
                Ok(())
            })
            .unwrap();
        let problem = one_problem(world.plan("[[bead]]\nkey = \"a\"\ntitle = \"T\"\n").await);
        assert!(problem.contains("bd does not have this bead"), "{problem}");
    }

    #[tokio::test]
    async fn a_deliver_run_takes_no_proposal_of_beads() {
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"T\"\n";
        let world = World::new(RunMode::Deliver, epic_scope());
        let operator = &StepCaller::Operator;
        let count = world.all().await.len();
        let (store, beads, run) = (&world.store, &world.beads, world.run.as_str());
        for result in [
            world.apply(text).await.map(|_| ()),
            propose(store, beads, operator, run, text, at(4))
                .await
                .map(|_| ()),
            preview(store, beads, run, text).await.map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(DelegateError::DeliverRun { ref id }) if id == run),
                "{result:?}"
            );
        }
        assert_eq!(world.all().await.len(), count);
        assert_eq!(read_proposal(store, run).await.unwrap(), None);
    }

    #[tokio::test]
    async fn only_the_coordinator_and_the_operator_give_a_proposal() {
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"T\"\n";
        let world = World::plan_run();
        let session = |minute| SessionIdentity {
            name: "bdm-root-repo".to_owned(),
            started_at: Some(at(minute)),
            resume_id: None,
        };
        world
            .store
            .update(&world.run, at(3), |record| {
                record.set_coordinator(session(1));
                record.set_coordinator(session(3));
                Ok(())
            })
            .unwrap();
        let give = async |minute| {
            let caller = StepCaller::Session(session(minute));
            propose(&world.store, &world.beads, &caller, &world.run, text, at(4)).await
        };
        assert!(matches!(
            give(1).await,
            Err(DelegateError::ReplacedCoordinator { .. })
        ));
        assert!(matches!(
            give(2).await,
            Err(DelegateError::NotCoordinator { .. })
        ));
        assert_eq!(read_proposal(&world.store, &world.run).await.unwrap(), None);
        give(3).await.unwrap();
    }

    #[tokio::test]
    async fn only_an_open_plan_run_takes_a_proposal() {
        let text = "[[bead]]\nkey = \"a\"\ntitle = \"T\"\n";
        let world = World::new(RunMode::Implement, epic_scope());
        let count = world.all().await.len();
        assert!(matches!(
            world.apply(text).await,
            Err(DelegateError::NotPlanRun { id }) if id == world.run
        ));
        assert!(matches!(
            propose(
                &world.store,
                &world.beads,
                &StepCaller::Operator,
                &world.run,
                text,
                at(1)
            )
            .await,
            Err(DelegateError::NotPlanRun { .. })
        ));
        assert!(matches!(
            preview(&world.store, &world.beads, &world.run, text).await,
            Err(DelegateError::NotPlanRun { .. })
        ));
        assert_eq!(world.all().await.len(), count);
        assert_eq!(read_proposal(&world.store, &world.run).await.unwrap(), None);

        // A paused plan run takes no new proposal, but the operator can
        // accept the proposal that exists.
        let world = World::plan_run();
        propose(
            &world.store,
            &world.beads,
            &StepCaller::Operator,
            &world.run,
            text,
            at(1),
        )
        .await
        .unwrap();
        world
            .store
            .update(&world.run, at(1), |record| {
                record.state = RunState::Paused;
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            propose(
                &world.store,
                &world.beads,
                &StepCaller::Operator,
                &world.run,
                text,
                at(1)
            )
            .await,
            Err(DelegateError::RunPaused { .. })
        ));
        let plan = preview(&world.store, &world.beads, &world.run, text).await;
        assert_eq!(plan.unwrap().creates(), 1);
        assert_eq!(world.apply(text).await.unwrap().created.len(), 1);

        // An ended run writes nothing.
        world
            .store
            .update(&world.run, at(2), |record| {
                record.state = RunState::HandedOff;
                Ok(())
            })
            .unwrap();
        let more = "[[bead]]\nkey = \"b\"\ntitle = \"More\"\n";
        assert!(matches!(
            world.apply(more).await,
            Err(DelegateError::RunEnded { .. })
        ));
        assert!(matches!(
            propose(
                &world.store,
                &world.beads,
                &StepCaller::Operator,
                &world.run,
                more,
                at(1)
            )
            .await,
            Err(DelegateError::RunEnded { .. })
        ));
    }

    #[tokio::test]
    async fn propose_stores_only_a_good_proposal_and_writes_no_bead() {
        let world = World::plan_run();
        let count = world.all().await.len();
        let bad = "[[bead]]\nkey = \"a\"\ntitle = \"T\"\ndepends_on = [\"nope\"]\n";
        assert!(
            propose(
                &world.store,
                &world.beads,
                &StepCaller::Operator,
                &world.run,
                bad,
                at(1)
            )
            .await
            .is_err()
        );
        assert_eq!(read_proposal(&world.store, &world.run).await.unwrap(), None);

        let plan = propose(
            &world.store,
            &world.beads,
            &StepCaller::Operator,
            &world.run,
            PROPOSAL_EXAMPLE,
            at(1),
        )
        .await;
        assert_eq!(plan.unwrap().creates(), 2);
        let stored = read_proposal(&world.store, &world.run).await.unwrap();
        assert_eq!(stored.as_deref(), Some(PROPOSAL_EXAMPLE));
        assert_eq!(world.all().await.len(), count);
        assert!(world.record().applied.is_empty());

        // A proposal file that is too large is a problem, not a read.
        let path = world.store.proposal_file(&world.run).unwrap();
        std::fs::write(&path, "x".repeat(MAX_PROPOSAL_BYTES + 1)).unwrap();
        let problem = one_problem(read_proposal(&world.store, &world.run).await);
        assert!(problem.contains("The limit is"), "{problem}");
    }
}
