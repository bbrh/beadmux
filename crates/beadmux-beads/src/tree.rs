//! [`BeadTree`]: the parent-child tree of a snapshot, with filter, sort,
//! blocked marker and mark roll-up. [`TreeState`]: the expanded beads, the
//! selection, the picked beads and the navigation.
//!
//! Marks are generic. A mark is a `Copy + Ord` value per bead, for example an
//! agent status. A greater value is more urgent. A bead can have many marks.
//!
//! The tree sorts the beads in three groups: the beads in progress, the other
//! open beads, and the closed beads. An empty line separates the groups of the
//! roots, see [`TreeRow::gap_above`]. The sort mode ([`TreeSort`]) gives the
//! order of the beads in each group.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::{Deserialize, Serialize};

use crate::model::{Bead, BeadId, BeadStatus, DepKind};

/// The marks of each bead, for example the agent statuses.
pub type Marks<M> = HashMap<BeadId, Vec<M>>;

/// The start time of the newest agent run on each bead. It sorts the beads in
/// progress in the sort mode [`TreeSort::Default`].
pub type StartTimes = HashMap<BeadId, DateTime<Utc>>;

/// The sort mode of the tree: the order of the beads in each of the three
/// groups. The id in natural order decides the rest in each sort mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeSort {
    /// The beads in progress by the agent start time, the newest first, then
    /// by priority. The other open beads by priority, then by status. The
    /// closed beads by the last change, the oldest first.
    #[default]
    Default,
    /// By priority.
    Priority,
    /// By the last change (`updated_at`), the newest first.
    Updated,
    /// By the creation time (`created_at`), the newest first.
    Created,
}

impl TreeSort {
    /// The name of the sort mode, as in the configuration.
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Priority => "priority",
            Self::Updated => "updated",
            Self::Created => "created",
        }
    }

    /// The next sort mode. [`TreeSort::Default`] comes after the last one.
    pub fn next(self) -> Self {
        match self {
            Self::Default => Self::Priority,
            Self::Priority => Self::Updated,
            Self::Updated => Self::Created,
            Self::Created => Self::Default,
        }
    }
}

/// The filter of the tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeFilter {
    /// Show closed beads. A closed bead with a mark is always shown.
    pub show_closed: bool,
    /// Closed beads that are shown also without `show_closed`, for example
    /// the beads with an open pull request.
    pub keep: HashSet<BeadId>,
    /// Show only beads that have a mark.
    pub agents_only: bool,
    /// A fuzzy query on the id and the title. Empty means no query.
    pub query: String,
}

impl TreeFilter {
    /// Returns true when the filter can hide open beads: a query or
    /// `agents_only`. Then all visible beads show as expanded.
    pub fn is_narrowing(&self) -> bool {
        self.agents_only || !self.query.trim().is_empty()
    }

    /// Returns true when the operator changed no part of the filter: only
    /// `keep` can be different.
    pub fn same_choices(&self, other: &Self) -> bool {
        self.show_closed == other.show_closed
            && self.agents_only == other.agents_only
            && self.query == other.query
    }
}

/// One visible row of the tree, in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow<M> {
    /// The bead. Use [`BeadTree::bead`] for its data.
    pub id: BeadId,
    /// The depth. A root has depth 0.
    pub depth: usize,
    /// True when the bead has visible children.
    pub has_children: bool,
    /// True when the children show below the row.
    pub expanded: bool,
    /// True when the bead is blocked.
    pub blocked: bool,
    /// True when the bead does not match the filter, but a descendant does.
    pub dimmed: bool,
    /// True when an empty line shows above the row: the row is the first root
    /// of a group, and a root of another group comes before it.
    pub gap_above: bool,
    /// True when the bead is one of the picked beads of the state.
    pub picked: bool,
    /// The marks of the bead, the most urgent first.
    pub marks: Vec<M>,
    /// The most urgent mark of the bead and all its descendants, also the
    /// hidden ones.
    pub most_urgent: Option<M>,
}

#[derive(Debug, Clone)]
struct Node<M> {
    bead: Bead,
    parent: Option<usize>,
    children: Vec<usize>,
    blocked: bool,
    started: Option<DateTime<Utc>>,
    marks: Vec<M>,
    most_urgent: Option<M>,
    matched: bool,
    visible: bool,
}

/// The parent-child tree of one snapshot.
///
/// The structure, the blocked marker and the sort order come from the beads.
/// [`BeadTree::set_filter`] and [`BeadTree::set_marks`] change the visible
/// beads and the roll-up without a new build. [`BeadTree::set_sort`] and
/// [`BeadTree::set_start_times`] change the order of the beads.
#[derive(Debug, Clone)]
pub struct BeadTree<M = ()> {
    nodes: Vec<Node<M>>,
    index: HashMap<BeadId, usize>,
    roots: Vec<usize>,
    /// All nodes, parents before children, in display order.
    preorder: Vec<usize>,
    filter: TreeFilter,
    sort: TreeSort,
    match_count: usize,
}

impl<M: Copy + Ord> BeadTree<M> {
    /// Builds the tree from the beads of one `bd list` call.
    ///
    /// A bead without a parent is a root. A bead whose parent is not in
    /// `beads` is also a root. A parent cycle is cut, so each bead shows once.
    /// When two beads have the same id, the first one is used.
    pub fn build(beads: Vec<Bead>, filter: &TreeFilter, sort: TreeSort, marks: &Marks<M>) -> Self {
        let mut nodes: Vec<Node<M>> = Vec::with_capacity(beads.len());
        let mut index = HashMap::with_capacity(beads.len());
        for bead in beads {
            if index.contains_key(&bead.id) {
                continue;
            }
            index.insert(bead.id.clone(), nodes.len());
            nodes.push(Node {
                bead,
                parent: None,
                children: Vec::new(),
                blocked: false,
                started: None,
                marks: Vec::new(),
                most_urgent: None,
                matched: true,
                visible: true,
            });
        }

        for (i, node) in nodes.iter_mut().enumerate() {
            let parent = node.bead.parent_id().and_then(|p| index.get(p)).copied();
            node.parent = parent.filter(|&p| p != i);
        }
        cut_cycles(&mut nodes);

        let blocked: Vec<bool> = nodes
            .iter()
            .map(|n| is_blocked(&n.bead, &nodes, &index))
            .collect();
        for (node, blocked) in nodes.iter_mut().zip(blocked) {
            node.blocked = blocked;
        }

        let mut roots = Vec::new();
        for i in 0..nodes.len() {
            match nodes[i].parent {
                Some(p) => nodes[p].children.push(i),
                None => roots.push(i),
            }
        }

        let mut tree = Self {
            nodes,
            index,
            roots,
            preorder: Vec::new(),
            filter: filter.clone(),
            sort,
            match_count: 0,
        };
        tree.sort_nodes();
        tree.set_marks(marks);
        tree
    }

    /// Sets the agent start times, then sorts the beads again. Start times
    /// for ids that are not in the tree are ignored.
    pub fn set_start_times(&mut self, starts: &StartTimes) {
        for node in &mut self.nodes {
            node.started = starts.get(&node.bead.id).copied();
        }
        self.sort_nodes();
    }

    /// Sets the sort mode, then sorts the beads again.
    pub fn set_sort(&mut self, sort: TreeSort) {
        self.sort = sort;
        self.sort_nodes();
    }

    /// Sorts the roots and the children of each node, then makes the
    /// preorder again.
    fn sort_nodes(&mut self) {
        let sort = self.sort;
        let nodes = &self.nodes;
        self.roots
            .sort_by(|a, b| compare(sort, &nodes[*a], &nodes[*b]));
        for i in 0..self.nodes.len() {
            let mut children = std::mem::take(&mut self.nodes[i].children);
            children.sort_by(|a, b| compare(sort, &self.nodes[*a], &self.nodes[*b]));
            self.nodes[i].children = children;
        }
        self.preorder.clear();
        let mut stack: Vec<usize> = self.roots.iter().rev().copied().collect();
        while let Some(i) = stack.pop() {
            self.preorder.push(i);
            stack.extend(self.nodes[i].children.iter().rev());
        }
    }

    /// Sets the marks, then calculates the roll-up and the filter again.
    /// Marks for ids that are not in the tree are ignored.
    pub fn set_marks(&mut self, marks: &Marks<M>) {
        for node in &mut self.nodes {
            node.marks = marks.get(&node.bead.id).cloned().unwrap_or_default();
            node.marks.sort_unstable_by(|a, b| b.cmp(a));
        }
        for &i in self.preorder.iter().rev() {
            let node = &self.nodes[i];
            let children = node.children.iter();
            self.nodes[i].most_urgent = children
                .filter_map(|&c| self.nodes[c].most_urgent)
                .chain(node.marks.first().copied())
                .max();
        }
        let filter = std::mem::take(&mut self.filter);
        self.set_filter(&filter);
    }

    /// Applies a new filter.
    pub fn set_filter(&mut self, filter: &TreeFilter) {
        self.filter = filter.clone();
        let query = filter.query.trim();
        let pattern = (!query.is_empty())
            .then(|| Pattern::parse(query, CaseMatching::Smart, Normalization::Smart));
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut haystack = String::new();

        self.match_count = 0;
        for node in &mut self.nodes {
            let marked = !node.marks.is_empty();
            let mut matched = (filter.show_closed
                || node.bead.status != BeadStatus::Closed
                || marked
                || filter.keep.contains(&node.bead.id))
                && (!filter.agents_only || marked);
            if matched && let Some(pattern) = &pattern {
                haystack.clear();
                haystack.push_str(node.bead.id.as_str());
                haystack.push(' ');
                haystack.push_str(&node.bead.title);
                matched = pattern
                    .score(Utf32Str::new(&haystack, &mut buf), &mut matcher)
                    .is_some();
            }
            node.matched = matched;
            self.match_count += usize::from(matched);
        }
        for &i in self.preorder.iter().rev() {
            let visible = self.nodes[i].matched
                || self.nodes[i]
                    .children
                    .iter()
                    .any(|&c| self.nodes[c].visible);
            self.nodes[i].visible = visible;
        }
    }

    /// Returns the current filter.
    pub fn filter(&self) -> &TreeFilter {
        &self.filter
    }

    /// Returns the number of beads that match the filter. Dimmed ancestors do
    /// not count.
    pub fn match_count(&self) -> usize {
        self.match_count
    }

    /// Returns the number of beads in the snapshot.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns true when the snapshot has no beads.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns true when the snapshot has a bead with this id.
    pub fn contains(&self, id: &BeadId) -> bool {
        self.index.contains_key(id)
    }

    /// Returns a bead.
    pub fn bead(&self, id: &BeadId) -> Option<&Bead> {
        self.node(id).map(|n| &n.bead)
    }

    /// Returns all beads, parents before children, in display order.
    pub fn beads(&self) -> impl Iterator<Item = &Bead> + Clone + '_ {
        self.preorder.iter().map(|&i| &self.nodes[i].bead)
    }

    /// Returns the root beads in display order.
    pub fn roots(&self) -> impl Iterator<Item = &BeadId> + '_ {
        self.roots.iter().map(|&i| &self.nodes[i].bead.id)
    }

    /// Returns the parent in the tree. A parent that is not in the snapshot
    /// gives `None`.
    pub fn parent(&self, id: &BeadId) -> Option<&BeadId> {
        let parent = self.node(id)?.parent?;
        Some(&self.nodes[parent].bead.id)
    }

    /// Returns the children in display order, also the hidden ones.
    pub fn children(&self, id: &BeadId) -> impl Iterator<Item = &BeadId> + '_ {
        self.node(id)
            .map(|n| n.children.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|&c| &self.nodes[c].bead.id)
    }

    /// Returns the ancestors, the parent first.
    pub fn ancestors(&self, id: &BeadId) -> Vec<&BeadId> {
        let mut out = Vec::new();
        let mut current = self.index.get(id).and_then(|&i| self.nodes[i].parent);
        while let Some(i) = current {
            out.push(&self.nodes[i].bead.id);
            current = self.nodes[i].parent;
        }
        out
    }

    /// Returns true when the bead is blocked: it has the stored status
    /// `blocked`, or a `blocks` dependency on a bead that is not closed.
    ///
    /// A target that is not in the snapshot, for example `external:...`,
    /// counts as not closed, because `bdm` cannot see its status.
    pub fn is_blocked(&self, id: &BeadId) -> bool {
        self.node(id).is_some_and(|n| n.blocked)
    }

    /// Returns true when the filter shows the bead, as a match or as a dimmed
    /// ancestor.
    pub fn is_visible(&self, id: &BeadId) -> bool {
        self.node(id).is_some_and(|n| n.visible)
    }

    /// Returns the marks of a bead, the most urgent first.
    pub fn marks(&self, id: &BeadId) -> &[M] {
        self.node(id)
            .map(|n| n.marks.as_slice())
            .unwrap_or_default()
    }

    /// Returns the visible rows in display order. A bead shows its children
    /// when `state` has it as expanded, or when the filter is narrowing.
    pub fn rows(&self, state: &TreeState) -> Vec<TreeRow<M>> {
        let force = self.filter.is_narrowing();
        let mut rows = Vec::new();
        let mut last_group = None;
        let mut stack: Vec<(usize, usize)> = self
            .roots
            .iter()
            .rev()
            .filter(|&&i| self.nodes[i].visible)
            .map(|&i| (i, 0))
            .collect();
        while let Some((i, depth)) = stack.pop() {
            let node = &self.nodes[i];
            let has_children = node.children.iter().any(|&c| self.nodes[c].visible);
            let expanded = has_children && (force || state.is_expanded(&node.bead.id));
            let mut gap_above = false;
            if depth == 0 {
                let group = Group::of(node.bead.status);
                gap_above = last_group.is_some_and(|g| g != group);
                last_group = Some(group);
            }
            rows.push(TreeRow {
                id: node.bead.id.clone(),
                depth,
                has_children,
                expanded,
                blocked: node.blocked,
                dimmed: !node.matched,
                gap_above,
                picked: state.is_picked(&node.bead.id),
                marks: node.marks.clone(),
                most_urgent: node.most_urgent,
            });
            if expanded {
                stack.extend(
                    node.children
                        .iter()
                        .rev()
                        .filter(|&&c| self.nodes[c].visible)
                        .map(|&c| (c, depth + 1)),
                );
            }
        }
        rows
    }

    fn node(&self, id: &BeadId) -> Option<&Node<M>> {
        self.index.get(id).map(|&i| &self.nodes[i])
    }

    /// The visible beads in display order, with all beads expanded.
    fn visible_preorder(&self) -> impl Iterator<Item = &BeadId> + '_ {
        self.preorder
            .iter()
            .filter(|&&i| self.nodes[i].visible)
            .map(|&i| &self.nodes[i].bead.id)
    }
}

fn cut_cycles<M>(nodes: &mut [Node<M>]) {
    let n = nodes.len();
    for i in 0..n {
        let mut current = nodes[i].parent;
        let mut steps = 0;
        while let Some(p) = current {
            if p == i {
                nodes[i].parent = None;
                break;
            }
            steps += 1;
            if steps > n {
                break;
            }
            current = nodes[p].parent;
        }
    }
}

fn is_blocked<M>(bead: &Bead, nodes: &[Node<M>], index: &HashMap<BeadId, usize>) -> bool {
    bead.status == BeadStatus::Blocked
        || bead.deps().iter().any(|d| {
            d.kind == DepKind::Blocks
                && d.issue_id == bead.id
                && index
                    .get(&d.depends_on_id)
                    .is_none_or(|&t| nodes[t].bead.status != BeadStatus::Closed)
        })
}

/// The sort groups, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    InProgress,
    /// Each bead that is not in progress and not closed.
    Rest,
    Closed,
}

impl Group {
    fn of(status: BeadStatus) -> Self {
        match status {
            BeadStatus::InProgress => Self::InProgress,
            BeadStatus::Closed => Self::Closed,
            _ => Self::Rest,
        }
    }
}

/// The status order in the [`Group::Rest`] group, for beads with the same
/// priority.
fn rest_rank(status: BeadStatus, blocked: bool) -> u8 {
    match status {
        BeadStatus::Open if !blocked => 0,
        BeadStatus::Open | BeadStatus::Blocked => 1,
        BeadStatus::Deferred => 2,
        _ => 3,
    }
}

/// Orders the beads by group, then by the sort mode. The id decides the rest.
fn compare<M>(sort: TreeSort, a: &Node<M>, b: &Node<M>) -> Ordering {
    let group = Group::of(a.bead.status);
    group
        .cmp(&Group::of(b.bead.status))
        .then_with(|| match sort {
            TreeSort::Default => compare_default(group, a, b),
            TreeSort::Priority => a.bead.priority.cmp(&b.bead.priority),
            TreeSort::Updated => b.bead.updated_at.cmp(&a.bead.updated_at),
            TreeSort::Created => b.bead.created_at.cmp(&a.bead.created_at),
        })
        .then_with(|| a.bead.id.cmp(&b.bead.id))
}

/// The order of two beads of `group` in the sort mode [`TreeSort::Default`].
/// The beads in progress sort by the agent start time, the newest first, and
/// a bead without an agent comes last. The rest sorts by priority, then by
/// status. The closed beads sort by the last change, the oldest first.
fn compare_default<M>(group: Group, a: &Node<M>, b: &Node<M>) -> Ordering {
    match group {
        Group::InProgress => b
            .started
            .cmp(&a.started)
            .then(a.bead.priority.cmp(&b.bead.priority)),
        Group::Rest => a.bead.priority.cmp(&b.bead.priority).then_with(|| {
            rest_rank(a.bead.status, a.blocked).cmp(&rest_rank(b.bead.status, b.blocked))
        }),
        Group::Closed => a.bead.updated_at.cmp(&b.bead.updated_at),
    }
}

/// The expanded beads, the selected bead and the picked beads of a tree
/// view.
///
/// The state keeps bead ids, so it stays valid when a new snapshot gives a
/// new [`BeadTree`]. Each navigation function first calls
/// [`TreeState::sync`].
///
/// The picked beads are a set for an action on more than one bead. A picked
/// bead stays picked when the operator hides it with the filter or collapses
/// its parent. [`TreeState::drop_hidden`] removes the beads that a different
/// change hides. [`TreeState::sync`] removes the beads that are not in the
/// tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeState {
    expanded: HashSet<BeadId>,
    selected: Option<BeadId>,
    selected_row: usize,
    picked: HashSet<BeadId>,
}

impl TreeState {
    /// Makes a state with no expanded bead and no selection.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the selected bead.
    pub fn selected(&self) -> Option<&BeadId> {
        self.selected.as_ref()
    }

    /// Selects a bead. [`TreeState::sync`] corrects the selection when the
    /// bead is not visible. Use [`TreeState::reveal`] to also expand its
    /// ancestors.
    pub fn select(&mut self, id: BeadId) {
        self.selected = Some(id);
    }

    /// Returns true when the bead is expanded.
    pub fn is_expanded(&self, id: &BeadId) -> bool {
        self.expanded.contains(id)
    }

    /// Expands or collapses one bead.
    pub fn set_expanded(&mut self, id: BeadId, expanded: bool) {
        if expanded {
            self.expanded.insert(id);
        } else {
            self.expanded.remove(&id);
        }
    }

    /// Expands all beads that have children.
    pub fn expand_all<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        for node in &tree.nodes {
            if !node.children.is_empty() {
                self.expanded.insert(node.bead.id.clone());
            }
        }
    }

    /// Collapses all beads.
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
    }

    /// Returns true when the bead is picked.
    pub fn is_picked(&self, id: &BeadId) -> bool {
        self.picked.contains(id)
    }

    /// Returns the number of picked beads, the hidden ones included.
    pub fn picked_count(&self) -> usize {
        self.picked.len()
    }

    /// Returns the picked beads in the order of the tree: parents before
    /// children, as with all beads expanded. The beads that the filter hides
    /// are included.
    pub fn picked<M: Copy + Ord>(&self, tree: &BeadTree<M>) -> Vec<BeadId> {
        tree.beads()
            .filter(|bead| self.picked.contains(&bead.id))
            .map(|bead| bead.id.clone())
            .collect()
    }

    /// Returns the picked beads that the filter shows, also those below a
    /// collapsed parent. Give them to [`TreeState::drop_hidden`] after a
    /// change of the tree.
    pub fn picked_shown<M: Copy + Ord>(&self, tree: &BeadTree<M>) -> Vec<BeadId> {
        self.picked
            .iter()
            .filter(|id| tree.is_visible(id))
            .cloned()
            .collect()
    }

    /// Removes the beads of `shown` that the tree does not show now from the
    /// picked beads. `shown` is the result of [`TreeState::picked_shown`]
    /// before the change. Returns the number of beads that left the picked
    /// beads, also those that [`TreeState::sync`] removed after the change.
    pub fn drop_hidden<M: Copy + Ord>(&mut self, tree: &BeadTree<M>, shown: &[BeadId]) -> usize {
        shown
            .iter()
            .filter(|id| !tree.is_visible(id))
            .filter(|id| self.picked.remove(*id) || !tree.contains(id))
            .count()
    }

    /// Picks the selected bead, or removes it from the picked beads when it
    /// is picked. Returns false when no bead is selected.
    pub fn toggle_picked<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) -> bool {
        let Some(row) = self.current_row(tree) else {
            return false;
        };
        if !self.picked.remove(&row.id) {
            self.picked.insert(row.id);
        }
        true
    }

    /// Removes all beads from the picked beads.
    pub fn clear_picked(&mut self) {
        self.picked.clear();
    }

    /// Makes the selection valid for `tree` and returns its row index.
    ///
    /// When the selected bead is not visible, the nearest visible ancestor is
    /// selected. When the bead is gone, the row at the last index is selected.
    /// With no rows, nothing is selected. A picked bead that is not in the
    /// tree leaves the picked beads.
    pub fn sync<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) -> Option<usize> {
        self.sync_rows(tree).1
    }

    /// Moves the selection by `delta` rows, for example a page. The selection
    /// stops at the first and the last row.
    pub fn move_by<M: Copy + Ord>(&mut self, tree: &BeadTree<M>, delta: isize) {
        let (rows, current) = self.sync_rows(tree);
        if let Some(i) = current {
            let target = i.saturating_add_signed(delta).min(rows.len() - 1);
            self.set_row(&rows, target);
        }
    }

    /// Selects the row above.
    pub fn up<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        self.move_by(tree, -1);
    }

    /// Selects the row below.
    pub fn down<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        self.move_by(tree, 1);
    }

    /// Selects the first row.
    pub fn top<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        let (rows, _) = self.sync_rows(tree);
        if !rows.is_empty() {
            self.set_row(&rows, 0);
        }
    }

    /// Selects the last row.
    pub fn bottom<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        let (rows, _) = self.sync_rows(tree);
        if !rows.is_empty() {
            self.set_row(&rows, rows.len() - 1);
        }
    }

    /// Expands the selected bead.
    pub fn expand<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        if let Some(row) = self.current_row(tree)
            && row.has_children
        {
            self.expanded.insert(row.id);
        }
    }

    /// Collapses the selected bead.
    pub fn collapse<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        if let Some(row) = self.current_row(tree) {
            self.expanded.remove(&row.id);
        }
    }

    /// Collapses the selected bead when it shows its children. Otherwise
    /// selects its parent.
    pub fn collapse_or_parent<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        let (rows, current) = self.sync_rows(tree);
        let Some(i) = current else { return };
        let row = &rows[i];
        if row.expanded && !tree.filter().is_narrowing() {
            self.expanded.remove(&row.id);
        } else if let Some(p) = rows[..i].iter().rposition(|r| r.depth + 1 == row.depth) {
            self.set_row(&rows, p);
        }
    }

    /// Expands the selected bead when it is collapsed, and collapses it when
    /// it is expanded.
    pub fn toggle<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) {
        if let Some(row) = self.current_row(tree)
            && row.has_children
            && !self.expanded.remove(&row.id)
        {
            self.expanded.insert(row.id);
        }
    }

    /// Selects the next visible bead with a mark that satisfies `pred`, and
    /// expands its ancestors. The search wraps at the end. Returns false when
    /// no bead matches.
    pub fn next_marked<M: Copy + Ord>(
        &mut self,
        tree: &BeadTree<M>,
        pred: impl Fn(&M) -> bool,
    ) -> bool {
        let order: Vec<&BeadId> = tree.visible_preorder().collect();
        self.find_marked(tree, order, pred)
    }

    /// Selects the previous visible bead with a mark that satisfies `pred`,
    /// and expands its ancestors. The search wraps at the start. Returns false
    /// when no bead matches.
    pub fn prev_marked<M: Copy + Ord>(
        &mut self,
        tree: &BeadTree<M>,
        pred: impl Fn(&M) -> bool,
    ) -> bool {
        let mut order: Vec<&BeadId> = tree.visible_preorder().collect();
        order.reverse();
        self.find_marked(tree, order, pred)
    }

    /// Expands the ancestors of a bead and selects it. Returns false when the
    /// filter hides the bead.
    pub fn reveal<M: Copy + Ord>(&mut self, tree: &BeadTree<M>, id: &BeadId) -> bool {
        if !tree.is_visible(id) {
            return false;
        }
        for ancestor in tree.ancestors(id) {
            self.expanded.insert(ancestor.clone());
        }
        self.selected = Some(id.clone());
        self.sync(tree);
        true
    }

    fn find_marked<M: Copy + Ord>(
        &mut self,
        tree: &BeadTree<M>,
        order: Vec<&BeadId>,
        pred: impl Fn(&M) -> bool,
    ) -> bool {
        let start = self
            .selected
            .as_ref()
            .and_then(|s| order.iter().position(|id| *id == s));
        let len = order.len();
        let first = start.map_or(0, |s| s + 1);
        let found = (0..len)
            .map(|k| order[(first + k) % len])
            .find(|id| tree.marks(id).iter().any(&pred))
            .cloned();
        match found {
            Some(id) => self.reveal(tree, &id),
            None => false,
        }
    }

    fn current_row<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) -> Option<TreeRow<M>> {
        let (mut rows, current) = self.sync_rows(tree);
        current.map(|i| rows.swap_remove(i))
    }

    fn set_row<M>(&mut self, rows: &[TreeRow<M>], i: usize) {
        self.selected = Some(rows[i].id.clone());
        self.selected_row = i;
    }

    fn sync_rows<M: Copy + Ord>(&mut self, tree: &BeadTree<M>) -> (Vec<TreeRow<M>>, Option<usize>) {
        self.picked.retain(|id| tree.contains(id));
        let rows = tree.rows(self);
        if rows.is_empty() {
            self.selected = None;
            self.selected_row = 0;
            return (rows, None);
        }
        let position = |id: &BeadId| rows.iter().position(|r| &r.id == id);
        let found = self.selected.as_ref().and_then(|selected| {
            position(selected).or_else(|| tree.ancestors(selected).into_iter().find_map(position))
        });
        let i = found.unwrap_or_else(|| self.selected_row.min(rows.len() - 1));
        self.set_row(&rows, i);
        (rows, Some(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{bead, dependency};

    fn id(s: &str) -> BeadId {
        BeadId::from(s)
    }

    fn fixture() -> Vec<Bead> {
        let path = format!("{}/tests/fixtures/list.json", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn ids<M>(rows: &[TreeRow<M>]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    fn all_closed() -> TreeFilter {
        TreeFilter {
            show_closed: true,
            ..TreeFilter::default()
        }
    }

    fn child(id: &str, parent: &str) -> Bead {
        let mut b = bead(id, id);
        b.parent = Some(BeadId::from(parent));
        b
    }

    fn with_status(id: &str, status: BeadStatus, priority: u8) -> Bead {
        let mut b = bead(id, id);
        b.status = status;
        b.priority = priority;
        b
    }

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + chrono::TimeDelta::minutes(minute)
    }

    /// A bead with the minutes of its creation and of its last change.
    fn timed(id: &str, status: BeadStatus, priority: u8, created: i64, updated: i64) -> Bead {
        let mut b = with_status(id, status, priority);
        b.created_at = at(created);
        b.updated_at = at(updated);
        b
    }

    fn gaps<M>(rows: &[TreeRow<M>]) -> Vec<&str> {
        rows.iter()
            .filter(|r| r.gap_above)
            .map(|r| r.id.as_str())
            .collect()
    }

    const SORTS: [TreeSort; 4] = [
        TreeSort::Default,
        TreeSort::Priority,
        TreeSort::Updated,
        TreeSort::Created,
    ];

    #[test]
    fn sort_modes_have_names_and_an_order() {
        assert_eq!(TreeSort::default(), TreeSort::Default);
        let names = ["default", "priority", "updated", "created"];
        for (i, (sort, name)) in SORTS.into_iter().zip(names).enumerate() {
            assert_eq!(sort.name(), name);
            assert_eq!(sort.next(), SORTS[(i + 1) % SORTS.len()]);
            let json = format!("\"{name}\"");
            assert_eq!(serde_json::to_string(&sort).unwrap(), json);
            assert_eq!(serde_json::from_str::<TreeSort>(&json).unwrap(), sort);
        }
        assert!(serde_json::from_str::<TreeSort>("\"Priority\"").is_err());
        assert!(serde_json::from_str::<TreeSort>("\"id\"").is_err());
    }

    fn sort_roots() -> Vec<Bead> {
        vec![
            timed("x-a", BeadStatus::InProgress, 2, 10, 50),
            timed("x-b", BeadStatus::InProgress, 1, 30, 40),
            timed("x-c", BeadStatus::InProgress, 0, 20, 60),
            timed("x-d", BeadStatus::Open, 1, 15, 70),
            timed("x-e", BeadStatus::Deferred, 0, 35, 45),
            timed("x-f", BeadStatus::Open, 0, 25, 55),
            timed("x-g", BeadStatus::Closed, 3, 12, 90),
            timed("x-h", BeadStatus::Closed, 1, 32, 80),
            timed("x-i", BeadStatus::Closed, 1, 22, 85),
        ]
    }

    #[test]
    fn each_sort_mode_orders_the_roots_in_the_three_groups() {
        let starts = StartTimes::from([(id("x-a"), at(5)), (id("x-b"), at(9))]);
        let expected = [
            (
                TreeSort::Default,
                [
                    "x-b", "x-a", "x-c", "x-f", "x-e", "x-d", "x-h", "x-i", "x-g",
                ],
            ),
            (
                TreeSort::Priority,
                [
                    "x-c", "x-b", "x-a", "x-e", "x-f", "x-d", "x-h", "x-i", "x-g",
                ],
            ),
            (
                TreeSort::Updated,
                [
                    "x-c", "x-a", "x-b", "x-d", "x-f", "x-e", "x-g", "x-i", "x-h",
                ],
            ),
            (
                TreeSort::Created,
                [
                    "x-b", "x-c", "x-a", "x-e", "x-f", "x-d", "x-h", "x-i", "x-g",
                ],
            ),
        ];
        let mut changed: BeadTree = BeadTree::build(
            sort_roots(),
            &all_closed(),
            TreeSort::Created,
            &Marks::new(),
        );
        changed.set_start_times(&starts);
        for (sort, order) in expected {
            let mut built: BeadTree =
                BeadTree::build(sort_roots(), &all_closed(), sort, &Marks::new());
            built.set_start_times(&starts);
            let rows = built.rows(&TreeState::new());
            assert_eq!(ids(&rows), order, "{sort:?}");
            // The first root of the second and of the third group.
            assert_eq!(gaps(&rows), [order[3], order[6]], "{sort:?}");

            changed.set_sort(sort);
            let rows = changed.rows(&TreeState::new());
            assert_eq!(ids(&rows), order, "set_sort({sort:?})");
            assert_eq!(gaps(&rows), [order[3], order[6]], "set_sort({sort:?})");
            let roots: Vec<&str> = changed.roots().map(BeadId::as_str).collect();
            assert_eq!(roots, order, "set_sort({sort:?})");
        }
    }

    #[test]
    fn each_sort_mode_orders_the_children() {
        let mut beads = vec![
            with_status("x-1", BeadStatus::Open, 2),
            timed("x-1.1", BeadStatus::Closed, 2, 10, 95),
            timed("x-1.2", BeadStatus::Open, 3, 20, 30),
            timed("x-1.3", BeadStatus::InProgress, 2, 30, 20),
            timed("x-1.4", BeadStatus::Open, 1, 15, 10),
            timed("x-1.5", BeadStatus::InProgress, 1, 5, 60),
            timed("x-1.6", BeadStatus::Closed, 0, 50, 70),
        ];
        for b in &mut beads[1..] {
            b.parent = Some(id("x-1"));
        }
        let expected = [
            (
                TreeSort::Default,
                ["x-1.3", "x-1.5", "x-1.4", "x-1.2", "x-1.6", "x-1.1"],
            ),
            (
                TreeSort::Priority,
                ["x-1.5", "x-1.3", "x-1.4", "x-1.2", "x-1.6", "x-1.1"],
            ),
            (
                TreeSort::Updated,
                ["x-1.5", "x-1.3", "x-1.2", "x-1.4", "x-1.1", "x-1.6"],
            ),
            (
                TreeSort::Created,
                ["x-1.3", "x-1.5", "x-1.2", "x-1.4", "x-1.6", "x-1.1"],
            ),
        ];
        let mut tree: BeadTree =
            BeadTree::build(beads, &all_closed(), TreeSort::Default, &Marks::new());
        tree.set_start_times(&StartTimes::from([(id("x-1.3"), at(9))]));
        let mut state = TreeState::new();
        state.expand_all(&tree);
        for (sort, order) in expected {
            tree.set_sort(sort);
            let children: Vec<&str> = tree.children(&id("x-1")).map(BeadId::as_str).collect();
            assert_eq!(children, order, "{sort:?}");
            let rows = tree.rows(&state);
            assert_eq!(ids(&rows)[1..], order, "{sort:?}");
            assert!(gaps(&rows).is_empty(), "{sort:?}: children have no gaps");
        }
    }

    #[test]
    fn the_id_decides_equal_values_in_each_sort_mode() {
        for sort in SORTS {
            let beads = vec![bead("x-10", "ten"), bead("x-2", "two"), bead("x-1", "one")];
            let tree: BeadTree = BeadTree::build(beads, &all_closed(), sort, &Marks::new());
            let roots: Vec<&str> = tree.roots().map(BeadId::as_str).collect();
            assert_eq!(roots, ["x-1", "x-2", "x-10"], "{sort:?}");
        }
    }

    #[test]
    fn start_times_change_the_order_only_in_the_default_sort_mode() {
        let mut tree: BeadTree = BeadTree::build(
            sort_roots(),
            &all_closed(),
            TreeSort::Updated,
            &Marks::new(),
        );
        let updated = ["x-c", "x-a", "x-b"];
        assert_eq!(ids(&tree.rows(&TreeState::new()))[..3], updated);
        tree.set_start_times(&StartTimes::from([(id("x-b"), at(9))]));
        assert_eq!(
            ids(&tree.rows(&TreeState::new()))[..3],
            updated,
            "a new agent run keeps the sort mode"
        );
        tree.set_sort(TreeSort::Default);
        assert_eq!(
            ids(&tree.rows(&TreeState::new()))[..3],
            ["x-b", "x-c", "x-a"],
            "the tree keeps the start times"
        );
    }

    #[test]
    fn selection_stays_on_the_bead_after_a_sort_change() {
        let mut tree: BeadTree = BeadTree::build(
            sort_roots(),
            &all_closed(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        state.select(id("x-d"));
        assert_eq!(state.sync(&tree), Some(5));
        tree.set_sort(TreeSort::Updated);
        assert_eq!(state.sync(&tree), Some(3));
        assert_eq!(state.selected(), Some(&id("x-d")));
    }

    #[test]
    fn sorts_roots_in_three_groups_with_gaps() {
        let mut beads = vec![
            with_status("x-a", BeadStatus::InProgress, 2),
            with_status("x-b", BeadStatus::InProgress, 2),
            with_status("x-c", BeadStatus::InProgress, 0),
            with_status("x-d", BeadStatus::Open, 1),
            with_status("x-e", BeadStatus::Deferred, 0),
            with_status("x-f", BeadStatus::Open, 0),
            with_status("x-g", BeadStatus::Blocked, 0),
            with_status("x-h", BeadStatus::Closed, 1),
            with_status("x-i", BeadStatus::Closed, 0),
        ];
        beads[7].updated_at = at(20);
        beads[8].updated_at = at(10);
        let mut tree: BeadTree =
            BeadTree::build(beads, &all_closed(), TreeSort::Default, &Marks::new());
        tree.set_start_times(&StartTimes::from([(id("x-a"), at(5)), (id("x-b"), at(9))]));
        let rows = tree.rows(&TreeState::new());
        assert_eq!(
            ids(&rows),
            [
                "x-b", "x-a", "x-c", "x-f", "x-g", "x-e", "x-d", "x-i", "x-h"
            ]
        );
        let gaps: Vec<&str> = rows
            .iter()
            .filter(|r| r.gap_above)
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(gaps, ["x-f", "x-i"]);

        tree.set_start_times(&StartTimes::from([(id("x-a"), at(30))]));
        let rows = tree.rows(&TreeState::new());
        assert_eq!(ids(&rows)[..3], ["x-a", "x-c", "x-b"], "no agent: priority");
        assert_eq!(tree.roots().next(), Some(&id("x-a")));
    }

    #[test]
    fn gaps_separate_only_visible_root_groups() {
        let mut beads = vec![
            with_status("x-1", BeadStatus::Open, 2),
            with_status("x-2", BeadStatus::Closed, 2),
            child("x-1.1", "x-1"),
            child("x-1.2", "x-1"),
            child("x-1.3", "x-1"),
        ];
        beads[2].status = BeadStatus::Closed;
        beads[4].status = BeadStatus::InProgress;
        let tree: BeadTree =
            BeadTree::build(beads, &all_closed(), TreeSort::Default, &Marks::new());
        let mut state = TreeState::new();
        state.expand_all(&tree);
        let rows = tree.rows(&state);
        assert_eq!(ids(&rows), ["x-1", "x-1.3", "x-1.2", "x-1.1", "x-2"]);
        let gaps: Vec<bool> = rows.iter().map(|r| r.gap_above).collect();
        assert_eq!(gaps, [false, false, false, false, true]);

        let mut tree = tree;
        tree.set_filter(&TreeFilter::default());
        let rows = tree.rows(&state);
        assert_eq!(ids(&rows), ["x-1", "x-1.3", "x-1.2"]);
        assert!(
            rows.iter().all(|r| !r.gap_above),
            "the closed group is hidden"
        );
    }

    #[test]
    fn builds_hierarchy_and_sorts_real_snapshot() {
        let tree: BeadTree =
            BeadTree::build(fixture(), &all_closed(), TreeSort::Default, &Marks::new());
        assert_eq!(tree.len(), 15);
        let roots: Vec<&str> = tree.roots().map(BeadId::as_str).collect();
        // ws1-nz6 has an external blocker, but its priority comes first.
        assert_eq!(roots, ["ws1-nz6", "ws1-ofc", "ws1-7on", "ws1-eml"]);
        let children: Vec<&str> = tree.children(&id("ws1-ofc")).map(BeadId::as_str).collect();
        assert_eq!(
            children,
            [
                "ws1-ofc.1",
                "ws1-ofc.4",
                "ws1-ofc.5",
                "ws1-ofc.6",
                "ws1-ofc.7",
                "ws1-ofc.8",
                "ws1-ofc.9",
                "ws1-ofc.10",
                "ws1-ofc.2",
                "ws1-ofc.3",
            ]
        );
        assert_eq!(tree.parent(&id("ws1-ofc.1.1")), Some(&id("ws1-ofc.1")));
        assert_eq!(
            tree.ancestors(&id("ws1-ofc.1.1")),
            [&id("ws1-ofc.1"), &id("ws1-ofc")]
        );
        assert_eq!(tree.beads().count(), 15);
    }

    #[test]
    fn blocked_marker_of_real_snapshot() {
        let tree: BeadTree =
            BeadTree::build(fixture(), &all_closed(), TreeSort::Default, &Marks::new());
        assert!(tree.is_blocked(&id("ws1-ofc.2")), "open blocker");
        assert!(tree.is_blocked(&id("ws1-ofc.3")), "stored status blocked");
        assert!(tree.is_blocked(&id("ws1-nz6")), "external blocker");
        assert!(!tree.is_blocked(&id("ws1-ofc")));
        assert!(!tree.is_blocked(&id("ws1-7on")));
        assert!(!tree.is_blocked(&id("missing")));
    }

    #[test]
    fn blocked_marker_rules() {
        let mut closed = bead("x-closed", "closed");
        closed.status = BeadStatus::Closed;
        let mut a = bead("x-a", "a");
        a.dependencies = Some(vec![dependency("x-a", "x-closed", DepKind::Blocks)]);
        let mut b = bead("x-b", "b");
        b.dependencies = Some(vec![dependency("x-b", "x-gone", DepKind::Blocks)]);
        let mut c = bead("x-c", "c");
        c.dependencies = Some(vec![dependency("x-c", "x-a", DepKind::Related)]);
        let tree: BeadTree = BeadTree::build(
            vec![closed, a, b, c],
            &all_closed(),
            TreeSort::Default,
            &Marks::new(),
        );
        assert!(!tree.is_blocked(&id("x-a")), "closed blocker");
        assert!(tree.is_blocked(&id("x-b")), "unknown blocker");
        assert!(!tree.is_blocked(&id("x-c")), "related is not blocking");
    }

    #[test]
    fn orphans_become_roots_and_cycles_are_cut() {
        let orphan = child("x-1", "x-gone");
        let a = child("x-a", "x-b");
        let b = child("x-b", "x-a");
        let tree: BeadTree = BeadTree::build(
            vec![orphan, a, b],
            &all_closed(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        state.expand_all(&tree);
        let rows = tree.rows(&state);
        assert_eq!(ids(&rows), ["x-1", "x-a", "x-b"]);
        assert_eq!(rows[2].depth, 1);
    }

    #[test]
    fn closed_beads_are_hidden_by_default() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        assert!(!tree.is_visible(&id("ws1-eml")));
        assert_eq!(tree.match_count(), 14);
        let rows = tree.rows(&TreeState::new());
        assert_eq!(ids(&rows), ["ws1-nz6", "ws1-ofc", "ws1-7on"]);
        assert!(rows[1].has_children);
        assert!(!rows[1].expanded);
        assert!(rows.iter().all(|r| !r.gap_above), "one group");
    }

    #[test]
    fn closed_parent_of_open_child_is_dimmed() {
        let mut parent = bead("x-1", "parent");
        parent.status = BeadStatus::Closed;
        let tree: BeadTree = BeadTree::build(
            vec![parent, child("x-1.1", "x-1")],
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        state.expand_all(&tree);
        let rows = tree.rows(&state);
        assert_eq!(ids(&rows), ["x-1", "x-1.1"]);
        assert!(rows[0].dimmed);
        assert!(!rows[1].dimmed);
    }

    #[test]
    fn fuzzy_query_keeps_ancestors_dimmed_and_expanded() {
        let filter = TreeFilter {
            query: "grandch".into(),
            ..TreeFilter::default()
        };
        let tree: BeadTree = BeadTree::build(fixture(), &filter, TreeSort::Default, &Marks::new());
        let rows = tree.rows(&TreeState::new());
        assert_eq!(ids(&rows), ["ws1-ofc", "ws1-ofc.1", "ws1-ofc.1.1"]);
        assert_eq!(
            rows.iter().map(|r| r.dimmed).collect::<Vec<_>>(),
            [true, true, false]
        );
        assert!(rows[0].expanded && rows[1].expanded);
        assert_eq!(tree.match_count(), 1);

        let mut tree = tree;
        tree.set_filter(&TreeFilter {
            query: "ws1-nz6".into(),
            ..TreeFilter::default()
        });
        assert_eq!(ids(&tree.rows(&TreeState::new())), ["ws1-nz6"]);
        tree.set_filter(&TreeFilter {
            query: "no such thing".into(),
            ..TreeFilter::default()
        });
        assert!(tree.rows(&TreeState::new()).is_empty());
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    enum Urgency {
        Idle,
        Running,
        Waiting,
    }

    fn sample_marks() -> Marks<Urgency> {
        Marks::from([
            (id("ws1-ofc.1.1"), vec![Urgency::Waiting]),
            (id("ws1-ofc.2"), vec![Urgency::Running]),
            (id("ws1-ofc.4"), vec![Urgency::Idle, Urgency::Running]),
            (id("ws1-eml"), vec![Urgency::Idle]),
            (id("not-in-tree"), vec![Urgency::Waiting]),
        ])
    }

    #[test]
    fn marks_roll_up_to_ancestors() {
        let tree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &sample_marks(),
        );
        assert_eq!(
            tree.marks(&id("ws1-ofc.4")),
            [Urgency::Running, Urgency::Idle]
        );

        // A collapsed bead has the marks of its hidden descendants too.
        let mut state = TreeState::new();
        let collapsed = tree.rows(&state);
        assert_eq!(collapsed[1].id, id("ws1-ofc"));
        assert!(!collapsed[1].expanded);
        assert!(collapsed[1].marks.is_empty());
        assert_eq!(collapsed[1].most_urgent, Some(Urgency::Waiting));

        state.expand_all(&tree);
        let rows = tree.rows(&state);
        let most_urgent = |bead: &str| {
            let row = rows.iter().find(|row| row.id == id(bead));
            row.unwrap().most_urgent
        };
        assert_eq!(most_urgent("ws1-ofc"), Some(Urgency::Waiting));
        assert_eq!(most_urgent("ws1-ofc.1"), Some(Urgency::Waiting));
        assert_eq!(most_urgent("ws1-ofc.1.1"), Some(Urgency::Waiting));
        assert_eq!(most_urgent("ws1-ofc.2"), Some(Urgency::Running));
        assert_eq!(most_urgent("ws1-ofc.4"), Some(Urgency::Running));
        assert_eq!(most_urgent("ws1-ofc.3"), None);
    }

    #[test]
    fn closed_bead_with_mark_stays_visible() {
        let tree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &sample_marks(),
        );
        assert!(tree.is_visible(&id("ws1-eml")));
        let mut tree = tree;
        tree.set_marks(&Marks::new());
        assert!(!tree.is_visible(&id("ws1-eml")));
        // A closed bead in `keep`, for example with an open pull request.
        tree.set_filter(&TreeFilter {
            keep: HashSet::from([id("ws1-eml")]),
            ..TreeFilter::default()
        });
        assert!(tree.is_visible(&id("ws1-eml")));
    }

    #[test]
    fn agents_only_filter() {
        let filter = TreeFilter {
            agents_only: true,
            ..TreeFilter::default()
        };
        let tree = BeadTree::build(fixture(), &filter, TreeSort::Default, &sample_marks());
        let rows = tree.rows(&TreeState::new());
        assert_eq!(
            ids(&rows),
            [
                "ws1-ofc",
                "ws1-ofc.1",
                "ws1-ofc.1.1",
                "ws1-ofc.4",
                "ws1-ofc.2",
                "ws1-eml"
            ]
        );
        let dimmed: Vec<&str> = rows
            .iter()
            .filter(|r| r.dimmed)
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(dimmed, ["ws1-ofc", "ws1-ofc.1"]);
    }

    #[test]
    fn navigation_moves_and_clamps() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        assert_eq!(state.sync(&tree), Some(0));
        assert_eq!(state.selected(), Some(&id("ws1-nz6")));
        state.up(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-nz6")));
        state.down(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-ofc")));
        state.bottom(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-7on")));
        state.down(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-7on")));
        state.top(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-nz6")));
        state.move_by(&tree, 10);
        assert_eq!(state.selected(), Some(&id("ws1-7on")));
        state.move_by(&tree, -10);
        assert_eq!(state.selected(), Some(&id("ws1-nz6")));
    }

    #[test]
    fn expand_collapse_and_parent() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        state.down(&tree);
        state.expand(&tree);
        assert!(state.is_expanded(&id("ws1-ofc")));
        assert_eq!(tree.rows(&state).len(), 13);
        state.down(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-ofc.1")));
        state.toggle(&tree);
        assert_eq!(tree.rows(&state)[3].id, id("ws1-ofc.1.1"));
        state.down(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-ofc.1.1")));
        state.collapse_or_parent(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-ofc.1")));
        state.collapse_or_parent(&tree);
        assert!(!state.is_expanded(&id("ws1-ofc.1")));
        assert_eq!(state.selected(), Some(&id("ws1-ofc.1")));
        state.collapse_or_parent(&tree);
        assert_eq!(state.selected(), Some(&id("ws1-ofc")));
        state.collapse(&tree);
        assert_eq!(tree.rows(&state).len(), 3);
        state.toggle(&tree);
        assert!(state.is_expanded(&id("ws1-ofc")));
        state.toggle(&tree);
        assert!(!state.is_expanded(&id("ws1-ofc")));
        state.down(&tree);
        state.expand(&tree);
        assert!(!state.is_expanded(&id("ws1-7on")), "a leaf does not expand");
    }

    #[test]
    fn state_survives_rebuild() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        state.down(&tree);
        state.expand(&tree);
        state.move_by(&tree, 5);
        assert_eq!(state.selected(), Some(&id("ws1-ofc.7")));

        let mut beads = fixture();
        beads.reverse();
        beads.push(child("ws1-ofc.0", "ws1-ofc"));
        let tree: BeadTree = BeadTree::build(
            beads,
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        assert_eq!(state.sync(&tree), Some(7));
        assert_eq!(state.selected(), Some(&id("ws1-ofc.7")));
        assert!(state.is_expanded(&id("ws1-ofc")));
    }

    #[test]
    fn selection_recovers_when_bead_disappears() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        state.down(&tree);
        state.expand(&tree);
        state.move_by(&tree, 5);
        assert_eq!(state.selected(), Some(&id("ws1-ofc.7")));

        let beads: Vec<Bead> = fixture()
            .into_iter()
            .filter(|b| b.id != id("ws1-ofc.7"))
            .collect();
        let tree: BeadTree = BeadTree::build(
            beads,
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        assert_eq!(state.sync(&tree), Some(6));
        assert_eq!(state.selected(), Some(&id("ws1-ofc.8")));

        let empty: BeadTree = BeadTree::build(
            Vec::new(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        assert_eq!(state.sync(&empty), None);
        assert_eq!(state.selected(), None);
    }

    #[test]
    fn hidden_selection_moves_to_visible_ancestor() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        assert!(state.reveal(&tree, &id("ws1-ofc.1.1")));
        assert!(state.is_expanded(&id("ws1-ofc.1")));
        assert_eq!(state.sync(&tree), Some(3));
        state.collapse_all();
        assert_eq!(state.sync(&tree), Some(1));
        assert_eq!(state.selected(), Some(&id("ws1-ofc")));
        assert!(
            !state.reveal(&tree, &id("ws1-eml")),
            "closed bead is hidden"
        );
    }

    fn picked_rows<M>(rows: &[TreeRow<M>]) -> Vec<&str> {
        rows.iter()
            .filter(|r| r.picked)
            .map(|r| r.id.as_str())
            .collect()
    }

    #[test]
    fn toggle_picked_adds_and_removes_the_selected_bead() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        assert_eq!(state.picked_count(), 0);
        assert!(state.toggle_picked(&tree), "the first row is selected");
        assert!(state.is_picked(&id("ws1-nz6")));
        assert_eq!(state.selected(), Some(&id("ws1-nz6")), "no move");
        state.bottom(&tree);
        assert!(state.toggle_picked(&tree));
        assert_eq!(state.picked_count(), 2);
        assert_eq!(picked_rows(&tree.rows(&state)), ["ws1-nz6", "ws1-7on"]);

        assert!(state.toggle_picked(&tree));
        assert!(!state.is_picked(&id("ws1-7on")), "the second toggle");
        assert_eq!(picked_rows(&tree.rows(&state)), ["ws1-nz6"]);
        state.clear_picked();
        assert_eq!(state.picked_count(), 0);
        assert!(picked_rows(&tree.rows(&state)).is_empty());

        let empty: BeadTree = BeadTree::build(
            Vec::new(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        assert!(!state.toggle_picked(&empty), "no row");
    }

    #[test]
    fn picked_beads_are_in_the_order_of_the_tree() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        // The picks come in the opposite order of the tree.
        for bead in ["ws1-7on", "ws1-ofc.2", "ws1-ofc.1.1", "ws1-ofc", "ws1-nz6"] {
            assert!(state.reveal(&tree, &id(bead)));
            assert!(state.toggle_picked(&tree));
        }
        assert_eq!(
            state.picked(&tree),
            [
                id("ws1-nz6"),
                id("ws1-ofc"),
                id("ws1-ofc.1.1"),
                id("ws1-ofc.2"),
                id("ws1-7on")
            ]
        );
    }

    #[test]
    fn picked_beads_stay_after_a_collapse_a_filter_and_a_rebuild() {
        let mut tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        for bead in ["ws1-ofc.1.1", "ws1-7on"] {
            assert!(state.reveal(&tree, &id(bead)));
            assert!(state.toggle_picked(&tree));
        }
        let picked = [id("ws1-ofc.1.1"), id("ws1-7on")];

        state.collapse_all();
        assert_eq!(state.sync(&tree), Some(2));
        assert_eq!(picked_rows(&tree.rows(&state)), ["ws1-7on"]);
        assert_eq!(state.picked(&tree), picked, "a collapsed parent");

        tree.set_filter(&TreeFilter {
            query: "ws1-nz6".into(),
            ..TreeFilter::default()
        });
        state.sync(&tree);
        assert!(picked_rows(&tree.rows(&state)).is_empty());
        assert_eq!(state.picked(&tree), picked, "the filter hides the beads");
        assert_eq!(state.picked_count(), 2);

        let mut beads = fixture();
        beads.reverse();
        let tree: BeadTree = BeadTree::build(
            beads,
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        state.sync(&tree);
        assert_eq!(state.picked(&tree), picked, "a new snapshot");
    }

    #[test]
    fn a_picked_bead_that_is_gone_leaves_the_picked_beads() {
        let tree: BeadTree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        let mut state = TreeState::new();
        for bead in ["ws1-nz6", "ws1-7on"] {
            assert!(state.reveal(&tree, &id(bead)));
            assert!(state.toggle_picked(&tree));
        }
        let beads: Vec<Bead> = fixture()
            .into_iter()
            .filter(|b| b.id != id("ws1-7on"))
            .collect();
        let tree: BeadTree = BeadTree::build(
            beads,
            &TreeFilter::default(),
            TreeSort::Default,
            &Marks::new(),
        );
        state.sync(&tree);
        assert_eq!(state.picked_count(), 1);
        assert_eq!(state.picked(&tree), [id("ws1-nz6")]);
    }

    #[test]
    fn a_picked_bead_that_a_change_hides_leaves_the_picked_beads() {
        let build = |beads: Vec<Bead>| -> BeadTree {
            BeadTree::build(
                beads,
                &TreeFilter::default(),
                TreeSort::Default,
                &Marks::new(),
            )
        };
        let tree = build(fixture());
        let mut state = TreeState::new();
        for bead in ["ws1-nz6", "ws1-ofc.1.1", "ws1-7on"] {
            assert!(state.reveal(&tree, &id(bead)));
            assert!(state.toggle_picked(&tree));
        }
        state.collapse_all();
        let shown = state.picked_shown(&tree);
        assert_eq!(shown.len(), 3, "a collapsed parent does not hide a bead");

        // One bead closes, and one bead is gone.
        let mut beads = fixture();
        beads.retain(|b| b.id != id("ws1-7on"));
        for bead in &mut beads {
            if bead.id == id("ws1-nz6") {
                bead.status = BeadStatus::Closed;
            }
        }
        let tree = build(beads);
        let mut synced = state.clone();
        synced.sync(&tree);
        for mut state in [state, synced] {
            assert_eq!(state.drop_hidden(&tree, &shown), 2);
            assert_eq!(state.picked(&tree), [id("ws1-ofc.1.1")]);
            assert_eq!(state.picked_count(), 1);
        }
    }

    #[test]
    fn jump_to_marked_rows() {
        let tree = BeadTree::build(
            fixture(),
            &TreeFilter::default(),
            TreeSort::Default,
            &sample_marks(),
        );
        let mut state = TreeState::new();
        state.sync(&tree);
        let busy = |m: &Urgency| *m >= Urgency::Running;
        assert!(state.next_marked(&tree, busy));
        assert_eq!(state.selected(), Some(&id("ws1-ofc.1.1")));
        assert!(state.is_expanded(&id("ws1-ofc.1")), "ancestors expand");
        assert!(state.next_marked(&tree, busy));
        assert_eq!(state.selected(), Some(&id("ws1-ofc.4")));
        assert!(state.next_marked(&tree, busy));
        assert_eq!(state.selected(), Some(&id("ws1-ofc.2")));
        assert!(state.next_marked(&tree, busy), "wraps at the end");
        assert_eq!(state.selected(), Some(&id("ws1-ofc.1.1")));
        assert!(state.prev_marked(&tree, busy), "wraps at the start");
        assert_eq!(state.selected(), Some(&id("ws1-ofc.2")));
        assert!(!state.next_marked(&tree, |m| *m > Urgency::Waiting));
    }
}
