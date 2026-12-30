//! The recommendation of a profile for `bdm recommend` and for the start window
//! (ARCHITECTURE 8.37): the checks of the profiles, and the text that both show.

use std::collections::{BTreeMap, BTreeSet};

use beadmux_core::capacity::left_text;
use beadmux_core::delegate::one_line;
use beadmux_core::resources::time_text;
use beadmux_core::routing::{
    AgentTraits, NotChecked, Outcome, Profile, ProfileCheck, Recommendation, RoutingMode,
};
use beadmux_core::runtime::agent_models;
use beadmux_core::{AgentRegistry, Config, ModelEntry, Paths};

use crate::capacity::{self, Tone, ViewLine};

/// What the check of the candidates needs: the agent definitions, and the model
/// lists of the agents.
#[derive(Debug)]
pub struct Checks {
    agents: AgentRegistry,
    models: BTreeMap<String, Result<Vec<ModelEntry>, NotChecked>>,
}

impl Checks {
    /// Asks the CLI of each agent of `ids` for its models, as
    /// `bdm start --profile` does.
    pub async fn load(paths: &Paths, config: &Config, ids: BTreeSet<&str>) -> anyhow::Result<Self> {
        let (agents, _) = AgentRegistry::load(paths)?;
        let lists = ids.into_iter().map(async |id| {
            let listed = agent_models(&agents, config, paths, id).await;
            (id.to_owned(), listed.map_err(|err| NotChecked::from(&err)))
        });
        let models = futures::future::join_all(lists).await.into_iter().collect();
        Ok(Self { agents, models })
    }

    pub fn check(&self, profile: &Profile) -> ProfileCheck {
        let agent = self.agents.get(&profile.agent).map(AgentTraits::from);
        let models = match self.models.get(&profile.agent) {
            Some(Ok(models)) => Ok(models.as_slice()),
            Some(Err(reason)) => Err(*reason),
            None => Err(NotChecked::NoModelList),
        };
        profile.check(agent, models)
    }
}

/// A line with untrusted text, for example the task of an agent. The text stays
/// on its line, and an escape shows each hidden character.
fn line(indent: usize, tone: Tone, text: impl AsRef<str>) -> ViewLine {
    capacity::line(indent, tone, one_line(text.as_ref(), usize::MAX))
}

/// The first line of the text: the answer without its reasons.
pub fn title(answer: &Recommendation) -> ViewLine {
    let named = |name: &str, profile: &Profile| format!("{name} ({profile})");
    match &answer.outcome {
        Outcome::Recommended(choice) => {
            let text = format!("Recommended: {}", named(&choice.name, &choice.profile));
            line(0, Tone::Heading, text)
        }
        Outcome::Pinned { choice, .. } => {
            let text = format!("Selected: {}", named(&choice.name, &choice.profile));
            line(0, Tone::Heading, text)
        }
        Outcome::Hold { reason, .. } => line(0, Tone::Alert, format!("Hold: {reason}")),
    }
}

/// The lines of an answer.
pub fn view(answer: &Recommendation) -> Vec<ViewLine> {
    let mut lines = vec![title(answer)];
    if let Some(choice) = answer.choice() {
        lines.push(line(2, Tone::Plain, answer.reason()));
        if let Some(settings) = answer.settings {
            let mut text = format!(
                "necessary: more than {}%, the reserve is {}%",
                choice.needed.percent, settings.reserve_percent
            );
            if let Some(workers) = choice.needed.workers {
                text.push_str(&format!(
                    " and the margin is {}% for each agent that works ({workers})",
                    settings.worker_margin_percent
                ));
            }
            lines.push(line(2, Tone::Dim, text));
        }
        if let Some(tightest) = &choice.tightest {
            let mut text = format!(
                "least capacity: limit {}, {}: {} left",
                tightest.limit,
                tightest.window,
                left_text(tightest.remaining_percent)
            );
            if let Some(at) = &tightest.resets_at {
                text.push_str(&format!(", resets at {}", time_text(at)));
            }
            lines.push(line(2, Tone::Dim, text));
        }
    }
    if let Outcome::Pinned { warnings, .. } = &answer.outcome {
        let warnings = warnings.iter();
        lines.extend(warnings.map(|w| line(2, Tone::Warn, format!("warning: {w}"))));
    }
    for rejected in &answer.rejected {
        let name = &rejected.name;
        let text = match &rejected.profile {
            Some(profile) => format!("Rejected: {name} ({profile})"),
            None => format!("Rejected: {name}"),
        };
        lines.push(line(0, Tone::Plain, text));
        let reasons = rejected.reasons.iter();
        lines.extend(reasons.map(|reason| line(2, Tone::Warn, reason.to_string())));
    }
    if let Outcome::Hold { reason, next_reset } = &answer.outcome {
        if let Some(reset) = next_reset {
            let text = format!(
                "Next known reset: {}, for {}. The use after it is not known.",
                time_text(&reset.at),
                reset.profile
            );
            lines.push(line(0, Tone::Plain, text));
        }
        lines.push(line(
            0,
            Tone::Plain,
            format!("Advice: {}.", reason.advice()),
        ));
    }
    let gaps = answer.gaps.iter();
    lines.extend(gaps.map(|gap| line(0, Tone::Warn, format!("Not known: {gap}"))));
    if answer.settings.is_some_and(|s| s.mode == RoutingMode::Off) {
        let text = "routing.mode is \"off\": only this command shows a recommendation.";
        lines.push(line(0, Tone::Dim, text));
    }
    lines
}

#[cfg(test)]
pub(crate) mod tests;
