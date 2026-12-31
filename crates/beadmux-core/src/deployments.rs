//! The deployments of a project on a hosting service.
//!
//! This module has only the model, and it names no hosting service. A
//! source gives the deployments: [`crate::vercel`] reads them from the
//! Vercel CLI. The text of a deployment comes from the hosting service, so
//! it is untrusted text: a source removes the control characters before it
//! makes a [`Deployment`].

use chrono::{DateTime, Utc};

/// The state of a deployment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeploymentState {
    /// The build waits for its start.
    Queued,
    /// The build starts.
    Initializing,
    /// The build runs.
    Building,
    /// The build ended without an error.
    Ready,
    /// The build failed.
    Error,
    /// The build stopped before its end.
    Cancelled,
    /// A state that `bdm` does not know, with its text.
    Other(String),
}

impl DeploymentState {
    /// True while the build did not end: queued, initializing and building.
    pub fn in_progress(&self) -> bool {
        matches!(self, Self::Queued | Self::Initializing | Self::Building)
    }
}

/// The environment of a deployment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Environment {
    Production,
    Preview,
    /// A custom environment, with its name.
    Custom(String),
}

/// One deployment of a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    pub id: String,
    /// The URL of the deployment, with the scheme.
    pub url: String,
    /// The name of the project on the hosting service.
    pub project: String,
    pub state: DeploymentState,
    pub environment: Environment,
    /// This deployment is the current production deployment.
    pub current: bool,
    pub created_at: DateTime<Utc>,
    /// The start of the build. `None` when the build did not start.
    pub building_at: Option<DateTime<Utc>>,
    /// The time when the deployment became ready.
    pub ready_at: Option<DateTime<Utc>>,
    /// The git branch of the commit.
    pub branch: Option<String>,
    /// The URL of the branch, with the scheme. It always shows the newest
    /// deployment of the branch.
    pub branch_url: Option<String>,
    /// The full id of the git commit.
    pub commit: Option<String>,
    /// The first line of the commit message.
    pub commit_subject: Option<String>,
    /// The number of the pull request of the branch.
    pub pull_request: Option<u64>,
    /// The user name of the creator.
    pub creator: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_that_did_not_end_is_in_progress() {
        for state in [
            DeploymentState::Queued,
            DeploymentState::Initializing,
            DeploymentState::Building,
        ] {
            assert!(state.in_progress(), "{state:?}");
        }
        for state in [
            DeploymentState::Ready,
            DeploymentState::Error,
            DeploymentState::Cancelled,
            DeploymentState::Other("BLOCKED".to_owned()),
        ] {
            assert!(!state.in_progress(), "{state:?}");
        }
    }
}
