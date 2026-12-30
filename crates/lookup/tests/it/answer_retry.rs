//! Integration tests for bounded HTTP 429 `Retry-After` retries on Perplexity
//! `lookup answer` before falling back to Exa.

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use lookup::{
    answer::{AnswerEndpoints, AnswerQuery, AnswerResult, AnswerRetryPolicy, run_answer},
    cache::PaidMode,
    client::{AnswerCallOptions, LookupClient},
    config::{AnswerConfig, Config, PerplexityEffort, PerplexityTarget, default_answer_order},
    paid_fetch::PaidKeys,
};
use rstest::rstest;
use wiremock::{
    Mock, MockServer, Request, Respond, ResponseTemplate,
    matchers::{header, method, path},
};

const PPLX_SECRET: &str = "pplx-retry-429-secret-999";
const EXA_SECRET: &str = "exa-retry-429-secret-111";
const QUESTION: &str = "How do Rust workspace lints work?";

/// Answers HTTP 429 to the first `fail_count` requests, then succeeds after
/// `success_delay`.
struct SequenceResponder {
    hits: AtomicUsize,
    fail_count: usize,
    retry_after: &'static str,
    success_delay: Duration,
}

impl Respond for SequenceResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        if self.hits.fetch_add(1, Ordering::SeqCst) < self.fail_count {
            ResponseTemplate::new(429)
                .insert_header("retry-after", self.retry_after)
                .set_body_string("rate limited")
        } else {
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/pplx-agent.json"), "application/json")
                .set_delay(self.success_delay)
        }
    }
}

async fn mock_pplx(
    fail_count: usize,
    retry_after: &'static str,
    success_delay: Duration,
    calls: u64,
) -> MockServer {
    let pplx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/agent"))
        .and(header("authorization", format!("Bearer {PPLX_SECRET}")))
        .respond_with(SequenceResponder {
            hits: AtomicUsize::new(0),
            fail_count,
            retry_after,
            success_delay,
        })
        .expect(calls)
        .mount(&pplx)
        .await;
    pplx
}

async fn mock_exa(calls: u64) -> MockServer {
    let exa = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/answer"))
        .and(header("x-api-key", EXA_SECRET))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(include_str!("fixtures/exa-answer.json"), "application/json"),
        )
        .expect(calls)
        .mount(&exa)
        .await;
    exa
}

fn paid_keys() -> PaidKeys {
    PaidKeys {
        perplexity: Some(PPLX_SECRET.to_owned()),
        exa: Some(EXA_SECRET.to_owned()),
        ..PaidKeys::default()
    }
}

fn endpoints(pplx: &MockServer, exa: &MockServer) -> AnswerEndpoints {
    AnswerEndpoints {
        perplexity: pplx.uri(),
        exa: exa.uri(),
        ..AnswerEndpoints::default()
    }
}

async fn answer(
    pplx: &MockServer,
    exa: &MockServer,
    timeout: Duration,
    retry_429: AnswerRetryPolicy,
) -> AnswerResult {
    let query = AnswerQuery {
        question: QUESTION.to_owned(),
        perplexity_target: PerplexityTarget::Effort(PerplexityEffort::Fast),
        timeout,
        retry_429,
    };
    run_answer(
        &query,
        &default_answer_order(),
        None,
        PaidMode::Allowed,
        &paid_keys(),
        &endpoints(pplx, exa),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn perplexity_429_with_retry_after_1_retries_and_returns_perplexity_answer() {
    let pplx = mock_pplx(1, "1", Duration::ZERO, 2).await;
    let exa = mock_exa(0).await;

    let config = Config {
        answer: AnswerConfig {
            order: default_answer_order(),
            retry_429_max_retries: 2,
            retry_429_max_wait: Duration::from_secs(5),
        },
        ..Config::default()
    };
    let client = LookupClient::builder()
        .config(config)
        .without_cache()
        .keys(paid_keys())
        .answer_endpoints(endpoints(&pplx, &exa))
        .build()
        .unwrap();

    let started = Instant::now();
    let result = client
        .answer(AnswerCallOptions::new(QUESTION))
        .await
        .unwrap();

    assert_eq!(result.method, "perplexity-agent");
    assert!(result.answer.contains("[workspace.lints]"));
    assert_eq!(result.notes, Vec::<String>::new());
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "expected retry to wait for retry-after: 1, elapsed={:?}",
        started.elapsed()
    );
    pplx.verify().await;
    exa.verify().await;
}

#[rstest]
#[case::retry_count("0", 1, Duration::from_secs(5), 2)]
#[case::total_wait_budget("1", 4, Duration::from_secs(1), 2)]
#[case::retry_after_over_budget("30", 3, Duration::from_secs(5), 1)]
#[tokio::test]
async fn perplexity_429_past_a_retry_bound_falls_back_to_exa(
    #[case] retry_after: &'static str,
    #[case] max_retries: usize,
    #[case] max_wait: Duration,
    #[case] pplx_calls: u64,
) {
    let pplx = mock_pplx(5, retry_after, Duration::ZERO, pplx_calls).await;
    let exa = mock_exa(1).await;

    let started = Instant::now();
    let result = answer(
        &pplx,
        &exa,
        Duration::from_mins(1),
        AnswerRetryPolicy {
            max_retries,
            max_wait,
        },
    )
    .await;

    assert_eq!(result.method, "exa-answer");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "should not sleep past the retry bounds, elapsed={:?}",
        started.elapsed()
    );
    assert_eq!(result.notes.len(), 1);
    assert!(result.notes[0].starts_with("skipped perplexity: "));
    assert!(
        result.notes[0].contains("429"),
        "expected HTTP 429 in fallback note: {:?}",
        result.notes
    );
    pplx.verify().await;
    exa.verify().await;
}

#[tokio::test]
async fn perplexity_429_retry_stops_at_the_request_timeout_and_falls_back_to_exa() {
    // The retried response takes less than the timeout on its own, but not
    // after the 1s wait.
    let pplx = mock_pplx(1, "1", Duration::from_millis(2_500), 2).await;
    let exa = mock_exa(1).await;

    let result = answer(
        &pplx,
        &exa,
        Duration::from_secs(3),
        AnswerRetryPolicy::default(),
    )
    .await;

    assert_eq!(result.method, "exa-answer");
    assert_eq!(result.notes.len(), 1);
    assert!(
        result.notes[0].starts_with("skipped perplexity: Perplexity request did not finish"),
        "expected the timeout in the fallback note: {:?}",
        result.notes
    );
    pplx.verify().await;
    exa.verify().await;
}
