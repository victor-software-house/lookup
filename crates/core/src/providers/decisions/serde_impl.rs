//! Explicit `Deserialize` implementations for [`DecisionQuestion`] and
//! [`DecisionAnswer`] avoiding serde's buffered `Content` path while
//! preserving `{ "type": "noul"|"choice"|"score"|"refusal", ... }` JSON wire
//! format and strict unknown-field rejection.

use std::collections::BTreeMap;

use serde::{
    Deserialize,
    de::{DeserializeOwned, Deserializer, Error as DeError},
};
use serde_json::{Map, Value};

use super::{DecisionAnswer, DecisionQuestion, NoulCriteria, NoulVerdict};

impl<'de> Deserialize<'de> for DecisionQuestion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut map = Map::<String, Value>::deserialize(deserializer)?;
        let kind = extract_type_tag(&mut map)?;
        match kind.as_str() {
            "noul" => {
                let instructions: Option<String> = take_optional(&mut map, "instructions")?;
                let criteria: Option<NoulCriteria> = take_optional(&mut map, "criteria")?;
                reject_unknown(&map, &["instructions", "criteria"])?;
                Ok(Self::Noul {
                    instructions,
                    criteria,
                })
            }
            "choice" => {
                let instructions: Option<String> = take_optional(&mut map, "instructions")?;
                let criteria: BTreeMap<String, Option<String>> =
                    take_required(&mut map, "criteria")?;
                reject_unknown(&map, &["instructions", "criteria"])?;
                Ok(Self::Choice {
                    instructions,
                    criteria,
                })
            }
            "score" => {
                let instructions: Option<String> = take_optional(&mut map, "instructions")?;
                let criteria: Vec<String> = take_required(&mut map, "criteria")?;
                reject_unknown(&map, &["instructions", "criteria"])?;
                Ok(Self::Score {
                    instructions,
                    criteria,
                })
            }
            other => Err(DeError::unknown_variant(
                other,
                &["noul", "choice", "score"],
            )),
        }
    }
}

impl<'de> Deserialize<'de> for DecisionAnswer {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut map = Map::<String, Value>::deserialize(deserializer)?;
        let kind = extract_type_tag(&mut map)?;
        match kind.as_str() {
            "noul" => {
                let probability: f64 = take_required(&mut map, "probability")?;
                let verdict: NoulVerdict = take_required(&mut map, "verdict")?;
                let unsettled: bool = take_required(&mut map, "unsettled")?;
                reject_unknown(&map, &["probability", "verdict", "unsettled"])?;
                Ok(Self::Noul {
                    probability,
                    verdict,
                    unsettled,
                })
            }
            "choice" => {
                let choice: String = take_required(&mut map, "choice")?;
                let confidence: f64 = take_required(&mut map, "confidence")?;
                let unsettled: bool = take_required(&mut map, "unsettled")?;
                let probabilities: BTreeMap<String, f64> =
                    take_optional(&mut map, "probabilities")?.unwrap_or_default();
                reject_unknown(
                    &map,
                    &["choice", "confidence", "unsettled", "probabilities"],
                )?;
                Ok(Self::Choice {
                    choice,
                    confidence,
                    unsettled,
                    probabilities,
                })
            }
            "score" => {
                let score: f64 = take_required(&mut map, "score")?;
                let confidence: f64 = take_required(&mut map, "confidence")?;
                let unsettled: bool = take_required(&mut map, "unsettled")?;
                let legend: BTreeMap<String, String> =
                    take_optional(&mut map, "legend")?.unwrap_or_default();
                let probabilities: BTreeMap<String, f64> =
                    take_optional(&mut map, "probabilities")?.unwrap_or_default();
                reject_unknown(
                    &map,
                    &[
                        "score",
                        "confidence",
                        "unsettled",
                        "legend",
                        "probabilities",
                    ],
                )?;
                Ok(Self::Score {
                    score,
                    confidence,
                    unsettled,
                    legend,
                    probabilities,
                })
            }
            "refusal" => {
                let reason: Option<String> = take_optional(&mut map, "reason")?;
                let unsettled: bool = take_required(&mut map, "unsettled")?;
                reject_unknown(&map, &["reason", "unsettled"])?;
                Ok(Self::Refusal { reason, unsettled })
            }
            other => Err(DeError::unknown_variant(
                other,
                &["noul", "choice", "score", "refusal"],
            )),
        }
    }
}

fn extract_type_tag<E: DeError>(map: &mut Map<String, Value>) -> Result<String, E> {
    let raw = map.remove("type").ok_or_else(|| E::missing_field("type"))?;
    match raw {
        Value::String(tag) => Ok(tag),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            Err(E::custom("`type` must be a string"))
        }
    }
}

fn take_required<T: DeserializeOwned, E: DeError>(
    map: &mut Map<String, Value>,
    field: &'static str,
) -> Result<T, E> {
    let raw = map.remove(field).ok_or_else(|| E::missing_field(field))?;
    serde_json::from_value(raw).map_err(E::custom)
}

fn take_optional<T: DeserializeOwned, E: DeError>(
    map: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<T>, E> {
    match map.remove(field) {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => serde_json::from_value(raw).map(Some).map_err(E::custom),
    }
}

fn reject_unknown<E: DeError>(
    map: &Map<String, Value>,
    expected: &'static [&'static str],
) -> Result<(), E> {
    if let Some(unknown) = map.keys().next() {
        return Err(E::unknown_field(unknown, expected));
    }
    Ok(())
}
