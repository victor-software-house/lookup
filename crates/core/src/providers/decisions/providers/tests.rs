use std::collections::BTreeMap;

use insta::{Settings, assert_json_snapshot};
use lookup_perplexity_api::types::Answer as PplxAnswer;
use lookup_typesafe_api::types::{Answer as TsAnswer, ScoreAnswerLegendValue as TsLegendValue};
use rstest::{Context, rstest};
use serde_json::{Value, json};

use super::{
    DecisionCalibration, DecisionQuestion, build_perplexity_questions, build_typesafe_questions,
    decode_perplexity_answer, decode_typesafe_answer, render_ts_legend,
};
use crate::providers::decisions::NoulCriteria;

fn sample_questions() -> BTreeMap<String, DecisionQuestion> {
    BTreeMap::from([
        (
            "defect".to_owned(),
            DecisionQuestion::Noul {
                instructions: Some("Is there a defect?".to_owned()),
                criteria: Some(NoulCriteria {
                    true_criteria: Some("Confirmed fault".to_owned()),
                    false_criteria: Some("Working as intended".to_owned()),
                }),
            },
        ),
        (
            "sentiment".to_owned(),
            DecisionQuestion::Choice {
                instructions: Some("Pick tone".to_owned()),
                criteria: BTreeMap::from([
                    ("pos".to_owned(), Some("Positive".to_owned())),
                    ("neg".to_owned(), None),
                ]),
            },
        ),
        (
            "severity".to_owned(),
            DecisionQuestion::Score {
                instructions: Some("Rate severity".to_owned()),
                criteria: vec!["Minor".to_owned(), "Severe".to_owned()],
            },
        ),
    ])
}

fn case_settings(ctx: &Context) -> Settings {
    let mut settings = Settings::clone_current();
    if let Some(desc) = ctx.description {
        settings.set_snapshot_suffix(desc);
    }
    settings.set_prepend_module_to_snapshot(false);
    settings
}

#[test]
fn build_typesafe_and_perplexity_questions_serialize_all_variants() {
    let questions = sample_questions();
    let ts_wire = build_typesafe_questions(&questions);
    let pplx_wire = build_perplexity_questions(&questions);
    let mut settings = Settings::clone_current();
    settings.set_prepend_module_to_snapshot(false);
    settings.bind(|| {
        assert_json_snapshot!("typesafe_questions_wire", ts_wire);
        assert_json_snapshot!("perplexity_questions_wire", pplx_wire);
    });
}

#[rstest]
#[case::text(TsLegendValue::Text(Box::new("Minor".to_owned())), "Minor")]
#[case::map(
    TsLegendValue::AnyMap(Box::new(BTreeMap::from([("label".to_owned(), json!("Major"))]))),
    r#"{"label":"Major"}"#
)]
#[case::list(TsLegendValue::AnyList(Box::new(vec![json!("a"), json!(1)])), r#"["a",1]"#)]
#[case::unknown(TsLegendValue::Unknown(Box::new(json!(42))), "42")]
fn render_ts_legend_handles_all_wire_shapes(#[case] value: TsLegendValue, #[case] expected: &str) {
    assert_eq!(render_ts_legend(value), expected);
}

#[rstest]
#[case::noul(json!({ "type": "noul", "noul": 0.9 }))]
#[case::choice(json!({
    "type": "choice",
    "choice": "pos",
    "confidence": 0.8,
    "probabilities": { "pos": 0.8, "neg": 0.2 }
}))]
#[case::score(json!({
    "type": "score",
    "score": 1.0,
    "confidence": 0.75,
    "legend": { "0": "Minor", "1": { "k": "v" }, "2": ["x"], "3": 9 },
    "probabilities": { "0": 0.25, "1": 0.75 }
}))]
#[case::box_refusal(json!({
    "type": "box",
    "box": { "top": 0.0, "left": 0.0, "bottom": 10.0, "right": 10.0 }
}))]
#[case::unknown_refusal(json!({ "type": "future_variant", "value": 1 }))]
fn decode_typesafe_answer_handles_every_variant(#[context] ctx: Context, #[case] raw: Value) {
    let answer: TsAnswer = serde_json::from_value(raw).unwrap();
    let decoded = decode_typesafe_answer(answer, DecisionCalibration::default());
    case_settings(&ctx).bind(|| assert_json_snapshot!(decoded));
}

#[rstest]
#[case::noul(json!({ "type": "noul", "noul": 0.9 }))]
#[case::choice(json!({
    "type": "choice",
    "choice": "pos",
    "confidence": 0.8,
    "probabilities": { "pos": 0.8, "neg": 0.2 }
}))]
#[case::score(json!({
    "type": "score",
    "score": 1.0,
    "confidence": 0.75,
    "legend": { "0": "Minor", "1": { "k": "v" }, "2": ["x"], "3": 9 },
    "probabilities": { "0": 0.25, "1": 0.75 }
}))]
#[case::locate_refusal(json!({ "type": "locate", "spans": [] }))]
#[case::unknown_refusal(json!({ "type": "future_variant", "value": 1 }))]
fn decode_perplexity_answer_handles_every_variant(#[context] ctx: Context, #[case] raw: Value) {
    let answer: PplxAnswer = serde_json::from_value(raw).unwrap();
    let decoded = decode_perplexity_answer(answer, DecisionCalibration::default());
    case_settings(&ctx).bind(|| assert_json_snapshot!(decoded));
}
