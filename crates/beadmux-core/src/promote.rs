//! The promotion of the work of a bead (ARCHITECTURE 8.25): how far the
//! finished work goes without a question to the operator.
//!
//! The settings give an ordered list of stages, each with a branch. A bead
//! names the last stage of its work in its custom metadata, and it can name
//! a feature branch. A bead without a value gets the value of its nearest
//! ancestor with one.
//!
//! The metadata is not trusted: an agent can write it with `bd`. A value
//! that is not valid never gives a stage. It gives [`PromoteTo::None`], and
//! it also hides the value of an ancestor.

use std::fmt;

use beadmux_beads::{Bead, BeadId};
use serde::{Deserialize, Serialize};

use crate::worktree::{BranchRule, is_valid_review_branch_name};

/// The metadata key of the last stage.
pub const PROMOTE_KEY: &str = "bdm_promote";
/// The metadata key of the feature branch.
pub const FEATURE_BRANCH_KEY: &str = "bdm_feature_branch";

/// The value of [`PROMOTE_KEY`] for [`PromoteTo::None`].
pub const NONE: &str = "none";
/// The value of [`PROMOTE_KEY`] for [`PromoteTo::Review`].
pub const REVIEW: &str = "review";
/// The choice of the operator that removes the value of the bead. It is not
/// a value of the metadata.
pub const INHERIT: &str = "inherit";

/// Names that a stage cannot have. `bd` stores the last three as JSON
/// values, not as texts.
const RESERVED: [&str; 6] = [NONE, REVIEW, INHERIT, "true", "false", "null"];
/// The highest number of bytes of a stage name.
const NAME_MAX: usize = 32;
/// The directory of the session branches.
const SESSION_BRANCHES: &str = "bead/";

/// The `[promote]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromoteConfig {
    /// The stages, from the first to the last. The work gets to a stage
    /// from the stage before it. A project file replaces the whole list.
    pub stages: Vec<Stage>,
}

/// One stage of [`PromoteConfig::stages`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stage {
    /// The name, for example `development`. The beads contain it.
    pub name: String,
    /// The branch, for example `develop`.
    pub branch: String,
    /// How the work gets to the branch.
    #[serde(default)]
    pub via: Via,
}

/// How the work gets to the branch of a stage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    /// A pull request.
    #[default]
    Pr,
    /// A merge without a pull request.
    Merge,
}

impl fmt::Display for Via {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pr => "pull request",
            Self::Merge => "merge",
        })
    }
}

impl PromoteConfig {
    /// The keys of the section.
    pub(crate) const KEYS: &'static [&'static str] = &["stages"];
    /// The keys of one stage.
    pub(crate) const STAGE_KEYS: &'static [&'static str] = &["name", "branch", "via"];

    /// The stage with this name.
    pub fn stage(&self, name: &str) -> Option<&Stage> {
        self.stages.iter().find(|stage| stage.name == name)
    }

    /// The values that a bead can have: `none`, `review` and the stages.
    pub fn choices(&self) -> impl Iterator<Item = &str> {
        [NONE, REVIEW]
            .into_iter()
            .chain(self.stages.iter().map(|stage| stage.name.as_str()))
    }

    /// Returns the key and the problem of the first value that is not valid.
    pub(crate) fn check(&self) -> std::result::Result<(), (&'static str, String)> {
        const KEY: &str = "promote.stages";
        for (i, stage) in self.stages.iter().enumerate() {
            let Stage { name, branch, .. } = stage;
            if RESERVED.contains(&name.as_str()) {
                return Err((KEY, format!("a stage cannot have the name {name:?}")));
            }
            if !is_valid_stage_name(name) {
                return Err((
                    KEY,
                    format!(
                        "the stage name {name:?} is not valid: use a lowercase letter, then \
                         lowercase letters, digits, - and _, {NAME_MAX} characters or fewer"
                    ),
                ));
            }
            check_target(branch)
                .map_err(|reason| (KEY, format!("the branch of the stage {name:?}: {reason}")))?;
            let before = self.stages.iter().take(i);
            for other in before {
                if other.name == *name {
                    return Err((KEY, format!("two stages have the name {name:?}")));
                }
                if other.branch == *branch {
                    return Err((KEY, format!("two stages have the branch {branch:?}")));
                }
            }
        }
        Ok(())
    }

    /// Checks a value for [`PROMOTE_KEY`].
    pub fn check_promote(&self, value: &str) -> Result<(), String> {
        if self.choices().any(|choice| choice == value) {
            return Ok(());
        }
        let choices: Vec<&str> = self.choices().collect();
        Err(format!(
            "{value:?} is not a stage. The choices are {}",
            choices.join(", ")
        ))
    }

    /// Checks a value for [`FEATURE_BRANCH_KEY`].
    pub fn check_feature_branch(&self, branch: &str) -> Result<(), String> {
        check_target(branch)?;
        if let Some(stage) = self.stages.iter().find(|stage| stage.branch == branch) {
            return Err(format!(
                "{branch:?} is the branch of the stage {}",
                stage.name
            ));
        }
        // `bd` stores such a text as a JSON value, for example `1.10` as 1.1.
        if serde_json::from_str::<serde_json::Value>(branch).is_ok() {
            return Err(format!(
                "bd cannot store {branch:?} as a text. Use a name with a prefix, for example \
                 release/{branch}"
            ));
        }
        Ok(())
    }

    /// The promotion of a bead. `chain` gives the bead, then its ancestors
    /// from the parent to the root.
    pub fn resolve<'a>(&self, chain: impl IntoIterator<Item = &'a Bead>) -> Promotion {
        let mut to = None;
        let mut feature_branch = None;
        for (depth, bead) in chain.into_iter().enumerate() {
            let from = (depth > 0).then(|| bead.id.clone());
            let value = |key: &str| bead.metadata.get(key).cloned();
            if to.is_none() {
                to = value(PROMOTE_KEY).map(|value| Setting {
                    error: self.check_promote(&value).err(),
                    value,
                    from: from.clone(),
                });
            }
            if feature_branch.is_none() {
                feature_branch = value(FEATURE_BRANCH_KEY).map(|value| Setting {
                    error: self.check_feature_branch(&value).err(),
                    value,
                    from,
                });
            }
        }
        Promotion { to, feature_branch }
    }
}

/// One value of the metadata, from the bead or from an ancestor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// The value as the metadata has it. It is untrusted text.
    pub value: String,
    /// The ancestor that has the value. `None`: the bead has it.
    pub from: Option<BeadId>,
    /// Why the value is not valid.
    pub error: Option<String>,
}

impl Setting {
    fn valid(&self) -> Option<&str> {
        self.error.is_none().then_some(self.value.as_str())
    }
}

/// The last stage of the work of a bead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromoteTo {
    /// The work stays on the session branch and waits for the operator.
    None,
    /// The work goes to this feature branch and waits for the review of the
    /// operator.
    Review(String),
    /// The work goes to the branch of this stage.
    Stage(Stage),
}

/// The promotion of a bead ([`PromoteConfig::resolve`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Promotion {
    /// The value of [`PROMOTE_KEY`].
    pub to: Option<Setting>,
    /// The value of [`FEATURE_BRANCH_KEY`].
    pub feature_branch: Option<Setting>,
}

impl Promotion {
    /// The last stage that the values permit. `review` without a feature
    /// branch and a value that is not valid give [`PromoteTo::None`]. A
    /// feature branch that is not valid also gives it, because the route
    /// starts at that branch.
    pub fn target(&self, config: &PromoteConfig) -> PromoteTo {
        if self
            .feature_branch
            .as_ref()
            .is_some_and(|setting| setting.error.is_some())
        {
            return PromoteTo::None;
        }
        let branch = self.feature_branch.as_ref().and_then(Setting::valid);
        match self.to.as_ref().and_then(Setting::valid) {
            Some(REVIEW) => branch.map_or(PromoteTo::None, |b| PromoteTo::Review(b.to_owned())),
            Some(name) => config
                .stage(name)
                .map_or(PromoteTo::None, |stage| PromoteTo::Stage(stage.clone())),
            None => PromoteTo::None,
        }
    }

    /// The branches that the work goes through, in order, with the way in.
    /// The feature branch comes first. It is empty for [`PromoteTo::None`].
    pub fn route(&self, config: &PromoteConfig) -> Vec<(String, Via)> {
        let last = match self.target(config) {
            PromoteTo::None => return Vec::new(),
            PromoteTo::Review(_) => None,
            PromoteTo::Stage(stage) => Some(stage.name),
        };
        let feature = self.feature_branch.as_ref().and_then(Setting::valid);
        let mut route: Vec<(String, Via)> = feature
            .map(|branch| (branch.to_owned(), Via::Merge))
            .into_iter()
            .collect();
        if let Some(last) = last {
            for stage in &config.stages {
                route.push((stage.branch.clone(), stage.via));
                if stage.name == last {
                    break;
                }
            }
        }
        route
    }
}

fn is_valid_stage_name(name: &str) -> bool {
    name.len() <= NAME_MAX
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Checks a branch that gets the work. An agent can write the branches
/// below `bead/`, so such a branch is not a target.
fn check_target(branch: &str) -> Result<(), String> {
    if !is_valid_review_branch_name(branch) || branch.chars().any(char::is_control) {
        return Err(format!(
            "{branch:?} is not a branch name: {}",
            BranchRule::Review
        ));
    }
    if branch.starts_with(SESSION_BRANCHES) {
        return Err(format!(
            "{branch:?} is below {SESSION_BRANCHES}, the directory of the session branches"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;

    use super::*;

    fn stage(name: &str, branch: &str, via: Via) -> Stage {
        Stage {
            name: name.to_owned(),
            branch: branch.to_owned(),
            via,
        }
    }

    fn config() -> PromoteConfig {
        PromoteConfig {
            stages: vec![
                stage("development", "develop", Via::Merge),
                stage("main", "main", Via::Pr),
            ],
        }
    }

    fn with(id: &str, values: &[(&str, &str)]) -> Bead {
        let mut b = bead(id, id);
        b.metadata = values
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        b
    }

    fn target(chain: &[Bead]) -> PromoteTo {
        let config = config();
        config.resolve(chain).target(&config)
    }

    #[test]
    fn the_nearest_bead_with_a_value_wins() {
        let config = config();
        let main = || with("x-1", &[(PROMOTE_KEY, "main")]);
        let plain = with("x-1.1", &[]);
        let chain = [plain.clone(), main()];
        let found = config.resolve(&chain);
        assert_eq!(found.to.as_ref().unwrap().from, Some(BeadId::from("x-1")));
        assert_eq!(target(&chain), PromoteTo::Stage(config.stages[1].clone()));

        let own = with("x-1.1", &[(PROMOTE_KEY, "none")]);
        let chain = [own, main()];
        assert_eq!(config.resolve(&chain).to.unwrap().from, None);
        assert_eq!(target(&chain), PromoteTo::None);
        assert_eq!(target(&[plain]), PromoteTo::None);
    }

    #[test]
    fn review_needs_a_feature_branch() {
        let review = with("x-1.1", &[(PROMOTE_KEY, "review")]);
        let epic = with("x-1", &[(FEATURE_BRANCH_KEY, "feature/a")]);
        assert_eq!(target(std::slice::from_ref(&review)), PromoteTo::None);
        assert_eq!(
            target(&[review, epic]),
            PromoteTo::Review("feature/a".to_owned())
        );
    }

    #[test]
    fn the_route_goes_through_each_stage_before_the_last() {
        let config = config();
        let route = |values: &[(&str, &str)]| {
            let chain = [with("x-1", values)];
            config.resolve(&chain).route(&config)
        };
        let step = |branch: &str, via| (branch.to_owned(), via);
        assert_eq!(route(&[(FEATURE_BRANCH_KEY, "feature/a")]), []);
        assert_eq!(
            route(&[(PROMOTE_KEY, "development")]),
            [step("develop", Via::Merge)]
        );
        assert_eq!(
            route(&[(PROMOTE_KEY, "main"), (FEATURE_BRANCH_KEY, "feature/a")]),
            [
                step("feature/a", Via::Merge),
                step("develop", Via::Merge),
                step("main", Via::Pr)
            ]
        );
    }

    #[test]
    fn a_value_that_is_not_valid_never_gives_a_stage() {
        let epic = with("x-1", &[(PROMOTE_KEY, "main")]);
        for value in ["production", "Main", "", "inherit", "null", "[\"main\"]"] {
            let chain = [with("x-1.1", &[(PROMOTE_KEY, value)]), epic.clone()];
            assert!(config().resolve(&chain).to.unwrap().error.is_some());
            assert_eq!(target(&chain), PromoteTo::None, "{value:?}");
        }
        for branch in ["--force", "main", "bead/x-2", "a b", "1.1", "null", ""] {
            let chain = [with("x-1.1", &[(FEATURE_BRANCH_KEY, branch)]), epic.clone()];
            assert_eq!(target(&chain), PromoteTo::None, "{branch:?}");
        }
    }

    #[test]
    fn the_check_refuses_bad_stages() {
        assert_eq!(config().check(), Ok(()));
        assert_eq!(PromoteConfig::default().check(), Ok(()));
        let bad = [
            (stage("review", "r", Via::Pr), "cannot have the name"),
            (stage("true", "r", Via::Pr), "cannot have the name"),
            (stage("Prod", "r", Via::Pr), "is not valid"),
            (stage("", "r", Via::Pr), "is not valid"),
            (stage("prod", "-r", Via::Pr), "is not a branch name"),
            (stage("prod", "bead/x", Via::Pr), "session branches"),
            (stage("main", "r", Via::Pr), "two stages have the name"),
            (stage("prod", "main", Via::Pr), "two stages have the branch"),
        ];
        for (stage, text) in bad {
            let mut config = config();
            config.stages.push(stage);
            let (key, reason) = config.check().unwrap_err();
            assert_eq!(key, "promote.stages");
            assert!(reason.contains(text), "{reason}");
        }
    }
}
