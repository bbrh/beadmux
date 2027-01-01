//! `bdm set <bead>`: shows or changes the promotion and the expected paths of
//! a bead (ARCHITECTURE 8.25, 8.26).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context as _;
use beadmux_beads::{Bead, BeadEdit, BeadId, BeadsClient, BeadsError};
use beadmux_core::decisions::clean_line;
use beadmux_core::expected::{self, PATHS_KEY};
use beadmux_core::promote::{FEATURE_BRANCH_KEY, INHERIT, PROMOTE_KEY, PromoteConfig};
use beadmux_core::worktree;

use super::agent::{NO_CALLER, find_caller};
use crate::context::{AppContext, workspace_bd};
use crate::promotion;

/// The changes of `bdm set`.
#[derive(Debug, Default)]
pub struct Changes {
    /// `--promote`.
    pub promote: Option<String>,
    /// `--feature-branch`.
    pub feature_branch: Option<String>,
    /// `--no-feature-branch`.
    pub no_feature_branch: bool,
    /// Each `--path`. The list replaces the list of the bead.
    pub paths: Vec<String>,
    /// `--no-paths`.
    pub no_paths: bool,
}

/// Runs the command. Without a change, it only shows the values.
pub async fn run(ctx: &AppContext, bead: &str, changes: &Changes) -> anyhow::Result<ExitCode> {
    let config = &ctx.config.promote;
    let id = BeadId::from(bead);
    let metadata = metadata_edit(config, changes)?;
    if !metadata.is_empty() {
        let runtime = ctx.require_runtime().context(NO_CALLER)?;
        runtime.check_caller(find_caller(runtime).await?.as_deref())?;
        let paths = metadata.get(PATHS_KEY).cloned().flatten();
        let edit = BeadEdit {
            metadata,
            ..BeadEdit::default()
        };
        workspace_bd(&ctx.config, &ctx.workspace.path)
            .edit(&id, &edit)
            .await?;
        if let Some(paths) = paths {
            for warning in path_warnings(&ctx.project_root, &paths).await {
                report!("warning: {warning}");
            }
        }
    }
    let beads = ctx.beads.list_all().await?;
    let chain = chain(&beads, &id);
    if chain.is_empty() {
        return Err(BeadsError::NotFound(id).into());
    }
    let rows = promotion::rows(config, chain);
    if rows.is_empty() {
        println!(
            "{id} has no promotion and no expected paths: its work stays on the session branch."
        );
    }
    for row in rows {
        let from = row.from.map(|id| format!("  (from {id})"));
        println!("{:<9} {}{}", row.label, row.text, from.unwrap_or_default());
    }
    Ok(ExitCode::SUCCESS)
}

/// A warning for each path of the saved `value` that the repository does not
/// have. This is not an error: a bead can be about a new folder.
async fn path_warnings(project_root: &Path, value: &str) -> Vec<String> {
    let missing = match expected::parse(value) {
        Ok(paths) => worktree::missing_paths(project_root, &paths)
            .await
            .map_err(|error| error.to_string()),
        Err(error) => Err(error),
    };
    match missing {
        Ok(missing) => missing
            .iter()
            .map(|path| {
                format!(
                    "the last commit of the repository does not have the path {}. \
                     The bead keeps it. A path is relative to the top directory of the repository",
                    expected::shown(path)
                )
            })
            .collect(),
        Err(error) => vec![format!(
            "the bead keeps the paths, but bdm cannot check that the repository has them: {}",
            clean_line(&error)
        )],
    }
}

/// The metadata changes, after the check of the values.
fn metadata_edit(
    config: &PromoteConfig,
    changes: &Changes,
) -> anyhow::Result<BTreeMap<String, Option<String>>> {
    let mut metadata = BTreeMap::new();
    if let Some(value) = &changes.promote {
        let value = (value != INHERIT).then(|| value.clone());
        if let Some(value) = &value {
            config.check_promote(value).map_err(anyhow::Error::msg)?;
        }
        metadata.insert(PROMOTE_KEY.to_owned(), value);
    }
    if let Some(branch) = &changes.feature_branch {
        config
            .check_feature_branch(branch)
            .map_err(anyhow::Error::msg)?;
        metadata.insert(FEATURE_BRANCH_KEY.to_owned(), Some(branch.clone()));
    } else if changes.no_feature_branch {
        metadata.insert(FEATURE_BRANCH_KEY.to_owned(), None);
    }
    if !changes.paths.is_empty() {
        // The completion of a shell adds a `/` to a folder.
        let paths: Vec<String> = changes
            .paths
            .iter()
            .map(|path| path.strip_suffix('/').unwrap_or(path).to_owned())
            .collect();
        let value = expected::to_value(&paths).map_err(anyhow::Error::msg)?;
        metadata.insert(PATHS_KEY.to_owned(), Some(value));
    } else if changes.no_paths {
        metadata.insert(PATHS_KEY.to_owned(), None);
    }
    Ok(metadata)
}

/// The bead `id`, then its ancestors from the parent to the root. A cycle
/// ends the chain.
fn chain<'a>(beads: &'a [Bead], id: &BeadId) -> Vec<&'a Bead> {
    let find = |id: &BeadId| beads.iter().find(|bead| bead.id == *id);
    let mut chain: Vec<&Bead> = Vec::new();
    let mut next = find(id);
    while let Some(bead) = next.filter(|bead| chain.iter().all(|b| b.id != bead.id)) {
        chain.push(bead);
        next = bead.parent_id().and_then(find);
    }
    chain
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;

    use super::*;

    #[test]
    fn the_values_are_checked_and_inherit_removes_the_key() {
        let config = PromoteConfig::default();
        let edit = |promote: Option<&str>, branch: Option<&str>, none: bool| {
            let changes = Changes {
                promote: promote.map(str::to_owned),
                feature_branch: branch.map(str::to_owned),
                no_feature_branch: none,
                ..Changes::default()
            };
            metadata_edit(&config, &changes)
        };
        assert!(edit(None, None, false).unwrap().is_empty());
        let removed = edit(Some("inherit"), None, true).unwrap();
        assert_eq!(removed.values().collect::<Vec<_>>(), [&None, &None]);
        let set = edit(Some("review"), Some("feature/a"), false).unwrap();
        assert_eq!(set[PROMOTE_KEY].as_deref(), Some("review"));
        assert_eq!(set[FEATURE_BRANCH_KEY].as_deref(), Some("feature/a"));
        assert!(edit(Some("main"), None, false).is_err(), "no such stage");
        assert!(edit(None, Some("1.10"), false).is_err());
    }

    #[test]
    fn the_paths_are_one_checked_list() {
        let edit = |paths: &[&str], no_paths: bool| {
            let changes = Changes {
                paths: paths.iter().map(|path| (*path).to_owned()).collect(),
                no_paths,
                ..Changes::default()
            };
            metadata_edit(&PromoteConfig::default(), &changes)
        };
        let set = edit(&["src/a/", "docs", "docs/x"], false).unwrap();
        assert_eq!(set[PATHS_KEY].as_deref(), Some(r#"["docs","src/a"]"#));
        assert_eq!(edit(&[], true).unwrap()[PATHS_KEY], None);
        for bad in ["/", "/etc", "..", ".", "", "a//b"] {
            assert!(edit(&["docs", bad], false).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_cycle_ends_the_chain() {
        let mut a = bead("x-a", "A");
        let mut b = bead("x-b", "B");
        a.parent = Some(b.id.clone());
        b.parent = Some(a.id.clone());
        let beads = [a, b];
        let ids: Vec<&str> = chain(&beads, &BeadId::from("x-a"))
            .iter()
            .map(|bead| bead.id.as_str())
            .collect();
        assert_eq!(ids, ["x-a", "x-b"]);
        assert!(chain(&beads, &BeadId::from("x-c")).is_empty());
    }
}
