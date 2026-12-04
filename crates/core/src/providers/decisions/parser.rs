//! Shorthand and JSON parsers for [`DecisionQuestion`] specifications.
//!
//! Supported forms per spec string:
//! - Bare `noul`: `"Does this require auth?"`
//! - Named `noul`: `"auth=Does this require auth?"`
//! - Typed shorthand:
//!   - `noul:Does this require auth?`
//!   - `choice:a,b,c|Instructions` or `choice:a:Desc A,b:Desc B|Instructions`
//!   - `score:Low,Medium,High|How urgent is this?`
//!   - Each optionally prefixed with `NAME=`
//! - JSON object:
//!   `{"type":"choice","instructions":"...","criteria":{"a":"desc"}}`
//!   optionally prefixed with `NAME=`

use std::collections::BTreeMap;

use super::{DecisionQuestion, NoulCriteria};

/// Validates a question name (`1..=64` ASCII alphanumeric, `_`, or `-`).
#[must_use]
pub fn is_valid_decision_name(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= 64
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Validates a parsed [`DecisionQuestion`] against provider schema bounds.
///
/// # Errors
///
/// Returns a descriptive message when instructions or criteria violate schema
/// bounds.
pub fn validate_question(name: &str, question: &DecisionQuestion) -> Result<(), String> {
    if !is_valid_decision_name(name) {
        return Err(format!(
            "invalid decision name `{name}` (use 1 to 64 ASCII letters, digits, `_`, or `-`)"
        ));
    }
    match question {
        DecisionQuestion::Noul {
            instructions,
            criteria,
        } => {
            let has_instr = instructions
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let has_crit = criteria.as_ref().is_some_and(|c| {
                c.true_criteria
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                    || c.false_criteria
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
            });
            if !has_instr && !has_crit {
                return Err(format!(
                    "noul decision `{name}` requires non-empty `instructions` or `criteria`"
                ));
            }
            Ok(())
        }
        DecisionQuestion::Choice {
            instructions: _,
            criteria,
        } => {
            if criteria.is_empty() || criteria.len() > 255 {
                return Err(format!(
                    "choice decision `{name}` requires between 1 and 255 choices"
                ));
            }
            for choice_name in criteria.keys() {
                if choice_name.trim().is_empty() {
                    return Err(format!(
                        "choice decision `{name}` contains an empty choice label"
                    ));
                }
            }
            Ok(())
        }
        DecisionQuestion::Score {
            instructions: _,
            criteria,
        } => {
            if criteria.is_empty() || criteria.len() > 10 {
                return Err(format!(
                    "score decision `{name}` requires between 1 and 10 rubric levels"
                ));
            }
            for level in criteria {
                if level.trim().is_empty() {
                    return Err(format!(
                        "score decision `{name}` contains an empty rubric level"
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Parses one decision spec string (shorthand or JSON object) into
/// `(name, DecisionQuestion)`.
///
/// # Errors
///
/// Returns a descriptive error on malformed JSON, empty prompts, invalid
/// criteria, or invalid names.
pub fn parse_decision_spec(raw: &str, index: usize) -> Result<(String, DecisionQuestion), String> {
    parse_decision_spec_with_prefix(raw, index, "q")
}

fn parse_decision_spec_with_prefix(
    raw: &str,
    index: usize,
    default_prefix: &str,
) -> Result<(String, DecisionQuestion), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "empty decision specification at position {}",
            index + 1
        ));
    }

    let (name, body) = split_optional_name(trimmed, index, default_prefix);
    let question = if body.starts_with('{') {
        serde_json::from_str::<DecisionQuestion>(body)
            .map_err(|err| format!("invalid JSON decision `{name}`: {err}"))?
    } else if let Some(rest) = body.strip_prefix("noul:") {
        parse_noul_shorthand(name.as_str(), rest)?
    } else if let Some(rest) = body.strip_prefix("choice:") {
        parse_choice_shorthand(name.as_str(), rest)?
    } else if let Some(rest) = body.strip_prefix("score:") {
        parse_score_shorthand(name.as_str(), rest)?
    } else {
        DecisionQuestion::Noul {
            instructions: Some(body.to_owned()),
            criteria: None,
        }
    };

    let normalized = normalize_question(question);
    validate_question(&name, &normalized)?;
    Ok((name, normalized))
}

/// Parses a slice of decision spec strings into a deterministic ordered map,
/// rejecting duplicate question names.
///
/// # Errors
///
/// Returns a descriptive error on invalid specs or duplicate question names.
pub fn parse_decision_specs(raw: &[String]) -> Result<BTreeMap<String, DecisionQuestion>, String> {
    parse_decision_specs_with_prefix(raw, "q")
}

/// Parses a slice of decision spec strings using `default_prefix` for unnamed
/// specs (for example `"decide_q"` to avoid collisions with inline search
/// decisions), rejecting duplicate question names.
///
/// # Errors
///
/// Returns a descriptive error on invalid specs or duplicate question names.
pub fn parse_decision_specs_with_prefix(
    raw: &[String],
    default_prefix: &str,
) -> Result<BTreeMap<String, DecisionQuestion>, String> {
    let mut questions = BTreeMap::new();
    for (idx, item) in raw.iter().enumerate() {
        let (name, question) = parse_decision_spec_with_prefix(item, idx, default_prefix)?;
        if questions.insert(name.clone(), question).is_some() {
            return Err(format!("duplicate decision name `{name}`"));
        }
    }
    Ok(questions)
}

/// Parses a JSON object mapping question names to [`DecisionQuestion`] values
/// (used by `--questions-file` and MCP structured inputs).
///
/// # Errors
///
/// Returns a descriptive error on invalid JSON, empty maps, or invalid
/// questions.
pub fn parse_questions_json(raw: &str) -> Result<BTreeMap<String, DecisionQuestion>, String> {
    let parsed: BTreeMap<String, DecisionQuestion> =
        serde_json::from_str(raw).map_err(|err| format!("invalid questions JSON object: {err}"))?;
    if parsed.is_empty() {
        return Err("questions JSON object must contain at least one question".to_owned());
    }
    let mut out = BTreeMap::new();
    for (name, question) in parsed {
        let normalized = normalize_question(question);
        validate_question(&name, &normalized)?;
        out.insert(name, normalized);
    }
    Ok(out)
}

fn split_optional_name<'a>(
    trimmed: &'a str,
    index: usize,
    default_prefix: &str,
) -> (String, &'a str) {
    if trimmed.starts_with('{') {
        return (format!("{default_prefix}{}", index + 1), trimmed);
    }
    if let Some((lhs, rhs)) = trimmed.split_once('=') {
        let candidate = lhs.trim();
        let rest = rhs.trim();
        if is_valid_decision_name(candidate) && !rest.is_empty() {
            return (candidate.to_owned(), rest);
        }
    }
    (format!("{default_prefix}{}", index + 1), trimmed)
}

fn parse_noul_shorthand(name: &str, body: &str) -> Result<DecisionQuestion, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(format!("empty noul prompt for `{name}`"));
    }
    Ok(DecisionQuestion::Noul {
        instructions: Some(trimmed.to_owned()),
        criteria: None,
    })
}

fn parse_choice_shorthand(name: &str, body: &str) -> Result<DecisionQuestion, String> {
    let (criteria_part, instructions) = split_instructions(body);
    let mut criteria = BTreeMap::new();
    for entry in criteria_part.split(',') {
        let piece = entry.trim();
        if piece.is_empty() {
            continue;
        }
        let (label, desc) = piece.split_once(':').map_or_else(
            || (piece.to_owned(), None),
            |(lhs, rhs)| {
                let d = rhs.trim();
                (lhs.trim().to_owned(), (!d.is_empty()).then(|| d.to_owned()))
            },
        );
        if label.is_empty() {
            return Err(format!(
                "choice decision `{name}` contains an empty choice label"
            ));
        }
        if criteria.insert(label.clone(), desc).is_some() {
            return Err(format!(
                "choice decision `{name}` contains duplicate choice `{label}`"
            ));
        }
    }
    if criteria.is_empty() {
        return Err(format!(
            "choice decision `{name}` requires at least one choice before `|`"
        ));
    }
    Ok(DecisionQuestion::Choice {
        instructions,
        criteria,
    })
}

fn parse_score_shorthand(name: &str, body: &str) -> Result<DecisionQuestion, String> {
    let (criteria_part, instructions) = split_instructions(body);
    let criteria: Vec<String> = criteria_part
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if criteria.is_empty() {
        return Err(format!(
            "score decision `{name}` requires at least one rubric level"
        ));
    }
    Ok(DecisionQuestion::Score {
        instructions,
        criteria,
    })
}

fn split_instructions(body: &str) -> (&str, Option<String>) {
    body.split_once('|').map_or_else(
        || (body.trim(), None),
        |(lhs, rhs)| {
            let trimmed = rhs.trim();
            (
                lhs.trim(),
                (!trimmed.is_empty()).then(|| trimmed.to_owned()),
            )
        },
    )
}

fn normalize_question(question: DecisionQuestion) -> DecisionQuestion {
    match question {
        DecisionQuestion::Noul {
            instructions,
            criteria,
        } => DecisionQuestion::Noul {
            instructions: instructions
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            criteria: criteria.map(|c| NoulCriteria {
                true_criteria: c
                    .true_criteria
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
                false_criteria: c
                    .false_criteria
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            }),
        },
        DecisionQuestion::Choice {
            instructions,
            criteria,
        } => DecisionQuestion::Choice {
            instructions: instructions
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            criteria: criteria
                .into_iter()
                .map(|(k, v)| {
                    (
                        k.trim().to_owned(),
                        v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
                    )
                })
                .collect(),
        },
        DecisionQuestion::Score {
            instructions,
            criteria,
        } => DecisionQuestion::Score {
            instructions: instructions
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            criteria: criteria.into_iter().map(|s| s.trim().to_owned()).collect(),
        },
    }
}
