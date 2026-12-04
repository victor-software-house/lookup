//! Explicit `Deserialize` implementations for [`DecisionQuestion`] and
//! [`DecisionAnswer`] avoiding serde's buffered `Content` path while
//! preserving `{ "type": "noul"|"choice"|"score"|"refusal", ... }` JSON wire
//! format and strict unknown-field rejection.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_json::{Map, Value};

use super::{DecisionAnswer, DecisionQuestion, NoulCriteria, NoulVerdict};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoulQuestionFields {
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    criteria: Option<NoulCriteria>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChoiceQuestionFields {
    #[serde(default)]
    instructions: Option<String>,
    criteria: BTreeMap<String, Option<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScoreQuestionFields {
    #[serde(default)]
    instructions: Option<String>,
    criteria: Vec<String>,
}

impl<'de> Deserialize<'de> for DecisionQuestion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut map = Map::<String, Value>::deserialize(deserializer)?;
        let kind = extract_type_tag(&mut map)?;
        let rest = Value::Object(map);
        match kind.as_str() {
            "noul" => {
                let fields: NoulQuestionFields =
                    serde_json::from_value(rest).map_err(de::Error::custom)?;
                Ok(Self::Noul {
                    instructions: fields.instructions,
                    criteria: fields.criteria,
                })
            }
            "choice" => {
                let fields: ChoiceQuestionFields =
                    serde_json::from_value(rest).map_err(de::Error::custom)?;
                Ok(Self::Choice {
                    instructions: fields.instructions,
                    criteria: fields.criteria,
                })
            }
            "score" => {
                let fields: ScoreQuestionFields =
                    serde_json::from_value(rest).map_err(de::Error::custom)?;
                Ok(Self::Score {
                    instructions: fields.instructions,
                    criteria: fields.criteria,
                })
            }
            other => Err(de::Error::unknown_variant(
                other,
                &["noul", "choice", "score"],
            )),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoulAnswerFields {
    probability: f64,
    verdict: NoulVerdict,
    unsettled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChoiceAnswerFields {
    choice: String,
    confidence: f64,
    unsettled: bool,
    #[serde(default)]
    probabilities: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScoreAnswerFields {
    score: f64,
    confidence: f64,
    unsettled: bool,
    #[serde(default)]
    legend: BTreeMap<String, String>,
    #[serde(default)]
    probabilities: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefusalAnswerFields {
    #[serde(default)]
    reason: Option<String>,
    unsettled: bool,
}

impl<'de> Deserialize<'de> for DecisionAnswer {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut map = Map::<String, Value>::deserialize(deserializer)?;
        let kind = extract_type_tag(&mut map)?;
        let rest = Value::Object(map);
        match kind.as_str() {
            "noul" => {
                let fields: NoulAnswerFields =
                    serde_json::from_value(rest).map_err(de::Error::custom)?;
                Ok(Self::Noul {
                    probability: fields.probability,
                    verdict: fields.verdict,
                    unsettled: fields.unsettled,
                })
            }
            "choice" => {
                let fields: ChoiceAnswerFields =
                    serde_json::from_value(rest).map_err(de::Error::custom)?;
                Ok(Self::Choice {
                    choice: fields.choice,
                    confidence: fields.confidence,
                    unsettled: fields.unsettled,
                    probabilities: fields.probabilities,
                })
            }
            "score" => {
                let fields: ScoreAnswerFields =
                    serde_json::from_value(rest).map_err(de::Error::custom)?;
                Ok(Self::Score {
                    score: fields.score,
                    confidence: fields.confidence,
                    unsettled: fields.unsettled,
                    legend: fields.legend,
                    probabilities: fields.probabilities,
                })
            }
            "refusal" => {
                let fields: RefusalAnswerFields =
                    serde_json::from_value(rest).map_err(de::Error::custom)?;
                Ok(Self::Refusal {
                    reason: fields.reason,
                    unsettled: fields.unsettled,
                })
            }
            other => Err(de::Error::unknown_variant(
                other,
                &["noul", "choice", "score", "refusal"],
            )),
        }
    }
}

fn extract_type_tag<E: de::Error>(map: &mut Map<String, Value>) -> Result<String, E> {
    let raw = map.remove("type").ok_or_else(|| E::missing_field("type"))?;
    match raw {
        Value::String(tag) => Ok(tag),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            Err(E::custom("`type` must be a string"))
        }
    }
}
