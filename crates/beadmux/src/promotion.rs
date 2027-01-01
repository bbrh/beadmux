//! The promotion and the expected paths of a bead (ARCHITECTURE 8.25, 8.26):
//! as text for the Details view and `bdm set`, and for the start of a session.

use beadmux_beads::{Bead, BeadId, BeadsClient};
use beadmux_core::expected;
use beadmux_core::promote::{
    PromoteConfig, PromoteTo, Promotion, REVIEW, SessionPromotion, Setting, StartValues, Via,
};

/// Reads the bead `id` and its ancestors from `bd`, and gives the values of a
/// new session on the bead ([`PromoteConfig::for_start`]). The error
/// is the error of the start: a session does not start from another branch
/// when `bdm` cannot read the values. An ancestor that `bd` does not know,
/// for example a deleted bead, ends the chain.
pub async fn read_for_session(
    config: &PromoteConfig,
    beads: &dyn BeadsClient,
    id: &BeadId,
) -> Result<StartValues, String> {
    let mut chain: Vec<Bead> = Vec::new();
    let mut next = Some(id.clone());
    // A cycle ends the chain.
    while let Some(id) = next.filter(|id| chain.iter().all(|bead| bead.id != *id)) {
        let found = beads.list_some(std::slice::from_ref(&id)).await;
        let found = found.map_err(|e| format!("cannot read the promotion of {id}: {e}"))?;
        next = match found.into_iter().find(|bead| bead.id == id) {
            Some(bead) => {
                let parent = bead.parent_id().cloned();
                chain.push(bead);
                parent
            }
            None if chain.is_empty() => {
                return Err(format!(
                    "cannot read the promotion: bd does not know the bead {id}"
                ));
            }
            None => None,
        };
    }
    config.for_start(&chain)
}

/// The route of a session, for example `develop (merge) → main (pull
/// request)`. Without a stage: where the work stays.
pub fn route_of(promotion: &SessionPromotion) -> String {
    if promotion.is_none() {
        return "stays on the session branch".to_owned();
    }
    let steps = promotion.route.iter();
    route_text(steps.map(|step| (step.branch.as_str(), step.via)))
}

fn route_text<'a>(route: impl Iterator<Item = (&'a str, Via)>) -> String {
    let steps: Vec<String> = route
        .map(|(branch, via)| format!("{branch} ({via})"))
        .collect();
    steps.join(" → ")
}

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
    let to = promotion.to.as_ref().map(|setting| {
        row(
            "finish at",
            setting,
            stage_text(config, &promotion, setting),
        )
    });
    let feature = promotion
        .feature_branch
        .as_ref()
        .map(|setting| row("feature", setting, setting.value.clone()));
    let paths = promotion
        .paths
        .as_ref()
        .map(|setting| row("paths", setting, paths_of(&setting.value)));
    to.into_iter().chain(feature).chain(paths).collect()
}

/// The value of [`expected::PATHS_KEY`] as text, for example `crates/a, docs`.
/// A value that is not valid shows as a quoted text.
pub fn paths_of(value: &str) -> String {
    match expected::parse(value) {
        Ok(paths) => paths.join(", "),
        Err(_) => format!("{value:?}"),
    }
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
        let route = promotion.route(config);
        let steps = route.iter().map(|(branch, via)| (branch.as_str(), *via));
        return format!("{value}: {}", route_text(steps));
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
    use beadmux_beads::BeadsError;
    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_core::expected::{PATHS_KEY, SessionPaths};
    use beadmux_core::promote::{FEATURE_BRANCH_KEY, PROMOTE_KEY, Stage, Via};

    use super::*;

    fn texts(values: &[(&str, &str)]) -> Vec<(String, bool)> {
        let config = PromoteConfig {
            stages: vec![Stage {
                name: "main".to_owned(),
                branch: "trunk".to_owned(),
                via: Via::Pr,
            }],
            ..PromoteConfig::default()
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

    #[tokio::test]
    async fn a_session_reads_the_values_of_the_ancestors() {
        let config = PromoteConfig::default();
        let mut epic = bead("x-1", "Epic");
        epic.metadata
            .insert(FEATURE_BRANCH_KEY.to_owned(), "feature/a".to_owned());
        epic.metadata
            .insert(PROMOTE_KEY.to_owned(), REVIEW.to_owned());
        epic.metadata
            .insert(PATHS_KEY.to_owned(), r#"["docs"]"#.to_owned());
        let mut child = bead("x-1.1", "Child");
        child.parent = Some(BeadId::from("x-1"));
        let client = FakeBeadsClient::with_beads(vec![epic, child, bead("x-2", "Other")]);
        let read = async |id: &str| read_for_session(&config, &client, &BeadId::from(id)).await;

        let values = read("x-1.1").await.unwrap();
        let docs = SessionPaths::new(vec!["docs".to_owned()]);
        assert_eq!(values.paths, Some(docs));
        let found = values.promotion.unwrap();
        assert_eq!(
            (found.base.as_str(), found.to.as_str()),
            ("feature/a", "review")
        );
        assert_eq!(route_of(&found), "feature/a (merge)");
        let held = found.without_stage();
        assert_eq!(route_of(&held), "stays on the session branch");
        assert_eq!(read("x-2").await, Ok(StartValues::default()));

        // Without the values, the start must stop.
        assert!(read("x-9").await.unwrap_err().contains("x-9"));
        client.fail_next(FakeOp::ListSome, BeadsError::Closed);
        let err = read("x-1.1").await.unwrap_err();
        assert!(err.contains("cannot read the promotion"), "{err}");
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
        assert_eq!(
            texts(&[(PATHS_KEY, r#"["crates/a","docs"]"#)]),
            [ok("crates/a, docs")]
        );
        let bad = texts(&[(PATHS_KEY, "[\"/\u{1b}[2J\"]")]);
        assert!(bad[0].1 && !bad[0].0.contains('\u{1b}'), "{bad:?}");
    }
}
