//! The summary of a proposal: the title and the text of its pull request.
//!
//! [`Publisher::summary`](super::Publisher::summary) writes it to the file
//! `summary.md` in the run directory. This needs no publishing
//! authorization and makes no remote call. The same text goes to the pull
//! request, so it is public. Each text from `bd` or from an agent goes
//! through the filter of `public.rs`. The summary has no output of a check
//! and no path of this computer: the proposal record has them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use super::facts::ProposalFacts;
use super::public::Cleaner;
use super::record::{CheckResult, Finding, FindingState, ReviewState};
use super::verdict::{Verdict, current_check};
use crate::config::CheckConfig;
use crate::delegate::text::counted;

/// The file of the summary in the run directory.
pub const SUMMARY_FILE: &str = "summary.md";

/// The longest title, in characters. GitHub permits 256.
const TITLE_LIMIT: usize = 150;
/// The longest bead title, commit subject and question, in characters.
const LINE_LIMIT: usize = 200;
/// The longest goal, finding and reason, in characters.
const TEXT_LIMIT: usize = 600;
/// The most commits of one bead.
const COMMIT_LIMIT: usize = 50;
/// The longest text, in characters. GitHub permits 65536.
const BODY_LIMIT: usize = 60_000;
/// The length of a short commit id.
const SHORT: usize = 12;

/// The title and the text of the pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    /// The title: one line of plain text.
    pub title: String,
    /// The Markdown text.
    pub body: String,
}

impl Summary {
    /// The content of [`SUMMARY_FILE`].
    pub(super) fn file(&self, cleaner: &Cleaner) -> String {
        // The title is clean, but it is plain text and not Markdown.
        let title = cleaner.inline(&self.title, TITLE_LIMIT + 1);
        format!("# {title}\n\n{}", self.body)
    }
}

/// The facts of the summary that are not in [`ProposalFacts`].
#[derive(Debug, Clone, Default)]
pub(super) struct Details {
    /// The title of each bead, by bead id.
    pub titles: BTreeMap<String, String>,
    /// The subject of each commit of a bead, by commit id.
    pub subjects: BTreeMap<String, String>,
    /// The commits of the proposal that are in no list of a bead: the
    /// merges of `bdm`.
    pub merges: Vec<String>,
    /// The beads whose files `bdm` did not compare with expected paths.
    pub without_paths: BTreeSet<String>,
    /// The present commit of the base branch when it moved.
    pub moved_to: Option<String>,
    /// True when a commit changes a file below `.github`.
    pub workflows: bool,
}

/// Makes the summary of the present head `head`.
pub(super) fn render(
    facts: &ProposalFacts,
    head: &str,
    verdict: &Verdict,
    checks: &[CheckConfig],
    details: &Details,
    cleaner: &Cleaner,
) -> Summary {
    let text = Text {
        facts,
        head,
        verdict,
        checks,
        details,
        c: cleaner,
    };
    Summary {
        title: text.title(),
        body: cut(text.body()),
    }
}

struct Text<'a> {
    facts: &'a ProposalFacts,
    head: &'a str,
    verdict: &'a Verdict,
    checks: &'a [CheckConfig],
    details: &'a Details,
    c: &'a Cleaner,
}

impl Text<'_> {
    fn title(&self) -> String {
        let beads = &self.facts.proposal.beads;
        let text = match beads.as_slice() {
            [bead] => self.details.titles.get(&bead.bead),
            _ => None,
        };
        let text = text.unwrap_or(&self.facts.source.goal);
        let first = text.trim().lines().next().unwrap_or_default();
        let title = self.c.plain(first, TITLE_LIMIT);
        if title.is_empty() {
            format!("Deliver {}", counted(beads.len(), "bead", "beads"))
        } else {
            title
        }
    }

    fn body(&self) -> String {
        // The long lists come last, because `cut` removes the end.
        let sections = [
            ("Rationale", self.rationale()),
            ("Beads", self.beads()),
            ("Open risks", or_none(self.risks())),
            ("Open decisions", or_none(self.decisions())),
            ("Checks", self.check_lines()),
            ("Review", self.reviews()),
            ("Commits", self.commits()),
        ];
        let mut out = self.head_lines();
        for (name, lines) in sections {
            let _ = write!(out, "\n## {name}\n\n{}\n", lines.join("\n"));
        }
        out
    }

    fn head_lines(&self) -> String {
        let proposal = &self.facts.proposal;
        let mut out = format!(
            "`bdm` made this proposal from verified beads (delegated run {}). The operator \
             decides about the merge.\n\n- Commit: `{}`\n- Base: {} at `{}`\n",
            self.c.code(&proposal.run),
            self.head,
            self.c.code(&proposal.base.branch),
            proposal.base.commit,
        );
        if let Some(authority) = &proposal.authority {
            let _ = writeln!(out, "- Target branch: {}", self.c.code(&authority.target));
        }
        match self.verdict {
            Verdict::Ready { .. } => out.push_str("- State: ready\n"),
            Verdict::NotReady(reasons) => {
                out.push_str("- State: **not ready**\n");
                for reason in reasons {
                    let reason = self.c.inline(&reason.to_string(), TEXT_LIMIT);
                    let _ = writeln!(out, "  - Reason: {reason}");
                }
            }
        }
        out
    }

    fn rationale(&self) -> Vec<String> {
        let source = &self.facts.source;
        let run = &self.facts.run;
        let goal = |goal: &str| self.c.inline(goal, TEXT_LIMIT);
        let mut lines = vec![format!("- Goal of the work: {}", goal(&source.goal))];
        if run.goal.trim() != source.goal.trim() {
            lines.push(format!("- Goal of the delivery: {}", goal(&run.goal)));
        }
        lines
    }

    fn beads(&self) -> Vec<String> {
        let beads = self.facts.proposal.beads.iter();
        beads
            .map(|bead| {
                let title = self.details.titles.get(&bead.bead);
                let title = title.map_or("", String::as_str);
                let id = self.c.code(&bead.bead);
                format!("- {id}: {}", self.c.inline(title, LINE_LIMIT))
            })
            .collect()
    }

    fn risks(&self) -> Vec<String> {
        let proposal = &self.facts.proposal;
        let mut lines = Vec::new();
        let base = &proposal.base;
        if let Some(now) = &self.details.moved_to {
            lines.push(format!(
                "- The base branch {} moved from `{}` to `{now}`. The review and the checks do \
                 not include the new commits.",
                self.c.code(&base.branch),
                base.commit
            ));
        }
        if let Some(authority) = &proposal.authority
            && authority.target != base.branch
        {
            lines.push(format!(
                "- The target branch {} is not the base branch {}. The pull request can contain \
                 more commits than this summary.",
                self.c.code(&authority.target),
                self.c.code(&base.branch)
            ));
        }
        if self.details.workflows {
            lines.push(
                "- The change has commits that change files below `.github`. They can change \
                 what the git host runs."
                    .to_owned(),
            );
        }
        for finding in &proposal.findings {
            if let FindingState::Dismissed { reason } = &finding.state {
                lines.push(format!(
                    "- The finding {} ({}) is dismissed: {}",
                    finding.id,
                    finding.severity.as_str(),
                    self.c.inline(reason, TEXT_LIMIT)
                ));
            }
        }
        for check in self.checks.iter().filter(|check| !check.required) {
            let name = self.c.code(&check.name);
            match current_check(proposal, check).map(|found| &found.result) {
                Some(CheckResult::Passed) => {}
                Some(CheckResult::Failed { .. }) => {
                    lines.push(format!("- The optional check {name} failed."));
                }
                Some(CheckResult::CouldNotRun { .. }) => {
                    lines.push(format!("- The optional check {name} could not run."));
                }
                None => lines.push(format!(
                    "- The optional check {name} has no result for this commit."
                )),
            }
        }
        for bead in &self.details.without_paths {
            lines.push(format!(
                "- The bead {} has no expected paths, so `bdm` did not compare its files.",
                self.c.code(bead)
            ));
        }
        lines
    }

    fn decisions(&self) -> Vec<String> {
        let open = self.facts.decisions.iter().filter(|d| d.is_open());
        open.map(|decision| {
            let title = decision.title.as_deref().unwrap_or_default();
            let state = decision.state.map_or("not found", |state| state.as_str());
            format!(
                "- {} ({state}): {}",
                self.c.code(&decision.id),
                self.c.inline(title, LINE_LIMIT)
            )
        })
        .collect()
    }

    fn check_lines(&self) -> Vec<String> {
        if self.checks.is_empty() {
            return vec!["No check is configured.".to_owned()];
        }
        let mut lines = vec![
            "Sandboxed sessions reported these results. They are a report, not a proof.".to_owned(),
            String::new(),
        ];
        lines.extend(self.checks.iter().map(|check| {
            let kind = if check.required {
                "required"
            } else {
                "optional"
            };
            let name = self.c.code(&check.name);
            let Some(found) = current_check(&self.facts.proposal, check) else {
                return format!("- {name} ({kind}): no result for this commit");
            };
            let result = match &found.result {
                CheckResult::Passed => "passed".to_owned(),
                // `bdm` makes this reason from the exit of the command.
                CheckResult::Failed { reason } => {
                    format!("failed: {}", self.c.inline(reason, LINE_LIMIT))
                }
                // This reason can have text of the session.
                CheckResult::CouldNotRun { .. } => {
                    "could not run (the proposal record has the cause)".to_owned()
                }
            };
            format!(
                "- {name} ({kind}): {result}, on `{}`, reported by the sandboxed session {} \
                 (sandbox {})",
                found.commit,
                self.c.code(&found.session),
                self.c.code(&found.sandbox)
            )
        }));
        lines
    }

    fn reviews(&self) -> Vec<String> {
        let proposal = &self.facts.proposal;
        if proposal.reviews.is_empty() {
            return vec!["No review.".to_owned()];
        }
        let mut lines = Vec::new();
        for review in &proposal.reviews {
            let agent = self.c.code(&review.agent);
            let model = review.model.as_deref();
            let model = model.map_or(String::new(), |m| format!(", model {}", self.c.code(m)));
            let commit = &review.commit;
            let place = if commit == self.head {
                "this commit"
            } else {
                "an earlier commit"
            };
            let state = match &review.state {
                ReviewState::Running => "not complete".to_owned(),
                ReviewState::Completed => "completed".to_owned(),
                ReviewState::Failed { reason } => {
                    format!("failed: {}", self.c.inline(reason, LINE_LIMIT))
                }
            };
            lines.push(format!(
                "- Review {} (agent {agent}{model}) of `{}..{commit}`, {place}: {state}",
                self.c.code(&review.session),
                review.base,
            ));
        }
        lines.push(String::new());
        if proposal.findings.is_empty() {
            lines.push("The proposal record has no finding.".to_owned());
            return lines;
        }
        lines.push("Findings:".to_owned());
        lines.push(String::new());
        for finding in &proposal.findings {
            lines.extend(self.finding(finding));
        }
        lines
    }

    fn finding(&self, finding: &Finding) -> [String; 2] {
        let bead = match &finding.bead {
            Some(bead) => self.c.code(bead),
            None => "the combination".to_owned(),
        };
        let state = match &finding.state {
            FindingState::Open => "open".to_owned(),
            FindingState::Fixed {
                fix_review,
                fix_commit,
            } => format!(
                "fixed, confirmed by the review {} of `{fix_commit}`",
                self.c.code(fix_review)
            ),
            FindingState::Dismissed { reason } => {
                format!("dismissed: {}", self.c.inline(reason, TEXT_LIMIT))
            }
            FindingState::Disputed { decision } => {
                format!("disputed, decision {}", self.c.code(decision))
            }
        };
        [
            format!(
                "- Finding {} ({}, {bead}, review {} of `{}`): {}",
                finding.id,
                finding.severity.as_str(),
                self.c.code(&finding.review),
                finding.commit,
                self.c.inline(&finding.text, TEXT_LIMIT)
            ),
            format!("  - State: {state}"),
        ]
    }

    fn commits(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for bead in &self.facts.proposal.beads {
            let id = self.c.code(&bead.bead);
            lines.push(format!("- {id}, verified at `{}`:", bead.verified));
            for commit in bead.commits.iter().take(COMMIT_LIMIT) {
                let subject = self.details.subjects.get(commit);
                let subject = subject.map_or("", String::as_str);
                lines.push(format!(
                    "  - `{}` {}",
                    short(commit),
                    self.c.inline(subject, LINE_LIMIT)
                ));
            }
            let more = bead.commits.len().saturating_sub(COMMIT_LIMIT);
            if more > 0 {
                lines.push(format!(
                    "  - and {}",
                    counted(more, "more commit", "more commits")
                ));
            }
            if bead.commits.is_empty() {
                lines.push("  - no commit of its own".to_owned());
            }
        }
        let merges = &self.details.merges;
        if !merges.is_empty() {
            let ids: Vec<String> = merges
                .iter()
                .take(COMMIT_LIMIT)
                .map(|commit| format!("`{}`", short(commit)))
                .collect();
            let more = merges.len().saturating_sub(COMMIT_LIMIT);
            let more = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            lines.push(format!(
                "- Merge commits of `bdm`, of no bead: {}{more}",
                ids.join(", ")
            ));
        }
        lines
    }
}

fn or_none(lines: Vec<String>) -> Vec<String> {
    if lines.is_empty() {
        vec!["None.".to_owned()]
    } else {
        lines
    }
}

fn short(commit: &str) -> &str {
    commit.get(..SHORT).unwrap_or(commit)
}

/// At most [`BODY_LIMIT`] characters of `body`, in full lines.
fn cut(body: String) -> String {
    if body.chars().count() <= BODY_LIMIT {
        return body;
    }
    let mut out = String::new();
    let mut length = 0;
    for line in body.lines() {
        length += line.chars().count() + 1;
        if length > BODY_LIMIT {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("\nThe summary is too long, so `bdm` removed its end.\n");
    out
}

#[cfg(test)]
mod tests;
