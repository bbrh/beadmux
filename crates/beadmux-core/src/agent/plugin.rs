//! The plugin `bdm` of Claude Code, with the skill `harvest`
//! (`/bdm:harvest`). The files of `plugins/bdm` are in the binary.
//!
//! [`write`] writes them into the plugin directory of a project session
//! ([`crate::paths::Paths::session_plugin_dir`]). The launch plan gives the
//! directory to the agent through `launch.plugin_dir_args`.

use std::path::Path;

use crate::agent::launch::expand_placeholders;
use crate::error::{CoreError, Result};
use crate::fsutil::atomic_write;

/// The manifest of the plugin, relative to the plugin directory.
pub const MANIFEST_FILE: &str = ".claude-plugin/plugin.json";
/// The text of the skill `harvest`, relative to the plugin directory.
pub const HARVEST_SKILL_FILE: &str = "skills/harvest/SKILL.md";
/// The script of the skill `harvest`, relative to the plugin directory.
pub const HARVEST_SCRIPT_FILE: &str = "skills/harvest/scripts/classify.sh";

const MANIFEST: &str = include_str!("../../plugins/bdm/.claude-plugin/plugin.json");
const HARVEST_SKILL: &str = include_str!("../../plugins/bdm/skills/harvest/SKILL.md");
const HARVEST_SCRIPT: &str = include_str!("../../plugins/bdm/skills/harvest/scripts/classify.sh");

/// Writes the files of the plugin into `dir`. The skill text gets the
/// absolute path of the written script, because the skill calls the script
/// by this path.
pub fn write(dir: &Path) -> Result<()> {
    let script = dir.join(HARVEST_SCRIPT_FILE);
    let script_str = script
        .to_str()
        .ok_or_else(|| CoreError::NonUtf8Path(script.clone()))?;
    let manifest = expand_placeholders(MANIFEST, &[("version", env!("CARGO_PKG_VERSION"))]);
    let skill = expand_placeholders(
        HARVEST_SKILL,
        &[("classify_sh", &in_double_quotes(script_str))],
    );
    atomic_write(&dir.join(MANIFEST_FILE), manifest.as_bytes())?;
    atomic_write(&script, HARVEST_SCRIPT.as_bytes())?;
    atomic_write(&dir.join(HARVEST_SKILL_FILE), skill.as_bytes())
}

/// `text` as the content of a string in double quotes of `sh`.
fn in_double_quotes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '"' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_of_the_script_is_the_script_of_the_personal_skill() {
        // `bash -n` and the SHA-256 value of bead bdd-46o cover the text.
        assert!(HARVEST_SCRIPT.starts_with("#!/usr/bin/env bash\n"));
        assert!(HARVEST_SCRIPT.contains("bdm-harvest:(.*?)-->"));
    }

    #[test]
    fn the_written_skill_calls_the_written_script() {
        let dir = tempfile::tempdir().unwrap();
        let plugin = dir.path().join("data dir/plugin");
        write(&plugin).unwrap();

        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(plugin.join(MANIFEST_FILE)).unwrap()).unwrap();
        assert_eq!(manifest["name"], "bdm");
        assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));

        let script = plugin.join(HARVEST_SCRIPT_FILE);
        assert!(script.is_absolute());
        assert_eq!(std::fs::read_to_string(&script).unwrap(), HARVEST_SCRIPT);

        let skill = std::fs::read_to_string(plugin.join(HARVEST_SKILL_FILE)).unwrap();
        assert!(skill.starts_with("---\nname: harvest\ndescription: "));
        assert!(skill.contains("\n# /bdm:harvest: "));
        // The project root is read-only in a locked session (8.29).
        assert!(skill.contains("Run `bdm pull-root`"));
        assert!(!skill.contains("run `git pull"));
        let call = format!("\n```bash\nbash \"{}\"\n```\n", script.to_str().unwrap());
        assert!(skill.contains(&call), "{skill}");
        assert!(!skill.contains("~/.claude/skills"));
        assert!(!skill.contains("{classify_sh}"));
        // Open pull requests have this marker, and the script reads it.
        assert!(skill.contains("`<!-- bdm-harvest: <session>=<recorded head> "));
        assert!(skill.contains("\nbdm promote <session> --json\n"));
        // The bead of a finding has a link to its origin.
        assert!(skill.contains("--deps discovered-from:<origin id>"));
        assert!(skill.contains("--parent <epic id>"));
        // The other text in braces stays.
        assert!(skill.contains("repos/{owner}/{repo}/pulls/"));
    }

    #[test]
    fn a_path_keeps_its_text_in_double_quotes() {
        assert_eq!(in_double_quotes("/a b/c"), "/a b/c");
        assert_eq!(in_double_quotes(r#"/a"$b`\c"#), r#"/a\"\$b\`\\c"#);
    }
}
