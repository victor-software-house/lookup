//! Serde wire-format tests for [`DecisionQuestion`] and [`DecisionAnswer`].

use lookup_core::decisions::{DecisionAnswer, DecisionQuestion};
use rstest::rstest;

#[test]
fn decision_question_and_answer_serde_roundtrip() {
    let q_noul: DecisionQuestion =
        serde_json::from_str(r#"{"type":"noul","instructions":"Active?"}"#).unwrap();
    assert!(matches!(
        q_noul,
        DecisionQuestion::Noul {
            instructions: _,
            criteria: _
        }
    ));

    let q_choice: DecisionQuestion =
        serde_json::from_str(r#"{"type":"choice","criteria":{"a":null,"b":"preferred"}}"#).unwrap();
    assert!(matches!(
        q_choice,
        DecisionQuestion::Choice {
            instructions: _,
            criteria: _
        }
    ));

    let q_score: DecisionQuestion =
        serde_json::from_str(r#"{"type":"score","criteria":["low","high"]}"#).unwrap();
    assert!(matches!(
        q_score,
        DecisionQuestion::Score {
            instructions: _,
            criteria: _
        }
    ));

    let a_noul: DecisionAnswer = serde_json::from_str(
        r#"{"type":"noul","probability":0.9,"verdict":"yes","unsettled":false}"#,
    )
    .unwrap();
    assert!(matches!(
        a_noul,
        DecisionAnswer::Noul {
            probability: _,
            verdict: _,
            unsettled: _
        }
    ));

    let a_choice: DecisionAnswer = serde_json::from_str(
        r#"{"type":"choice","choice":"b","confidence":0.9,"unsettled":false}"#,
    )
    .unwrap();
    assert!(matches!(
        a_choice,
        DecisionAnswer::Choice {
            choice: _,
            confidence: _,
            unsettled: _,
            probabilities: _
        }
    ));

    let a_score: DecisionAnswer =
        serde_json::from_str(r#"{"type":"score","score":0.8,"confidence":0.9,"unsettled":false}"#)
            .unwrap();
    assert!(matches!(
        a_score,
        DecisionAnswer::Score {
            score: _,
            confidence: _,
            unsettled: _,
            legend: _,
            probabilities: _
        }
    ));

    let a_refusal: DecisionAnswer =
        serde_json::from_str(r#"{"type":"refusal","reason":"out of scope","unsettled":true}"#)
            .unwrap();
    assert!(matches!(
        a_refusal,
        DecisionAnswer::Refusal {
            reason: _,
            unsettled: _
        }
    ));
}

#[rstest]
#[case::missing_type(r#"{"instructions":"missing type"}"#, "missing field `type`")]
#[case::non_string_type(r#"{"type":123}"#, "`type` must be a string")]
#[case::unknown_variant(r#"{"type":"bogus"}"#, "unknown variant `bogus`")]
fn decision_question_rejects_invalid_tags(#[case] raw: &str, #[case] expected: &str) {
    let err = serde_json::from_str::<DecisionQuestion>(raw).unwrap_err();
    assert!(
        err.to_string().contains(expected),
        "expected `{expected}` in `{err}`"
    );
}

#[rstest]
#[case::missing_type(r#"{"unsettled":true}"#, "missing field `type`")]
#[case::unknown_variant(r#"{"type":"bogus"}"#, "unknown variant `bogus`")]
fn decision_answer_rejects_invalid_tags(#[case] raw: &str, #[case] expected: &str) {
    let err = serde_json::from_str::<DecisionAnswer>(raw).unwrap_err();
    assert!(
        err.to_string().contains(expected),
        "expected `{expected}` in `{err}`"
    );
}
