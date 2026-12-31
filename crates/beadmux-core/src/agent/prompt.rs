//! The first prompt of a bead agent session (ARCHITECTURE 8.4).
//!
//! Before the start, `bdm` reads the bead and claims it. The prompt gives
//! the bead content and the claim result to the agent, so the agent does not
//! need `bd show` and `bd update --claim` before it starts the work.
//!
//! The prompt template has these placeholders:
//!
//! - `{id}` and `{title}`: the bead id and the title.
//! - `{branch}`: the branch of the session worktree, for example
//!   `bead/<id>`, `bead/<id>-2` or a branch that the operator chose. A
//!   session without a worktree gets `bead/<id>`.
//! - `{claim}`: one sentence about the claim. When `bdm` did not claim the
//!   bead, the sentence tells the agent to claim it.
//! - `{content}`: the description, the design, the acceptance criteria and
//!   the notes, each under a heading. When `bdm` did not read the bead, the
//!   text tells the agent to run `bd show`.
//!
//! A bead of the type `epic` gets the epic prompt template, other beads get
//! the prompt template (see [`crate::agent::launch::prompt_template`]). The
//! epic prompt has the same placeholders.
//!
//! A review session gets the review prompt template instead
//! ([`render_review_prompt`], ARCHITECTURE 8.17). It has these
//! placeholders:
//!
//! - `{number}`, `{title}` and `{url}`: the pull request.
//! - `{head}`, `{base}` and `{commit}`: the head branch, the base branch
//!   and the head commit that the worktree has checked out.
//! - `{bead}`: one sentence about the bead of the pull request, or nothing
//!   when the pull request has no bead.
//! - `{findings}`: where the agent writes the findings: a comment on the
//!   bead, else the terminal.
//!
//! A branch review session reviews a local branch without a pull request
//! (`bdm review --branch`). It gets the branch review prompt template
//! ([`render_branch_review_prompt`]) with the placeholders `{branch}`,
//! `{base}`, `{commit}`, `{bead}` and `{findings}`. `{bead}` and
//! `{findings}` name the branch in place of the pull request.
//!
//! A project session can get a first prompt from the caller, for example the
//! text of `bdm start --project --prompt-file` ([`project_prompt`]). It is
//! not a template: `bdm` expands no placeholder in it. [`check_prompt`]
//! refuses an empty text, a text with a NUL character and a text of more
//! than [`PROMPT_LIMIT`] bytes.
//!
//! `bdm send` gives a follow-up prompt to an idle agent session as one paste
//! (ARCHITECTURE 8.8). [`check_send_prompt`] refuses an empty text, a text of
//! more than [`SEND_LIMIT`] bytes and a text with a control character other
//! than a line break or a tab.
//!
//! A bead session with a promotion (ARCHITECTURE 8.25) gets a note after the
//! rendered template ([`with_promotion_note`]): the base branch, the stage,
//! the route and the rules. The note is not a placeholder, so a template of
//! the operator cannot leave it out. A bead session with expected paths
//! (ARCHITECTURE 8.26) gets a second note with them ([`with_paths_note`]).
//!
//! All bead text and all pull request text is untrusted. The prompt goes to
//! the agent as one argv element, so the text cannot change the command.

use std::fmt;

use uuid::Uuid;

use crate::agent::launch::{expand_placeholders, shell_quote};
use crate::config::CheckConfig;
use crate::error::{CoreError, Result};
use crate::expected::Permitted;
use crate::hidden::{filter_hidden, is_hidden, is_line_separator};
use crate::promote::SessionPromotion;
use crate::session::model::{BranchReview, ReadingTask};

/// The maximum length of the sections in `{content}`, in bytes. tmux refuses
/// a command of more than about 16 KiB, and one tmux command starts the agent
/// with its whole argv.
pub const CONTENT_LIMIT: usize = 8 * 1024;

/// The maximum length of the first prompt of a project session
/// ([`project_prompt`]), in bytes. tmux refuses a command of more than about
/// 16 KiB, and one tmux command starts the agent with its whole argv, its
/// environment and the tmux options of the session. The limit keeps 8 KiB
/// for the other parts.
pub const PROMPT_LIMIT: usize = 8 * 1024;

/// The maximum length of a follow-up prompt of `bdm send`
/// ([`check_send_prompt`]), in bytes (1 MiB). The text goes to tmux through
/// stdin, so the size limit of a tmux command does not apply.
pub const SEND_LIMIT: usize = 1024 * 1024;

/// Why `bdm` refuses a prompt of the caller: the first prompt of a project
/// session or a follow-up prompt ([`CoreError::InvalidPrompt`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptProblem {
    /// The text is empty, or has only whitespace.
    Empty,
    /// The text has more than `limit` bytes: [`PROMPT_LIMIT`] or
    /// [`SEND_LIMIT`].
    TooLarge {
        /// The maximum length in bytes.
        limit: usize,
    },
    /// The bytes are not UTF-8 text.
    NotUtf8,
    /// The text has a NUL character. An argv element cannot have one.
    Nul,
    /// The text has a control character other than a line break or a tab.
    /// Such a character can end the bracketed paste of `bdm send`.
    Control,
}

impl fmt::Display for PromptProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("is empty"),
            Self::TooLarge { limit } => write!(
                f,
                "has more than {limit} bytes. Give a shorter prompt, \
                 for example a prompt that names a file for the agent to read"
            ),
            Self::NotUtf8 => f.write_str("is not UTF-8 text"),
            Self::Nul => f.write_str("has a NUL character"),
            Self::Control => f.write_str(
                "has a control character other than a line break or a tab, \
                 for example an escape character",
            ),
        }
    }
}

/// Checks the first prompt of a project session. An empty text, a text
/// with only whitespace, a text with a NUL character and a text of more than
/// [`PROMPT_LIMIT`] bytes give [`CoreError::InvalidPrompt`].
pub fn check_prompt(text: &str) -> Result<()> {
    let problem = if text.len() > PROMPT_LIMIT {
        PromptProblem::TooLarge {
            limit: PROMPT_LIMIT,
        }
    } else if text.trim().is_empty() {
        PromptProblem::Empty
    } else if text.contains('\0') {
        PromptProblem::Nul
    } else {
        return Ok(());
    };
    Err(CoreError::InvalidPrompt(problem))
}

/// Checks a follow-up prompt of `bdm send`
/// ([`crate::runtime::Runtime::send_prompt`]). An empty text, a text with
/// only whitespace, a text of more than [`SEND_LIMIT`] bytes and a text with
/// a control character other than a line break (LF or CR) or a tab give
/// [`CoreError::InvalidPrompt`].
///
/// The text goes to the agent as one bracketed paste. Older tmux versions
/// paste a control character without a change, so the text `ESC [201~`
/// would end the paste, and the rest of the text would go to the agent as
/// keys.
pub fn check_send_prompt(text: &str) -> Result<()> {
    let control = |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t');
    let problem = if text.len() > SEND_LIMIT {
        PromptProblem::TooLarge { limit: SEND_LIMIT }
    } else if text.trim().is_empty() {
        PromptProblem::Empty
    } else if text.chars().any(control) {
        PromptProblem::Control
    } else {
        return Ok(());
    };
    Err(CoreError::InvalidPrompt(problem))
}

/// The first prompt of a project session as the agent gets it: the text of
/// the caller without a change. Only a text that starts with `-` gets a
/// space before it.
pub fn project_prompt(text: &str) -> String {
    not_an_option(text)
}

/// A leading `-` would make the agent read the prompt as an option, so such
/// a prompt gets a space before it.
fn not_an_option(prompt: &str) -> String {
    if prompt.starts_with('-') {
        format!(" {prompt}")
    } else {
        prompt.to_string()
    }
}

/// The bead data for the first prompt of a bead agent session. All text
/// comes from the bead, so it is untrusted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeadBrief {
    /// The title.
    pub title: String,
    /// The bead type, for example `task` or `epic`. Empty when `bdm` did not
    /// read the bead.
    pub issue_type: String,
    /// The content of the bead. `None`: `bdm` did not read the bead, so the
    /// prompt tells the agent to run `bd show`.
    pub content: Option<BeadContent>,
    /// True when `bdm` claimed the bead before the start. False: the prompt
    /// tells the agent to claim the bead.
    pub claimed: bool,
    /// True when the session goes on in the worktree of an earlier session on
    /// the bead. The prompt then tells the agent to keep the work that is
    /// there ([`with_earlier_work_note`]).
    pub earlier_work: bool,
    /// A text of `bdm` for this start, after the template: the instructions and
    /// the correction of a course.
    pub note: Option<String>,
}

impl BeadBrief {
    /// A brief with only the title. The agent reads and claims the bead.
    pub fn title_only(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// True when the bead type is `epic`.
    pub fn is_epic(&self) -> bool {
        self.issue_type == EPIC_TYPE
    }
}

/// The bead type of an epic.
pub const EPIC_TYPE: &str = "epic";

/// What a session without a bead of its own examines: a review session
/// (ARCHITECTURE 8.17) or a validation session (ARCHITECTURE 8.21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewTarget<'a> {
    /// An open pull request: `bdm review <number>`, `w` and `t`.
    PullRequest(&'a ReviewBrief),
    /// A local branch without a pull request: `bdm review --branch`.
    Branch(&'a BranchReview),
    /// The proposal of a deliver run, for its checks. This is not a review.
    Checks(&'a ChecksBrief),
    /// One bead, for the navpoint Read bead of a course. This is not a review
    /// of a change.
    Reading(&'a ReadingBrief),
}

/// The task of a reader session (ARCHITECTURE 8.40).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingBrief {
    /// The id of the operation in the record of the voyage.
    pub operation: Uuid,
    /// The full commit id for the worktree.
    pub head_oid: String,
    /// What the session reads.
    pub task: ReadingTask,
    /// The first prompt, with the text of the bead. The start adds the path
    /// of the result file. Empty for a resume.
    pub prompt: String,
    /// The change for [`ReadingTask::Completeness`]. The start writes it to
    /// [`CHANGE_FILE_NAME`](crate::paths::CHANGE_FILE_NAME) in the result
    /// directory, because the session cannot read the git directory.
    pub diff: Option<String>,
}

/// The checks that a validation session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksBrief {
    /// The id of the deliver run, or of an attempt of a voyage.
    pub run: String,
    /// The full commit id of the change.
    pub head_oid: String,
    /// The checks from the settings of the operator. Empty for a resume.
    pub checks: Vec<CheckConfig>,
    /// The checks are for a voyage (ARCHITECTURE 8.43), and `run` names it.
    /// The sandbox of such a session is smaller.
    pub voyage: bool,
}

/// The pull request data for the first prompt of a review session. The
/// text comes from GitHub, so it is untrusted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewBrief {
    /// The number of the pull request.
    pub number: u64,
    /// The title.
    pub title: String,
    /// The URL.
    pub url: String,
    /// The head branch.
    pub head: String,
    /// The base branch.
    pub base: String,
    /// The head commit. The worktree of the review has it checked out.
    pub head_oid: String,
}

/// The text sections of a bead, as markdown. An empty text gives no section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeadContent {
    /// The description.
    pub description: String,
    /// The design notes.
    pub design: String,
    /// The acceptance criteria.
    pub acceptance_criteria: String,
    /// The free notes.
    pub notes: String,
    /// The number of comments. The prompt gives the number, not the comments.
    pub comment_count: u32,
}

/// Renders the prompt template for a bead (see the module documentation).
/// The text has no whitespace at the end.
pub fn render_prompt(template: &str, bead_id: &str, branch: &str, brief: &BeadBrief) -> String {
    let id = clean_line(bead_id);
    let branch = clean_line(branch);
    let title = clean_line(&brief.title);
    let claim = claim_text(&id, brief.claimed);
    let content = content_text(&id, brief.content.as_ref());
    let vars = [
        ("id", id.as_str()),
        ("title", title.as_str()),
        ("branch", branch.as_str()),
        ("claim", claim.as_str()),
        ("content", content.as_str()),
    ];
    let prompt = expand_placeholders(template, &vars);
    not_an_option(prompt.trim_end())
}

/// `prompt` with the note about earlier work at its end, after an empty line.
pub fn with_earlier_work_note(prompt: &str) -> String {
    format!(
        "{}\n\nAn earlier agent session worked on this bead in this worktree, and it stopped. Its \
         commits and its changes that are not committed are still here. Examine them first, for \
         example with `git status`, `git diff` and `git log`. Keep them and continue the work. Do \
         not discard, reset or stash them.",
        prompt.trim_end()
    )
}

/// `prompt` with the promotion note at its end, after an empty line.
/// `branch` is the session branch.
/// [`crate::promote::PromoteConfig`] checked the branches of `promotion`.
pub fn with_promotion_note(prompt: &str, branch: &str, promotion: &SessionPromotion) -> String {
    let branch = clean_line(branch);
    let base = clean_line(&promotion.base);
    let range = shell_quote(&format!("{base}...HEAD"));
    let route = if promotion.is_none() {
        format!("The finished work stays on `{branch}` and waits for the operator.")
    } else {
        let steps: Vec<String> = promotion
            .route
            .iter()
            .map(|step| format!("`{}` ({})", clean_line(&step.branch), step.via))
            .collect();
        format!(
            "The operator confirmed the stage `{}`. Later, the finished work goes through these \
             branches, in this order: {}. This is not your work.",
            clean_line(&promotion.to),
            steps.join(", ")
        )
    };
    format!(
        "{}\n\nPromotion: the base branch of `{branch}` is `{base}`. To see the change, run \
         `git diff {range}`. {route} Work only on `{branch}`. Do not merge it into \
         another branch, do not push it and do not open a pull request. bdm keeps these values \
         from the start of the session. Do not change `bdm_promote` or `bdm_feature_branch` of a \
         bead: a change has no effect on this session.",
        prompt.trim_end()
    )
}

/// `prompt` with the note about the expected paths at its end, after an empty
/// line. [`crate::expected::check_path`] checked the paths.
pub fn with_paths_note(prompt: &str, permitted: Permitted<'_>) -> String {
    let list = |paths: &[String]| {
        let paths: Vec<String> = paths.iter().map(|path| format!("`{path}`")).collect();
        paths.join(", ")
    };
    let always = if permitted.always.is_empty() {
        String::new()
    } else {
        format!(
            " Each session can also change these paths: {}.",
            list(permitted.always)
        )
    };
    format!(
        "{}\n\nExpected paths: the operator expects changes only in these paths, relative to the \
         top directory of the repository: {}.{always} bdm compares the changed files with them. A \
         change outside is possible, but it holds the promotion of the work until the operator \
         accepts it. Make such a change only when the work needs it, and give the reason in your \
         result. Do not change `bdm_paths` of a bead: a change has no effect on this session.",
        prompt.trim_end(),
        list(permitted.expected),
    )
}

/// Renders the review prompt template (see the module documentation).
/// `bead_id` is the bead of the pull request, empty when it has none. The
/// text has no whitespace at the end.
pub fn render_review_prompt(template: &str, bead_id: &str, review: &ReviewBrief) -> String {
    let id = clean_line(bead_id);
    let number = review.number.to_string();
    let title = clean_line(&review.title);
    let url = clean_line(&review.url);
    let head = clean_line(&review.head);
    let base = clean_line(&review.base);
    let commit = clean_line(&review.head_oid);
    let heading = format!("Review of #{number}");
    let (bead, findings) = bead_and_findings(&id, "pull request", &heading);
    let vars = [
        ("number", number.as_str()),
        ("title", title.as_str()),
        ("url", url.as_str()),
        ("head", head.as_str()),
        ("base", base.as_str()),
        ("commit", commit.as_str()),
        ("bead", bead.as_str()),
        ("findings", findings.as_str()),
    ];
    finish_review_prompt(template, &vars)
}

/// Renders the branch review prompt template of a review of a branch
/// without a pull request (see the module documentation). `bead_id` is the
/// bead of the branch, empty when it has none. The text has no whitespace
/// at the end.
pub fn render_branch_review_prompt(template: &str, bead_id: &str, review: &BranchReview) -> String {
    let id = clean_line(bead_id);
    let branch = clean_line(&review.branch);
    let base = clean_line(&review.base);
    let commit = clean_line(&review.head_oid);
    let heading = format!("Review of {branch}");
    let (bead, findings) = bead_and_findings(&id, "branch", &heading);
    let vars = [
        ("branch", branch.as_str()),
        ("base", base.as_str()),
        ("commit", commit.as_str()),
        ("bead", bead.as_str()),
        ("findings", findings.as_str()),
    ];
    finish_review_prompt(template, &vars)
}

/// The texts of `{bead}` and `{findings}` of a review prompt. `subject`
/// names what the agent reviews, for example `pull request`, and `heading`
/// is the start of the comment on the bead, for example `Review of #7`.
fn bead_and_findings(id: &str, subject: &str, heading: &str) -> (String, String) {
    if id.is_empty() {
        return (
            String::new(),
            format!(
                "The {subject} has no bead. When the review is complete, write the findings \
                 in this terminal."
            ),
        );
    }
    (
        format!(
            "The {subject} belongs to bead {id}. Run `bd show {id}` and check the change \
             against its description and its acceptance criteria."
        ),
        format!(
            "When the review is complete, add the findings to bead {id} in one comment: \
             `bd comments add {id} \"<findings>\"`. Start the comment with \"{heading}\". \
             Then tell the operator that the comment is there."
        ),
    )
}

/// Expands the placeholders of a review prompt template.
fn finish_review_prompt(template: &str, vars: &[(&str, &str)]) -> String {
    // An empty `{bead}` on its own line leaves no second empty line.
    let mut prompt = expand_placeholders(template, vars);
    while prompt.contains("\n\n\n") {
        prompt = prompt.replace("\n\n\n", "\n\n");
    }
    not_an_option(prompt.trim_end())
}

/// Makes one line of untrusted text, for example a title or a branch name.
/// Each control character and each line separator becomes a space, and all
/// hidden characters go ([`is_hidden`]).
pub(crate) fn clean_line(text: &str) -> String {
    let moves = |c: char| c.is_control() || is_line_separator(c);
    text.chars()
        .filter(|&c| !is_hidden(c))
        .map(|c| if moves(c) { ' ' } else { c })
        .collect()
}

/// Keeps the line breaks and the tabs of untrusted bead text. It removes
/// `\r` and the hidden characters that are not a part of visible text
/// ([`filter_hidden`]). A line separator becomes a line break, and a space
/// replaces each other control character.
fn clean_block(text: &str) -> String {
    let plain: String = text
        .chars()
        .filter(|&c| c != '\r')
        .map(|c| match c {
            '\n' | '\t' => c,
            c if is_line_separator(c) => '\n',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    filter_hidden(&plain, |_, _| {})
}

fn claim_text(id: &str, claimed: bool) -> String {
    if claimed {
        "bdm claimed the bead for you. You do not need to claim it.".to_owned()
    } else {
        format!("Run `bd update {id} --claim` before you start.")
    }
}

fn content_text(id: &str, content: Option<&BeadContent>) -> String {
    let Some(content) = content else {
        return format!(
            "Run `bd show {id}` to read the full description and the acceptance criteria."
        );
    };
    let mut sections = String::new();
    for (heading, text) in [
        ("Description", &content.description),
        ("Design", &content.design),
        ("Acceptance criteria", &content.acceptance_criteria),
        ("Notes", &content.notes),
    ] {
        let text = clean_block(text);
        let text = text.trim_end().trim_start_matches('\n');
        if text.trim().is_empty() {
            continue;
        }
        if !sections.is_empty() {
            sections.push_str("\n\n");
        }
        sections.push_str("## ");
        sections.push_str(heading);
        sections.push_str("\n\n");
        sections.push_str(text);
    }
    let mut out = if sections.is_empty() {
        "The bead has no description, design, acceptance criteria or notes.".to_owned()
    } else {
        let mut out =
            format!("The bead content is below. You do not need to run `bd show {id}`.\n\n");
        let head = cut(&sections, CONTENT_LIMIT);
        out.push_str(head);
        if head.len() < sections.len() {
            out.push_str(&format!(
                "\n\n[bdm cut the bead content here. Run `bd show {id}` to read all of it.]"
            ));
        }
        out
    };
    match content.comment_count {
        0 => {}
        1 => out.push_str(&format!(
            "\n\nThe bead has 1 comment. Run `bd comments {id}` to read it."
        )),
        n => out.push_str(&format!(
            "\n\nThe bead has {n} comments. Run `bd comments {id}` to read them."
        )),
    }
    out
}

/// The start of `text`, at most `limit` bytes long. When a line break is in
/// the second half of the limit, the cut is at the line break.
fn cut(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = &text[..end];
    match head.rfind('\n') {
        Some(line_end) if line_end >= limit / 2 => head[..line_end].trim_end(),
        _ => head,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_BRANCH_REVIEW_PROMPT, DEFAULT_PROMPT, DEFAULT_REVIEW_PROMPT};
    use crate::promote::{RouteStep, Via};

    fn content(description: &str) -> BeadContent {
        BeadContent {
            description: description.to_owned(),
            ..BeadContent::default()
        }
    }

    #[test]
    fn the_promotion_note_gives_the_base_the_route_and_the_rules() {
        let step = |branch: &str, via| RouteStep {
            branch: branch.to_owned(),
            via,
        };
        let promotion = SessionPromotion {
            base: "feature/a".to_owned(),
            to: "main".to_owned(),
            route: vec![step("feature/a", Via::Merge), step("main", Via::Pr)],
        };
        let text = with_promotion_note("Do it.\n", "bead/x-1", &promotion);
        for part in [
            "Do it.\n\nPromotion: the base branch of `bead/x-1` is `feature/a`.",
            "`git diff feature/a...HEAD`",
            "confirmed the stage `main`",
            "in this order: `feature/a` (merge), `main` (pull request).",
            "Do not merge it into another branch, do not push it",
        ] {
            assert!(text.contains(part), "{part:?} is not in {text}");
        }
        let text = with_promotion_note("Do it.", "bead/x-1", &promotion.without_stage());
        assert!(text.contains("is `feature/a`"), "{text}");
        assert!(
            text.contains("stays on `bead/x-1` and waits for the operator"),
            "{text}"
        );
        assert!(!text.contains("confirmed") && !text.contains("`main`"));
        assert!(text.contains("do not push it"), "{text}");
    }

    #[test]
    fn the_paths_note_gives_the_expected_and_the_permitted_paths() {
        let expected = ["src/a", "docs"].map(str::to_owned);
        let always = ["Cargo.lock".to_owned()];
        let note = |always| {
            let permitted = Permitted {
                expected: &expected,
                always,
            };
            with_paths_note("Do it.\n", permitted)
        };
        let text = note(&always);
        assert!(text.starts_with("Do it.\n\nExpected paths:"), "{text}");
        assert!(text.contains("repository: `src/a`, `docs`."), "{text}");
        assert!(text.contains("also change these paths: `Cargo.lock`."));
        assert!(!note(&[]).contains("also change"));
    }

    fn brief(content: Option<BeadContent>, claimed: bool) -> BeadBrief {
        BeadBrief {
            title: "Session store".to_owned(),
            issue_type: "task".to_owned(),
            content,
            claimed,
            earlier_work: false,
            note: None,
        }
    }

    #[test]
    fn the_default_prompt_gives_the_content_and_the_claim() {
        let content = BeadContent {
            description: "Store the sessions.\r\n\r\n- one\n- two\n\n".to_owned(),
            design: "  \n".to_owned(),
            acceptance_criteria: "\n\nThe file is \u{1b}[31mJSON.".to_owned(),
            notes: String::new(),
            comment_count: 2,
        };
        let prompt = render_prompt(
            DEFAULT_PROMPT,
            "bdtest-hkd.2",
            "bead/bdtest-hkd.2",
            &brief(Some(content), true),
        );
        assert_eq!(
            prompt,
            "\
You work on bead bdtest-hkd.2: \"Session store\".
bdm claimed the bead for you. You do not need to claim it.

The bead content is below. You do not need to run `bd show bdtest-hkd.2`.

## Description

Store the sessions.

- one
- two

## Acceptance criteria

The file is  [31mJSON.

The bead has 2 comments. Run `bd comments bdtest-hkd.2` to read them.

Commits: with this prompt, the operator permits commits on the session branch `bead/bdtest-hkd.2`. \
Check the branch with `git branch --show-current` before the first commit. \
On another branch, for example in a session in the project root, ask the operator before a commit. \
Before a commit, run the quality gates of the repository: the build, the tests and the linters that the instructions of the repository give (for example AGENTS.md or CLAUDE.md). \
Add only the files of the work (`git add <file>...`). Do not push. Do not merge into another branch.

When the work is complete, commit the changes, then run `bd close bdtest-hkd.2` with a short reason."
        );
    }

    #[test]
    fn a_hidden_character_of_the_bead_content_does_not_reach_the_prompt() {
        let render = |text: &str| {
            let content = BeadContent {
                description: text.to_owned(),
                design: text.to_owned(),
                acceptance_criteria: text.to_owned(),
                notes: text.to_owned(),
                comment_count: 0,
            };
            let brief = brief(Some(content), true);
            render_prompt("{content}", "x.1", "bead/x.1", &brief)
        };
        for c in crate::hidden::SAMPLES {
            // The spaces keep a joiner from its place in visible text.
            let prompt = render(&format!("one {c} two"));
            assert!(!prompt.contains(c), "{c:?}");
            let clean = if is_line_separator(c) {
                "one \n two"
            } else {
                "one  two"
            };
            assert_eq!(prompt.matches(clean).count(), 4, "{c:?}");
        }
        // The normal text of a person stays as it is.
        let normal = format!("one\n\n\t- {}\n  two", crate::hidden::NORMAL);
        assert_eq!(render(&normal).matches(&normal).count(), 4);
        // A field of hidden characters only gives no section.
        assert!(render("\u{200b}\u{e0041}").contains("The bead has no description"));
    }

    #[test]
    fn without_content_and_claim_the_agent_reads_and_claims_the_bead() {
        let prompt = render_prompt(
            DEFAULT_PROMPT,
            "x.1",
            "bead/x.1",
            &BeadBrief::title_only("T\nwo"),
        );
        assert_eq!(
            prompt,
            "\
You work on bead x.1: \"T wo\".
Run `bd update x.1 --claim` before you start.

Run `bd show x.1` to read the full description and the acceptance criteria.

Commits: with this prompt, the operator permits commits on the session branch `bead/x.1`. \
Check the branch with `git branch --show-current` before the first commit. \
On another branch, for example in a session in the project root, ask the operator before a commit. \
Before a commit, run the quality gates of the repository: the build, the tests and the linters that the instructions of the repository give (for example AGENTS.md or CLAUDE.md). \
Add only the files of the work (`git add <file>...`). Do not push. Do not merge into another branch.

When the work is complete, commit the changes, then run `bd close x.1` with a short reason."
        );
    }

    #[test]
    fn an_empty_bead_and_one_comment() {
        let content = BeadContent {
            comment_count: 1,
            ..BeadContent::default()
        };
        let text = content_text("x.1", Some(&content));
        assert_eq!(
            text,
            "The bead has no description, design, acceptance criteria or notes.\n\n\
             The bead has 1 comment. Run `bd comments x.1` to read it."
        );
    }

    #[test]
    fn a_long_content_is_cut_at_a_line_break() {
        let line = "ü".repeat(99);
        let description = vec![line.as_str(); 100].join("\n");
        let text = content_text("x.1", Some(&content(&description)));
        let note = "\n\n[bdm cut the bead content here. Run `bd show x.1` to read all of it.]";
        let body = text.strip_suffix(note).expect("cut note");
        let sections = body
            .strip_prefix("The bead content is below. You do not need to run `bd show x.1`.\n\n")
            .expect("intro");
        assert!(sections.len() <= CONTENT_LIMIT);
        assert!(sections.len() > CONTENT_LIMIT / 2);
        assert!(sections.ends_with(&line), "the cut is at a line break");
    }

    #[test]
    fn cut_keeps_char_boundaries() {
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcd", 3), "abc");
        assert_eq!(cut("aüü", 4), "aü");
        assert_eq!(cut("aaa\nbbbb", 6), "aaa");
        assert_eq!(cut("a\nbbbbbbbb", 6), "a\nbbbb");
    }

    #[test]
    fn placeholders_in_bead_text_stay_text() {
        let brief = BeadBrief {
            title: "{id}".to_owned(),
            content: Some(content("{title} {claim}")),
            ..BeadBrief::default()
        };
        let prompt = render_prompt("{title}|{content}", "x.1", "bead/x.1", &brief);
        assert!(prompt.starts_with("{id}|"), "{prompt}");
        assert!(
            prompt.ends_with("## Description\n\n{title} {claim}"),
            "{prompt}"
        );
    }

    #[test]
    fn a_prompt_never_starts_with_a_dash() {
        let prompt = render_prompt(
            "{title}",
            "x.1",
            "bead/x.1",
            &BeadBrief::title_only("--help\n"),
        );
        assert_eq!(prompt, " --help");
    }

    #[test]
    fn a_project_prompt_stays_unchanged_except_a_leading_dash() {
        let text = "Review {id} and {title}.\n\n- one;\n\ttwo  \n";
        assert_eq!(project_prompt(text), text);
        assert_eq!(
            project_prompt("--dangerously-skip-permissions"),
            " --dangerously-skip-permissions"
        );
    }

    #[test]
    fn check_prompt_refuses_an_empty_a_large_and_a_nul_text() {
        let problem = |text: &str| match check_prompt(text) {
            Ok(()) => None,
            Err(CoreError::InvalidPrompt(problem)) => Some(problem),
            Err(other) => panic!("{other:?}"),
        };
        assert_eq!(problem("Do the work."), None);
        assert_eq!(problem(&"ü".repeat(PROMPT_LIMIT / 2)), None);
        assert_eq!(problem(""), Some(PromptProblem::Empty));
        assert_eq!(problem(" \n\t\n"), Some(PromptProblem::Empty));
        let large = "x".repeat(PROMPT_LIMIT + 1);
        let too_large = PromptProblem::TooLarge {
            limit: PROMPT_LIMIT,
        };
        assert_eq!(problem(&large), Some(too_large));
        assert_eq!(problem("a\0b"), Some(PromptProblem::Nul));
        let err = CoreError::InvalidPrompt(too_large);
        assert!(
            err.to_string()
                .starts_with("the prompt has more than 8192 bytes."),
            "{err}"
        );
    }

    #[test]
    fn check_send_prompt_refuses_an_empty_a_large_and_a_control_text() {
        let problem = |text: &str| match check_send_prompt(text) {
            Ok(()) => None,
            Err(CoreError::InvalidPrompt(problem)) => Some(problem),
            Err(other) => panic!("{other:?}"),
        };
        assert_eq!(SEND_LIMIT, 1_048_576);
        assert_eq!(problem("Check the second finding."), None);
        assert_eq!(problem("one\r\n\ttwo; $(x) `y`\n"), None);
        assert_eq!(problem(&"x".repeat(SEND_LIMIT)), None);
        assert_eq!(problem(""), Some(PromptProblem::Empty));
        assert_eq!(problem(" \r\n\t"), Some(PromptProblem::Empty));
        let too_large = PromptProblem::TooLarge { limit: SEND_LIMIT };
        assert_eq!(problem(&"x".repeat(SEND_LIMIT + 1)), Some(too_large));
        for text in ["a\u{1b}[201~y", "a\0b", "a\u{7f}", "a\u{9b}201~", "\u{3}"] {
            assert_eq!(problem(text), Some(PromptProblem::Control), "{text:?}");
        }
        let err = CoreError::InvalidPrompt(too_large);
        assert!(
            err.to_string()
                .starts_with("the prompt has more than 1048576 bytes."),
            "{err}"
        );
        let err = CoreError::InvalidPrompt(PromptProblem::Control);
        assert_eq!(
            err.to_string(),
            "the prompt has a control character other than a line break or a tab, \
             for example an escape character"
        );
    }

    fn review() -> ReviewBrief {
        ReviewBrief {
            number: 7,
            title: "Session\nstore".to_owned(),
            url: "https://example.test/pull/7".to_owned(),
            head: "bead/x.1".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        }
    }

    #[test]
    fn a_hidden_character_of_a_branch_name_does_not_reach_the_review_prompt() {
        for c in crate::hidden::SAMPLES {
            let name = format!("a{c}`b");
            let clean = if is_line_separator(c) { "a `b" } else { "a`b" };
            assert_eq!(clean_line(&name), clean, "{c:?}");
            let brief = ReviewBrief {
                title: name.clone(),
                head: name.clone(),
                base: name,
                ..review()
            };
            let prompt = render_review_prompt(DEFAULT_REVIEW_PROMPT, "x.1", &brief);
            assert!(prompt.contains(clean), "{c:?}");
            assert!(!prompt.contains(c), "{c:?}");
        }
        for text in ["ветка/x", "分支/修复", "기능/é"] {
            assert_eq!(clean_line(text), text);
        }
    }

    #[test]
    fn the_review_prompt_names_the_pull_request_and_the_place_of_the_findings() {
        let prompt = render_review_prompt(DEFAULT_REVIEW_PROMPT, "x.1", &review());
        assert!(prompt.starts_with("You review pull request #7: \"Session store\""));
        assert!(prompt.contains(&format!("head commit {}", "a".repeat(40))));
        assert!(prompt.contains("git diff origin/main...HEAD"));
        assert!(prompt.contains("Run `bd show x.1`"));
        assert!(prompt.contains("`bd comments add x.1 \"<findings>\"`"));
        assert!(!prompt.contains('{'), "{prompt}");

        let prompt = render_review_prompt(DEFAULT_REVIEW_PROMPT, "", &review());
        assert!(!prompt.contains("bd show"));
        assert!(!prompt.contains("bd comments"));
        assert!(prompt.ends_with("write the findings in this terminal."));
        assert!(!prompt.contains("\n\n\n"), "{prompt}");
    }

    #[test]
    fn the_branch_review_prompt_names_the_branch_the_base_and_the_commit() {
        let review = BranchReview {
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
            head_oid: "a".repeat(40),
        };
        let prompt = render_branch_review_prompt(DEFAULT_BRANCH_REVIEW_PROMPT, "x-1", &review);
        assert!(
            prompt.starts_with("You review the branch `bead/x-1`. The branch has no pull request."),
            "{prompt}"
        );
        assert!(prompt.contains(&format!("head commit {}", "a".repeat(40))));
        assert!(prompt.contains("The base branch is `main`."), "{prompt}");
        assert!(prompt.contains("git diff main...HEAD"), "{prompt}");
        assert!(prompt.contains("Do not change the files of the worktree. Do not commit."));
        assert!(prompt.contains("The branch belongs to bead x-1. Run `bd show x-1`"));
        assert!(prompt.contains("Start the comment with \"Review of bead/x-1\"."));
        assert!(!prompt.contains('{'), "{prompt}");

        let prompt = render_branch_review_prompt(DEFAULT_BRANCH_REVIEW_PROMPT, "", &review);
        assert!(!prompt.contains("bd show") && !prompt.contains("bd comments"));
        assert!(prompt.ends_with(
            "The branch has no bead. When the review is complete, write the findings in this \
             terminal."
        ));
        assert!(!prompt.contains("\n\n\n"), "{prompt}");
        // A line break in a name becomes a space.
        let odd = BranchReview {
            base: "ma\nin".to_owned(),
            ..review
        };
        let prompt = render_branch_review_prompt("{base}|{branch}", "", &odd);
        assert_eq!(prompt, "ma in|bead/x-1");
    }
}
