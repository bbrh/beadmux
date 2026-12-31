//! The courses that `bdm` has. The operator can start them or save a copy
//! under a new name. [`Course::from_linear`] adds the import from Linear.

use super::catalog::Fact;
use super::model::{Course, Exhausted, FailureRules, NavpointDef, Response};

/// How many corrections one navpoint can ask for.
const CORRECTIONS: u32 = 3;
/// How many times a remote action starts again.
const REMOTE_RETRIES: u32 = 3;

/// All examples.
pub fn all() -> Vec<Course> {
    vec![
        local(),
        ci_before_pr(),
        draft_pr_before_ci(),
        requirements(),
    ]
}

/// Implements and verifies on the machine. It publishes nothing.
pub fn local() -> Course {
    let mut course = Course::new("Local implementation", [Fact::Bead]);
    add_local(&mut course);
    course
}

/// Pushes the branch, waits for its CI and then opens the pull request. It
/// needs a CI that runs for a push of the branch.
pub fn ci_before_pr() -> Course {
    let mut course = Course::new("Branch CI before PR", [Fact::Bead, Fact::Target]);
    let implement = add_local(&mut course);
    add(&mut course, "push-branch", remote(Response::Ask));
    add(&mut course, "check-ci", remote(correct(&implement)));
    add(&mut course, "open-pr", remote(Response::Ask));
    course
}

/// Opens a draft pull request, waits for its CI and then marks it as ready.
pub fn draft_pr_before_ci() -> Course {
    let mut course = Course::new("Draft PR before CI", [Fact::Bead, Fact::Target]);
    let implement = add_local(&mut course);
    add(&mut course, "push-branch", remote(Response::Ask));
    add(&mut course, "open-draft-pr", remote(Response::Ask));
    add(&mut course, "check-ci", remote(correct(&implement)));
    add(&mut course, "mark-ready", remote(Response::Ask));
    course
}

/// Reads the bead and asks the operator until its requirements are clear. It
/// starts no worker.
pub fn requirements() -> Course {
    let mut course = Course::new("Check requirements", [Fact::Bead]);
    add(&mut course, "read-bead", FailureRules::default());
    course
}

/// Adds the navpoints on the machine. Returns the id of the implementation.
fn add_local(course: &mut Course) -> String {
    add(course, "read-bead", FailureRules::default());
    let implement = add(course, "implement", FailureRules::default());
    for action in ["verify-completeness", "run-tests"] {
        let rules = FailureRules {
            defect: correct(&implement),
            ..FailureRules::default()
        };
        add(course, action, rules);
    }
    implement
}

fn add(course: &mut Course, action: &str, rules: FailureRules) -> String {
    course.insert(usize::MAX, NavpointDef::plain(action), rules)
}

fn correct(implement: &str) -> Response {
    Response::ReturnTo {
        navpoint: implement.to_owned(),
        times: Some(CORRECTIONS),
    }
}

fn remote(defect: Response) -> FailureRules {
    FailureRules {
        defect,
        trouble: Response::Retry {
            times: Some(REMOTE_RETRIES),
        },
        exhausted: Exhausted::Ask,
    }
}
