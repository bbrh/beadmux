//! The pull request section and the pull request rows (ARCHITECTURE 8.16):
//! the section above the beads lists the open pull requests, and a pull
//! request of a bead also has a row below the bead. A pull request with
//! review sessions keeps its rows when it is not in the list (8.17).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use beadmux_beads::BeadId;
use beadmux_core::config::PrScope;
use beadmux_core::pr_list::{self, OpenPullRequest};
use beadmux_core::runtime::SessionView;
use beadmux_core::{ReviewBrief, WorktreeState};
use chrono::{DateTime, TimeDelta, Utc};

use super::{App, Cmd, Level, PROJECT_CHROME, PROJECT_ID, ProjectRow, SubRow};

/// The data of a pull request for the prompt of a review agent.
pub(super) fn review_brief(pr: &OpenPullRequest) -> ReviewBrief {
    ReviewBrief {
        number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        head: pr.head.clone(),
        base: pr.base.clone(),
        head_oid: pr.head_oid.clone(),
    }
}

/// A pull request that is not in the last list but has review sessions
/// (ARCHITECTURE 8.17): it closed, or `M` changed the scope. The newest
/// review session record gives its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GonePr<'a> {
    pub number: u64,
    pub url: &'a str,
    /// The bead of the review session record. Empty without a bead.
    pub bead: &'a str,
}

/// A pull request row: an open pull request of the last list, or a pull
/// request with review sessions that is not in the list.
#[derive(Debug, Clone, Copy)]
pub enum PrItem<'a> {
    Open(&'a OpenPullRequest),
    Gone(GonePr<'a>),
}

impl<'a> PrItem<'a> {
    pub fn number(self) -> u64 {
        match self {
            Self::Open(pr) => pr.number,
            Self::Gone(gone) => gone.number,
        }
    }

    /// The pull request of the last list. `None` for a pull request that
    /// is not in the list.
    pub fn open(self) -> Option<&'a OpenPullRequest> {
        match self {
            Self::Open(pr) => Some(pr),
            Self::Gone(_) => None,
        }
    }
}

/// The message for a review start on a pull request that is not in the
/// list.
pub(super) fn not_listed_text(number: u64) -> String {
    format!(
        "The pull request #{number} is not in the list. Start a review on a pull request of the list."
    )
}

/// The time between two loads of the list.
pub const PR_INTERVAL: TimeDelta = TimeDelta::seconds(60);

/// A failed load of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrListError {
    pub text: String,
    /// `gh` is not installed, or the repository has no remote on a GitHub
    /// host ([`pr_list::is_unavailable`]). The TUI then shows no list. The
    /// section shows only for the review agents of a pull request that is
    /// not in the list.
    pub unavailable: bool,
}

/// A pull request of `u`. The tree shows the push marker on the bead until
/// the send ends.
#[derive(Debug, Clone)]
pub(super) struct PrSend {
    pub bead: BeadId,
    /// The job ended with a success, and the send waits for the first list
    /// that loads after the job.
    pub pushed: bool,
}

/// The open pull requests of the section.
#[derive(Debug, Clone, Default)]
pub struct PrEntry {
    /// The pull requests that the section lists. [`PrScope::Off`] gives no
    /// list and no call of `gh`.
    pub scope: PrScope,
    pub loading: bool,
    /// The clock when the last result came.
    loaded_at: Option<DateTime<Utc>>,
    /// A reload came while a load ran: the list loads again after the
    /// result, because the running load can miss a new pull request.
    again: bool,
    /// The last list, the newest change first.
    pub list: Option<Arc<Vec<OpenPullRequest>>>,
    /// The error of the last load. The last list stays.
    pub error: Option<String>,
    /// The reason when the list is not available: no list, and no load
    /// until `R` or a new pull request.
    pub unavailable: Option<String>,
    /// The bead of each pull request with a session branch, by number.
    links: HashMap<u64, BeadId>,
}

impl PrEntry {
    pub fn new(scope: PrScope) -> Self {
        Self {
            scope,
            ..Self::default()
        }
    }

    /// The pull requests of the last list.
    pub fn all(&self) -> &[OpenPullRequest] {
        self.list.as_deref().map_or(&[], Vec::as_slice)
    }

    /// The bead of a pull request, if it has one.
    pub fn bead_of(&self, number: u64) -> Option<&BeadId> {
        self.links.get(&number)
    }
}

impl App {
    /// True when the list of open pull requests is on: the setting is not
    /// off, and `gh` and a GitHub remote are available. Only then does the
    /// list load.
    pub fn pr_list_on(&self) -> bool {
        self.prs.scope != PrScope::Off && self.prs.unavailable.is_none()
    }

    /// True when the tree panel shows the pull request section: the list
    /// is on, or a pull request that is not in the list has review
    /// sessions.
    pub fn pr_section_shown(&self) -> bool {
        self.pr_list_on() || !self.gone_prs().is_empty()
    }

    /// True when a row of the pull request section is selected.
    pub fn pr_section_selected(&self) -> bool {
        self.project_row.is_some_and(ProjectRow::in_pr_section)
    }

    /// True when the title row of the pull request section is selected.
    pub fn pr_title_selected(&self) -> bool {
        self.project_row == Some(ProjectRow::PrTitle)
    }

    /// The pull requests with review sessions that are not in the last
    /// list, the highest number first. The rows of these pull requests stay
    /// until their review sessions are gone.
    pub fn gone_prs(&self) -> Vec<GonePr<'_>> {
        let listed: HashSet<u64> = self.prs.all().iter().map(|pr| pr.number).collect();
        let mut newest = BTreeMap::new();
        for view in self.sessions.iter() {
            let session = &view.session;
            let Some(review) = &session.review else {
                continue;
            };
            if listed.contains(&review.number) {
                continue;
            }
            let gone = GonePr {
                number: review.number,
                url: &review.url,
                bead: &session.bead_id,
            };
            newest
                .entry(review.number)
                .and_modify(|(at, old)| {
                    if session.created_at > *at {
                        (*at, *old) = (session.created_at, gone);
                    }
                })
                .or_insert((session.created_at, gone));
        }
        newest.into_values().rev().map(|(_, gone)| gone).collect()
    }

    /// All pull request rows of the section, also when the section is
    /// collapsed: the pull requests of the list, then the pull requests
    /// that are not in the list.
    pub fn pr_items(&self) -> Vec<PrItem<'_>> {
        let open = self.prs.all().iter().map(PrItem::Open);
        open.chain(self.gone_prs().into_iter().map(PrItem::Gone))
            .collect()
    }

    /// The pull request rows of the section: all pull requests, or none
    /// when the section is collapsed.
    pub fn section_prs(&self) -> Vec<PrItem<'_>> {
        if self.prs_open {
            self.pr_items()
        } else {
            Vec::new()
        }
    }

    /// The pull requests of a bead: the pull requests of the list, the
    /// newest change first, then the pull requests with review sessions of
    /// the bead that are not in the list.
    pub fn prs_of(&self, id: &BeadId) -> Vec<PrItem<'_>> {
        if *id == PROJECT_ID {
            return Vec::new();
        }
        let open = self
            .prs
            .all()
            .iter()
            .filter(|pr| self.prs.bead_of(pr.number) == Some(id))
            .map(PrItem::Open);
        let gone = self
            .gone_prs()
            .into_iter()
            .filter(|gone| gone.bead == id.as_str())
            .map(PrItem::Gone);
        open.chain(gone).collect()
    }

    /// True when an open pull request of the list has all the work of the
    /// worktree of `view`: the worktree has no change that is not committed,
    /// and the head commit of its branch is the head commit of the pull
    /// request.
    pub fn work_sent(&self, view: &SessionView) -> bool {
        let (Some(tree), Some(WorktreeState::Known(counts))) =
            (&view.session.worktree, &view.worktree_state)
        else {
            return false;
        };
        let Some(head) = &counts.head else {
            return false;
        };
        counts.uncommitted() == 0
            && self
                .prs
                .all()
                .iter()
                .any(|pr| pr.session_branch() == Some(tree.branch.as_str()) && pr.head_oid == *head)
    }

    /// The selected pull request row: a row of the section, or a row below
    /// the selected bead.
    pub fn selected_pr(&self) -> Option<PrItem<'_>> {
        let Some(SubRow::Pr(number)) = self.sub_row else {
            return None;
        };
        let list = match self.project_row {
            Some(ProjectRow::Pr) => self.section_prs(),
            None => self.prs_of(self.tree_state.selected()?),
            Some(_) => return None,
        };
        list.into_iter().find(|pr| pr.number() == number)
    }

    /// The rows of the project section and of the pull request section on
    /// the screen, without the title rows and the rule. The sections use at
    /// most half of the tree panel. The pull request rows get the room that
    /// the project rows do not need, and at least half of the room.
    pub(super) fn header_rows(&self) -> (usize, usize) {
        let project =
            self.sessions_of(&PROJECT_ID).len().max(1) + self.terminals_of(&PROJECT_ID).len();
        let prs = self.section_prs().len();
        let height = self.areas().tree.map_or(0, |r| usize::from(r.height));
        let chrome = PROJECT_CHROME + usize::from(self.pr_section_shown());
        let room = (height / 2).saturating_sub(chrome).max(1);
        if project + prs <= room {
            return (project, prs);
        }
        let prs = prs.min(room.saturating_sub(project).max(room / 2));
        let project = project.min(room.saturating_sub(prs).max(1));
        (project, prs)
    }

    /// The pull request rows of the section on the screen. The window keeps
    /// the selected row on the screen.
    pub fn pr_window(&self) -> Range<usize> {
        let shown = self.header_rows().1;
        let anchor = match (self.project_row, &self.sub_row) {
            (Some(ProjectRow::Pr), Some(SubRow::Pr(number))) => self
                .section_prs()
                .iter()
                .position(|pr| pr.number() == *number),
            _ => None,
        };
        let first = (anchor.unwrap_or(0) + 1).saturating_sub(shown);
        first..first + shown
    }

    /// Selects the title row of the pull request section.
    pub(super) fn select_pr_title(&mut self) {
        self.project_row = Some(ProjectRow::PrTitle);
        self.select_sub(None);
    }

    /// Selects a row of the pull request section.
    pub(super) fn select_section_pr(&mut self, number: u64) {
        self.project_row = Some(ProjectRow::Pr);
        self.select_sub(Some(SubRow::Pr(number)));
    }

    /// The position of the selected row in the pull request rows of the
    /// section, if a row of the section is selected.
    fn section_index(&self) -> Option<usize> {
        let Some(SubRow::Pr(number)) = self.sub_row else {
            return None;
        };
        (self.project_row == Some(ProjectRow::Pr))
            .then(|| {
                self.section_prs()
                    .iter()
                    .position(|pr| pr.number() == number)
            })
            .flatten()
    }

    /// Selects the next row of the pull request section: the first pull
    /// request below the title row, or the next one. Returns false on the
    /// last row of the section.
    pub(super) fn pr_down(&mut self) -> bool {
        let next = match self.section_index() {
            Some(i) => i + 1,
            None => 0,
        };
        match self.section_prs().get(next).map(|pr| pr.number()) {
            Some(number) => {
                self.select_section_pr(number);
                true
            }
            None => false,
        }
    }

    /// Selects the previous pull request row of the section. Returns false
    /// on the first pull request row.
    pub(super) fn pr_up(&mut self) -> bool {
        let previous = self
            .section_index()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| self.section_prs().get(i).map(|pr| pr.number()));
        match previous {
            Some(number) => {
                self.select_section_pr(number);
                true
            }
            None => false,
        }
    }

    /// A click on a pull request row: of the section with `None`, else
    /// below the bead.
    pub(super) fn click_pr(&mut self, bead: Option<BeadId>, number: u64) {
        match bead {
            None => self.select_section_pr(number),
            Some(bead) => {
                self.project_row = None;
                self.tree_state.select(bead);
                self.select_sub(Some(SubRow::Pr(number)));
            }
        }
    }

    /// `h` on the section: hides the pull request rows and selects the
    /// title row.
    pub(super) fn collapse_prs(&mut self) {
        self.prs_open = false;
        self.select_pr_title();
    }

    /// `l` on the section: shows the pull request rows.
    pub(super) fn expand_prs(&mut self) {
        self.prs_open = true;
    }

    /// Space on the section, and a click on its arrow.
    pub(super) fn toggle_prs(&mut self) {
        if self.prs_open {
            self.collapse_prs();
        } else {
            self.expand_prs();
        }
    }

    /// `M`: changes the section between the pull requests of the user and
    /// the pull requests of all authors. The new list loads at once.
    pub(super) fn change_pr_scope(&mut self) {
        let next = match self.prs.scope {
            PrScope::Mine => PrScope::All,
            PrScope::All => PrScope::Mine,
            PrScope::Off => {
                let text = "The list of pull requests is off. Set ui.pull_requests to mine or all.";
                self.flash(Level::Info, text);
                return;
            }
        };
        if let Some(reason) = &self.prs.unavailable {
            let text = format!("No pull request section: {reason}. Press R to try again.");
            self.flash(Level::Info, text);
            return;
        }
        self.prs = PrEntry {
            loading: self.prs.loading,
            ..PrEntry::new(next)
        };
        self.relink_prs();
        let text = match next {
            PrScope::Mine => "The section shows your pull requests.",
            _ => "The section shows the pull requests of all authors.",
        };
        self.flash(Level::Info, text);
    }

    /// `R` and a new pull request: loads the list again at the next sync,
    /// also after an unavailable list.
    pub(super) fn reload_prs(&mut self) {
        self.prs.unavailable = None;
        self.prs.loaded_at = None;
        self.prs.again = self.prs.loading;
    }

    /// Asks for the list at the start, and [`PR_INTERVAL`] after the last
    /// result. One load at a time.
    pub(super) fn sync_prs(&mut self, cmds: &mut Vec<Cmd>) {
        let entry = &self.prs;
        if !self.pr_list_on() || entry.loading {
            return;
        }
        let due = entry
            .loaded_at
            .is_none_or(|at| self.clock - at >= PR_INTERVAL);
        if due {
            self.prs.loading = true;
            cmds.push(Cmd::LoadPullRequests(self.prs.scope));
        }
    }

    /// The result of a load. A result for an old scope only ends the load.
    pub(super) fn on_prs(
        &mut self,
        scope: PrScope,
        result: Result<Vec<OpenPullRequest>, PrListError>,
    ) {
        self.prs.loading = false;
        if scope != self.prs.scope {
            return;
        }
        let again = std::mem::take(&mut self.prs.again);
        self.prs.loaded_at = (!again).then_some(self.clock);
        match result {
            Ok(list) => {
                self.prs.list = Some(Arc::new(list));
                self.prs.error = None;
            }
            Err(error) if error.unavailable => {
                self.prs.list = None;
                self.prs.error = None;
                self.prs.unavailable = Some(error.text);
            }
            Err(error) => {
                if self.prs.error.as_deref() != Some(error.text.as_str()) {
                    let text = format!("Cannot list the pull requests: {}", error.text);
                    self.notice(Level::Error, text);
                }
                self.prs.error = Some(error.text);
            }
        }
        // Without a reload during the load, the load started after the end
        // of each job, so the list has its pull request. A list that is not
        // available loads no more.
        if !again || !self.pr_list_on() {
            self.pr_sends.retain(|_, send| !send.pushed);
        }
        self.relink_prs();
    }

    /// Links each pull request with a session branch to its bead: the bead
    /// of the session record with that branch, else the bead of the branch
    /// name. A closed bead with an open pull request stays in the tree. A
    /// closed bead with a pull request that is not in the list and has
    /// review sessions stays too (8.17), also when the list is off.
    pub(super) fn relink_prs(&mut self) {
        let mut links = HashMap::new();
        for pr in self.prs.all() {
            let Some(branch) = pr.session_branch() else {
                continue;
            };
            let record = self.sessions.iter().find(|s| {
                !s.session.is_project()
                    && s.session
                        .worktree
                        .as_ref()
                        .is_some_and(|w| w.branch == branch)
            });
            let bead = match record {
                Some(view) => Some(BeadId::new(view.session.bead_id.clone())),
                None => pr_list::bead_of_branch(branch, |part| {
                    let id = BeadId::from(part);
                    self.tree.as_ref()?.bead(&id).map(|bead| bead.id.clone())
                }),
            };
            if let Some(bead) = bead {
                links.insert(pr.number, bead);
            }
        }
        let mut keep: HashSet<BeadId> = if self.pr_list_on() {
            links.values().cloned().collect()
        } else {
            HashSet::new()
        };
        keep.extend(
            self.gone_prs()
                .into_iter()
                .filter(|gone| !gone.bead.is_empty())
                .map(|gone| BeadId::from(gone.bead)),
        );
        self.prs.links = links;
        if keep != self.filter.keep {
            self.filter.keep = keep;
            self.apply_filter();
        }
    }

    /// Moves the selection out of the pull request section when the section
    /// is gone, and to the title row when the selected row is gone.
    pub(super) fn sync_pr_row(&mut self) {
        match self.project_row {
            Some(ProjectRow::PrTitle | ProjectRow::Pr) if !self.pr_section_shown() => {
                self.project_row = None;
                self.select_sub(None);
                if self.rows().is_empty() {
                    self.select_last_project_row();
                }
            }
            Some(ProjectRow::Pr) if self.selected_pr().is_none() => self.select_pr_title(),
            _ => {}
        }
    }
}
