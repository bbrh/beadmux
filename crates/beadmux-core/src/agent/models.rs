//! The model list of an agent CLI (`[models]`, ARCHITECTURE 8.1), for
//! example the output of `codex debug models`.
//!
//! Each [`ModelFormat`] has one parser. A parser ignores the fields and the
//! entries that it does not know. An output without a model gives an empty
//! list, and the caller reports it.
//!
//! The output of Claude Code also has the email and the organization of the
//! account. Thus no function here gives the output or a part of it to an
//! error or to a log.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::prompt::clean_line;

/// One model in the list of an agent CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    /// The value for the `model_args` of the agent definition.
    pub value: String,
    /// The display name. The value, when the list has no name.
    pub name: String,
    /// A short text about the model.
    pub description: Option<String>,
    /// The effort levels of the model. Empty: the model has none. `None`:
    /// the list does not tell the levels.
    pub efforts: Option<Vec<String>>,
}

/// The format of the output of the list command (`models.format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFormat {
    /// The JSON lines of `claude --output-format stream-json`. The answer to
    /// an `initialize` control request has the models.
    Claude,
    /// The JSON object of `codex debug models`.
    Codex,
    /// One model on each line, for example `opencode models`.
    Lines,
}

impl ModelFormat {
    /// The models in `text`, in the order of the start window.
    pub fn parse(self, text: &str) -> Vec<ModelEntry> {
        match self {
            Self::Claude => claude_models(text),
            Self::Codex => codex_models(text),
            Self::Lines => line_models(text),
        }
    }
}

/// True for a model that an agent can get: not empty, and not a flag.
pub fn is_valid_model(model: &str) -> bool {
    !model.trim().is_empty() && !model.starts_with('-')
}

/// The entry `default` goes out, because a start without a model does the
/// same. The older models (`overflow`) come last.
fn claude_models(text: &str) -> Vec<ModelEntry> {
    let answer = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line.get("type").and_then(Value::as_str) == Some("control_response"))
        .find_map(
            |mut line| match line.pointer_mut("/response/response/models") {
                Some(Value::Array(models)) => Some(std::mem::take(models)),
                _ => None,
            },
        );
    let mut models = answer.unwrap_or_default();
    models.retain(|model| text_of(model, "value") != Some("default"));
    models.sort_by_key(|model| model.get("overflow").and_then(Value::as_bool) == Some(true));
    entries(models.iter().map(|model| {
        let levels = model.get("supportedEffortLevels").and_then(Value::as_array);
        Listed {
            value: text_of(model, "value"),
            name: text_of(model, "displayName"),
            description: text_of(model, "description"),
            efforts: levels.map(|levels| levels.iter().filter_map(Value::as_str).collect()),
        }
    }))
}

/// The models with the visibility `hide` go out, for example a model for an
/// internal task of Codex. The lowest `priority` comes first.
fn codex_models(text: &str) -> Vec<ModelEntry> {
    let Ok(Value::Object(mut output)) = serde_json::from_str(text) else {
        return Vec::new();
    };
    let Some(Value::Array(mut models)) = output.remove("models") else {
        return Vec::new();
    };
    models.retain(|model| text_of(model, "visibility") != Some("hide"));
    models.sort_by_key(|model| {
        let priority = model.get("priority").and_then(Value::as_i64);
        priority.unwrap_or(i64::MAX)
    });
    entries(models.iter().map(|model| {
        let levels = model
            .get("supported_reasoning_levels")
            .and_then(Value::as_array);
        Listed {
            value: text_of(model, "slug"),
            name: text_of(model, "display_name"),
            description: text_of(model, "description"),
            efforts: levels.map(|levels| {
                let levels = levels.iter();
                levels
                    .filter_map(|level| text_of(level, "effort"))
                    .collect()
            }),
        }
    }))
}

/// A line with a space is a message and not a model.
fn line_models(text: &str) -> Vec<ModelEntry> {
    entries(text.lines().map(|line| Listed {
        value: Some(line.trim()),
        ..Listed::default()
    }))
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// The data of one model in the output.
#[derive(Default)]
struct Listed<'a> {
    value: Option<&'a str>,
    name: Option<&'a str>,
    description: Option<&'a str>,
    efforts: Option<Vec<&'a str>>,
}

/// Makes the entries. A model without a usable value goes out, and so does
/// a second model with the same value. A model without levels has no levels
/// only when another model in the list has them. Else the format changed,
/// and the levels are not known.
fn entries<'a>(listed: impl Iterator<Item = Listed<'a>>) -> Vec<ModelEntry> {
    let mut entries: Vec<ModelEntry> = Vec::new();
    for model in listed {
        let Some(value) = model.value.filter(|value| is_listed_model(value)) else {
            continue;
        };
        if entries.iter().any(|entry| entry.value == value) {
            continue;
        }
        let text = |text: Option<&str>| {
            text.map(|text| clean_line(text).trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        let levels = model.efforts.map(|levels| {
            let levels = levels.into_iter().filter(|level| is_level(level));
            levels.map(str::to_owned).collect()
        });
        entries.push(ModelEntry {
            value: value.to_owned(),
            name: text(model.name).unwrap_or_else(|| value.to_owned()),
            description: text(model.description),
            efforts: levels,
        });
    }
    if entries.iter().any(|entry| entry.efforts.is_some()) {
        for entry in &mut entries {
            entry.efforts.get_or_insert_default();
        }
    }
    entries
}

fn is_listed_model(value: &str) -> bool {
    is_valid_model(value) && !value.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// The effort arguments can put a level into a TOML string, so a level has
/// no other characters.
pub(crate) fn is_level(level: &str) -> bool {
    !level.is_empty()
        && level
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/models");

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
    }

    fn values(models: &[ModelEntry]) -> Vec<&str> {
        models.iter().map(|model| model.value.as_str()).collect()
    }

    fn model<'a>(models: &'a [ModelEntry], value: &str) -> &'a ModelEntry {
        models.iter().find(|model| model.value == value).unwrap()
    }

    #[test]
    fn the_recorded_list_of_codex() {
        let models = ModelFormat::Codex.parse(&fixture("codex.json"));
        // The order of `priority`, without the three hidden models.
        assert_eq!(
            values(&models),
            [
                "gpt-6.3-astra",
                "gpt-6.2-sol",
                "gpt-6.2-astra",
                "gpt-6.1-terra",
                "gpt-6.1-sol",
                "gpt-6-astra",
                "gpt-6-sol",
                "gpt-6-luna",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-5.6-luna",
                "gpt-5.5",
            ]
        );
        assert_eq!(models[0].name, "GPT-6.3-Astra");
        assert_eq!(
            models[0].description.as_deref(),
            Some("Our most capable and intuitive model.")
        );
        let efforts = |value: &str| model(&models, value).efforts.clone().unwrap();
        assert_eq!(efforts("gpt-5.5"), ["low", "medium", "high", "xhigh"]);
        assert_eq!(
            efforts("gpt-6.3-astra").last().map(String::as_str),
            Some("persistent")
        );
    }

    #[test]
    fn the_recorded_list_of_opencode() {
        let models = ModelFormat::Lines.parse(&fixture("opencode.txt"));
        assert_eq!(models.len(), 6);
        assert_eq!(
            models[0],
            ModelEntry {
                value: "opencode/big-pickle".to_owned(),
                name: "opencode/big-pickle".to_owned(),
                description: None,
                efforts: None,
            }
        );
    }

    /// The output of Claude Code 2.1.353 is one line, the `control_response`.
    /// The fixture has only its models: the other fields of the answer have
    /// the data of the account.
    #[test]
    fn the_recorded_list_of_claude() {
        let models = ModelFormat::Claude.parse(&fixture("claude.jsonl"));
        // Without `default`. The nine models from `claude-fable-5-1` on have
        // `overflow`.
        assert_eq!(
            values(&models),
            [
                "opus",
                "fable",
                "sonnet",
                "haiku",
                "claude-fable-5-1",
                "claude-haiku-4-5-20251001",
                "claude-sonnet-5",
                "claude-opus-5",
                "claude-fable-5",
                "claude-opus-4-8",
                "claude-opus-4-7",
                "claude-opus-4-6",
                "claude-sonnet-4-6",
            ]
        );
        assert_eq!(models[0].name, "Opus 5.5");
        assert_eq!(
            models[0].description.as_deref(),
            Some("For complex work and everyday tasks")
        );
        let efforts = |value: &str| model(&models, value).efforts.clone().unwrap();
        assert_eq!(efforts("fable"), ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(efforts("claude-opus-4-6"), ["low", "medium", "high", "max"]);
        // Haiku 4.5 has no `supportedEffortLevels`.
        assert!(efforts("claude-haiku-4-5-20251001").is_empty());
    }

    /// Hand-written lines. The recorded list already has the models with
    /// `overflow` last, and it has no line before the `control_response`.
    #[test]
    fn the_list_of_claude_has_no_default_and_the_overflow_models_last() {
        let text = concat!(
            r#"{"type":"system","subtype":"init","models":[{"value":"wrong"}]}"#,
            "\nnot json\n",
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"1","#,
            r#""response":{"account":{"email":"a@example.com"},"models":["#,
            r#"{"value":"default","displayName":"Default","supportedEffortLevels":["low"]},"#,
            r#"{"value":"old","displayName":"Old","overflow":true},"#,
            r#"{"value":"new[1m]","displayName":"New","description":"Best\nmodel","#,
            r#""supportedEffortLevels":["low","max"]},"#,
            r#"{"value":"small","displayName":"Small"}]}}}"#,
            "\n",
        );
        let models = ModelFormat::Claude.parse(text);
        assert_eq!(values(&models), ["new[1m]", "small", "old"]);
        assert_eq!(models[0].name, "New");
        assert_eq!(models[0].description.as_deref(), Some("Best model"));
        let levels = ["low", "max"].map(str::to_owned).to_vec();
        assert_eq!(models[0].efforts, Some(levels));
        assert_eq!(models[1].efforts, Some(Vec::new()), "no levels");
    }

    #[test]
    fn an_unknown_output_gives_no_models() {
        for text in [
            "",
            "\n\n",
            "{}",
            "[1, 2]",
            "{\"models\": 3}",
            "{\"models\": [1, {\"slug\": \"\"}, {\"value\": \"\"}]}",
            "Error: not logged in",
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"error\":\"x\"}}",
        ] {
            assert!(ModelFormat::Claude.parse(text).is_empty(), "{text}");
            assert!(ModelFormat::Codex.parse(text).is_empty(), "{text}");
        }
        let text = "Error: not logged in\n\n--flag\n a/one \nb/two\na/one\n";
        assert_eq!(
            values(&ModelFormat::Lines.parse(text)),
            ["a/one", "b/two"],
            "no messages, no flags, no model two times"
        );
    }

    #[test]
    fn the_levels_are_unknown_when_no_model_has_them() {
        let models = r#"{"models":[{"slug":"a"},{"slug":"b"}]}"#;
        let efforts = |text: &str| -> Vec<Option<Vec<String>>> {
            let models = ModelFormat::Codex.parse(text);
            models.into_iter().map(|model| model.efforts).collect()
        };
        assert_eq!(efforts(models), [None, None]);
        let levels = r#"{"models":[{"slug":"a"},
            {"slug":"b","supported_reasoning_levels":[{"effort":"low"},{"effort":"a\"b"}]}]}"#;
        assert_eq!(
            efforts(levels),
            [Some(Vec::new()), Some(vec!["low".to_owned()])]
        );
    }
}
