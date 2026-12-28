//! The promotion of a bead as text, for the Details view and `bdm set`
//! (ARCHITECTURE 8.25).

use beadmux_beads::{Bead, BeadId};
use beadmux_core::promote::{PromoteConfig, PromoteTo, Promotion, REVIEW, Setting};

/// One row of the promotion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The name of the value.
    pub label: &'static str,
    /// The value, or why it is not valid.
    pub text: String,
    /// The ancestor that has the value.
    pub from: Option<BeadId>,
    /// The value is not valid.
    pub error: bool,
}

/// The rows of a bead. `chain` gives the bead, then its ancestors from the
/// parent to the root. A value that no bead of the chain has gives no row.
pub fn rows<'a>(config: &PromoteConfig, chain: impl IntoIterator<Item = &'a Bead>) -> Vec<Row> {
    let promotion = config.resolve(chain);
    let to = promotion
        .to
        .as_ref()
        .map(|setting| row("promote", setting, stage_text(config, &promotion, setting)));
    let feature = promotion
        .feature_branch
        .as_ref()
        .map(|setting| row("feature", setting, setting.value.clone()));
    to.into_iter().chain(feature).collect()
}

/// A value that is not valid is untrusted text, so the row shows only its
/// error, which quotes it.
fn row(label: &'static str, setting: &Setting, text: String) -> Row {
    Row {
        label,
        text: setting.error.clone().unwrap_or(text),
        from: setting.from.clone(),
        error: setting.error.is_some(),
    }
}

fn stage_text(config: &PromoteConfig, promotion: &Promotion, setting: &Setting) -> String {
    let value = &setting.value;
    if promotion.target(config) != PromoteTo::None {
        let route: Vec<String> = promotion
            .route(config)
            .into_iter()
            .map(|(branch, via)| format!("{branch} ({via})"))
            .collect();
        return format!("{value}: {}", route.join(" → "));
    }
    let reason = match &promotion.feature_branch {
        Some(feature) if feature.error.is_some() => " (the feature branch is not valid)",
        None if value == REVIEW => " (no feature branch)",
        _ => "",
    };
    format!("{value}: stays on the session branch{reason}")
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;
    use beadmux_core::promote::{FEATURE_BRANCH_KEY, PROMOTE_KEY, Stage, Via};

    use super::*;

    fn texts(values: &[(&str, &str)]) -> Vec<(String, bool)> {
        let config = PromoteConfig {
            stages: vec![Stage {
                name: "main".to_owned(),
                branch: "trunk".to_owned(),
                via: Via::Pr,
            }],
        };
        let mut epic = bead("x-1", "Epic");
        for (key, value) in values {
            epic.metadata.insert((*key).to_owned(), (*value).to_owned());
        }
        let child = bead("x-1.1", "Child");
        let rows = rows(&config, [&child, &epic]);
        assert!(rows.iter().all(|r| r.from == Some(BeadId::from("x-1"))));
        rows.into_iter().map(|r| (r.text, r.error)).collect()
    }

    #[test]
    fn the_rows_give_the_route_or_the_reason() {
        let ok = |text: &str| (text.to_owned(), false);
        assert!(texts(&[]).is_empty());
        assert_eq!(
            texts(&[(PROMOTE_KEY, "main"), (FEATURE_BRANCH_KEY, "feature/a")]),
            [
                ok("main: feature/a (merge) → trunk (pull request)"),
                ok("feature/a")
            ]
        );
        assert_eq!(
            texts(&[(PROMOTE_KEY, "review")]),
            [ok(
                "review: stays on the session branch (no feature branch)"
            )]
        );
        assert_eq!(
            texts(&[(PROMOTE_KEY, "none")]),
            [ok("none: stays on the session branch")]
        );
        let bad = texts(&[(PROMOTE_KEY, "prod\u{1b}[2J")]);
        assert!(bad[0].1 && !bad[0].0.contains('\u{1b}'), "{bad:?}");
    }
}
