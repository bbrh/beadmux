//! The catalog of the actions. It is a part of the program: a file, a bead or
//! an agent cannot add an action.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// A thing that an action needs or gives. A definition has only the kind of
/// the fact. The value belongs to one voyage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Fact {
    /// The key of one Linear issue.
    LinearIssue,
    /// The bead of the voyage.
    Bead,
    /// The branch that the work is for, for example `main`.
    Target,
    /// The requirements of the bead are clear.
    Requirements,
    /// The commit with the work.
    Commit,
    /// The evidence that the commit has all that the bead asks for.
    Completeness,
    /// The evidence of the configured checks on the commit.
    Tests,
    /// The commit is on the remote.
    PushedCommit,
    /// The evidence of the CI checks on the pushed commit.
    Ci,
    /// A draft pull request.
    DraftPullRequest,
    /// A pull request that is ready for a review.
    PullRequest,
}

impl Fact {
    /// All facts.
    pub const ALL: [Self; 11] = [
        Self::LinearIssue,
        Self::Bead,
        Self::Target,
        Self::Requirements,
        Self::Commit,
        Self::Completeness,
        Self::Tests,
        Self::PushedCommit,
        Self::Ci,
        Self::DraftPullRequest,
        Self::PullRequest,
    ];

    /// The fact that this fact is about. A new value of that fact makes this
    /// fact stale. A pull request stays when the commit changes.
    pub fn about(self) -> Option<Self> {
        match self {
            Self::LinearIssue | Self::Bead | Self::Target => None,
            Self::Requirements | Self::Commit | Self::DraftPullRequest | Self::PullRequest => {
                Some(Self::Bead)
            }
            Self::Completeness | Self::Tests | Self::PushedCommit => Some(Self::Commit),
            Self::Ci => Some(Self::PushedCommit),
        }
    }

    /// True when a new value of `other` makes this fact stale.
    pub fn depends_on(self, other: Self) -> bool {
        self.about()
            .is_some_and(|about| about == other || about.depends_on(other))
    }
}

impl fmt::Display for Fact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LinearIssue => "a Linear issue",
            Self::Bead => "a bead",
            Self::Target => "a target branch",
            Self::Requirements => "clear requirements",
            Self::Commit => "a commit",
            Self::Completeness => "a completeness result",
            Self::Tests => "a test result",
            Self::PushedCommit => "a pushed commit",
            Self::Ci => "a CI result",
            Self::DraftPullRequest => "a draft pull request",
            Self::PullRequest => "a pull request",
        })
    }
}

/// The task of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Reads the bead and changes nothing.
    Reader,
    /// Changes the code on the session branch.
    Worker,
    /// Reads the work. It is never the session that did the work.
    Reviewer,
}

/// Who executes an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Executor {
    /// `bdm` itself.
    Bdm,
    /// An agent session.
    Agent(Role),
    /// The configured checks (`[[delegate.checks]]`).
    Checks,
}

/// What an action does outside the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Effect {
    /// Nothing.
    Local,
    /// It reads a remote service.
    ReadsRemote,
    /// It writes to a remote service. The operator must permit it for each
    /// voyage. A definition cannot hold this permission.
    Publishes,
}

/// The identity of an action in the code. The runner has one implementation
/// for each kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionKind {
    ImportLinear,
    ReadBead,
    Implement,
    VerifyCompleteness,
    RunTests,
    PushBranch,
    CheckCi,
    OpenPullRequest,
    OpenDraftPullRequest,
    MarkReady,
}

/// The module that does the real work of an action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Adapter {
    /// [`super::intake`].
    Intake,
    /// [`super::worker`].
    Worker,
    /// [`super::verify`].
    Verifier,
    /// [`super::publish`].
    Publisher,
}

/// One action of the catalog.
#[derive(Debug, PartialEq, Eq)]
pub struct Action {
    /// The identity in the code.
    pub kind: ActionKind,
    /// The name in a definition file. It never changes.
    pub id: &'static str,
    /// The name for the operator.
    pub title: &'static str,
    /// What the action does.
    pub summary: &'static str,
    /// Who executes it.
    pub executor: Executor,
    /// What it does outside the machine.
    pub effect: Effect,
    /// The facts that must be there before the action starts.
    pub needs: &'static [Fact],
    /// The facts that the action uses when they are there.
    pub uses: &'static [Fact],
    /// The facts that a success gives.
    pub gives: &'static [Fact],
    /// The time limit of one attempt when the navpoint gives none.
    pub timeout_minutes: u32,
}

impl Action {
    /// The adapter of the real action. `None`: it runs only in a simulation.
    pub fn adapter(&self) -> Option<Adapter> {
        match self.kind {
            ActionKind::ImportLinear | ActionKind::ReadBead => Some(Adapter::Intake),
            ActionKind::Implement => Some(Adapter::Worker),
            ActionKind::VerifyCompleteness | ActionKind::RunTests => Some(Adapter::Verifier),
            ActionKind::PushBranch
            | ActionKind::OpenPullRequest
            | ActionKind::OpenDraftPullRequest => Some(Adapter::Publisher),
            _ => None,
        }
    }

    /// True when `bdm` can run the action outside a simulation.
    pub fn is_available(&self) -> bool {
        self.adapter().is_some()
    }

    /// The facts after a success: the new ones, without the facts that are
    /// stale now.
    pub fn after_success(&self, before: &BTreeSet<Fact>) -> BTreeSet<Fact> {
        let mut after = self.after_failure(before);
        after.extend(self.gives);
        after
    }

    /// The facts that are sure after a failure. The action can have changed
    /// what it gives, for example the commit.
    pub fn after_failure(&self, before: &BTreeSet<Fact>) -> BTreeSet<Fact> {
        let stale = |fact: Fact| {
            let mut gives = self.gives.iter();
            gives.any(|&given| fact == given || fact.depends_on(given))
        };
        before.iter().copied().filter(|&f| !stale(f)).collect()
    }
}

/// All actions, in the usual order of a course.
pub static ACTIONS: &[Action] = &[
    Action {
        kind: ActionKind::ImportLinear,
        id: "import-linear",
        title: "Import from Linear",
        summary: "Finds or makes the one bead of a Linear issue.",
        executor: Executor::Bdm,
        effect: Effect::ReadsRemote,
        needs: &[Fact::LinearIssue],
        uses: &[],
        gives: &[Fact::Bead],
        timeout_minutes: 5,
    },
    Action {
        kind: ActionKind::ReadBead,
        id: "read-bead",
        title: "Read bead",
        summary: "Finds requirements of the bead that are missing or not clear.",
        executor: Executor::Agent(Role::Reader),
        effect: Effect::Local,
        needs: &[Fact::Bead],
        uses: &[],
        gives: &[Fact::Requirements],
        timeout_minutes: 15,
    },
    Action {
        kind: ActionKind::Implement,
        id: "implement",
        title: "Implement",
        summary: "Does the work of the bead, or a correction, on the session branch.",
        executor: Executor::Agent(Role::Worker),
        effect: Effect::Local,
        needs: &[Fact::Bead],
        uses: &[Fact::Requirements, Fact::Commit],
        gives: &[Fact::Commit],
        timeout_minutes: 240,
    },
    Action {
        kind: ActionKind::VerifyCompleteness,
        id: "verify-completeness",
        title: "Verify completeness",
        summary: "A fresh agent compares the commit with the acceptance criteria of the bead.",
        executor: Executor::Agent(Role::Reviewer),
        effect: Effect::Local,
        needs: &[Fact::Bead, Fact::Commit],
        uses: &[Fact::Requirements],
        gives: &[Fact::Completeness],
        timeout_minutes: 60,
    },
    Action {
        kind: ActionKind::RunTests,
        id: "run-tests",
        title: "Run tests",
        summary: "Runs the configured checks on the commit.",
        executor: Executor::Checks,
        effect: Effect::Local,
        needs: &[Fact::Commit],
        uses: &[Fact::Bead],
        gives: &[Fact::Tests],
        timeout_minutes: 240,
    },
    Action {
        kind: ActionKind::PushBranch,
        id: "push-branch",
        title: "Push branch",
        summary: "Pushes the verified commit on its own branch.",
        executor: Executor::Bdm,
        effect: Effect::Publishes,
        needs: &[
            Fact::Bead,
            Fact::Target,
            Fact::Commit,
            Fact::Completeness,
            Fact::Tests,
        ],
        uses: &[],
        gives: &[Fact::PushedCommit],
        timeout_minutes: 10,
    },
    Action {
        kind: ActionKind::CheckCi,
        id: "check-ci",
        title: "Check CI",
        summary: "Waits for the required CI checks of the pushed commit.",
        executor: Executor::Bdm,
        effect: Effect::ReadsRemote,
        needs: &[Fact::PushedCommit],
        uses: &[Fact::DraftPullRequest, Fact::PullRequest],
        gives: &[Fact::Ci],
        timeout_minutes: 120,
    },
    Action {
        kind: ActionKind::OpenPullRequest,
        id: "open-pr",
        title: "Open PR",
        summary: "Opens or updates one pull request after CI passed.",
        executor: Executor::Bdm,
        effect: Effect::Publishes,
        needs: &[
            Fact::Bead,
            Fact::Target,
            Fact::Completeness,
            Fact::Tests,
            Fact::PushedCommit,
            Fact::Ci,
        ],
        uses: &[],
        gives: &[Fact::PullRequest],
        timeout_minutes: 10,
    },
    Action {
        kind: ActionKind::OpenDraftPullRequest,
        id: "open-draft-pr",
        title: "Open draft PR",
        summary: "Opens or updates one draft pull request, so that its CI can start.",
        executor: Executor::Bdm,
        effect: Effect::Publishes,
        needs: &[
            Fact::Bead,
            Fact::Target,
            Fact::Completeness,
            Fact::Tests,
            Fact::PushedCommit,
        ],
        uses: &[],
        gives: &[Fact::DraftPullRequest],
        timeout_minutes: 10,
    },
    Action {
        kind: ActionKind::MarkReady,
        id: "mark-ready",
        title: "Mark PR ready",
        summary: "Marks the draft pull request as ready after CI passed.",
        executor: Executor::Bdm,
        effect: Effect::Publishes,
        needs: &[
            Fact::Completeness,
            Fact::Tests,
            Fact::PushedCommit,
            Fact::Ci,
            Fact::DraftPullRequest,
        ],
        uses: &[],
        gives: &[Fact::PullRequest],
        timeout_minutes: 10,
    },
];

/// The action with this id.
pub fn find(id: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|action| action.id == id)
}
