//! Validation and error-path tests for async research runners (Exa agent,
//! Perplexity async sonar, Parallel tasks & responses) and Parallel grounded
//! decisions.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use lookup_core::cache::PaidMode;
use lookup_core::client::{DecideCallOptions, LookupClient};
use lookup_core::code::{
    CodeCredentials, CodeEndpoints, CodeQuery, CodeRunContext, run_code_search,
};
use lookup_core::config::{
    CodeProvider, Config, DecideProvider, FirecrawlConfig, GitHubConfig, SecretsConfig,
};
use lookup_core::credentials::SecretBroker;
use lookup_core::credentials::github::GitHubAuth;
use lookup_core::decisions::{DecideEndpoints, DecisionQuestion, NoulCriteria};
use lookup_core::firecrawl_batch::{FirecrawlBatchError, FirecrawlBatchScrapeRequest};
use lookup_core::paid_fetch::{PaidEndpoints, PaidKeys};
use lookup_core::research::{
    ExaAgentRunRequest, ParallelResponseRequest, ParallelTaskRunRequest,
    PerplexityAsyncSonarRequest, ResearchError, ResearchPollConfig,
};
use lookup_core::search::SearchEndpoints;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fast_poll() -> ResearchPollConfig {
    ResearchPollConfig {
        poll_interval: Duration::from_millis(10),
        timeout: Duration::from_secs(2),
    }
}

#[tokio::test]
async fn research_runners_validate_blank_inputs_and_zero_timeout() {
    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            exa: Some("e-key".to_owned()),
            perplexity: Some("p-key".to_owned()),
            parallel: Some("par-key".to_owned()),
            ..PaidKeys::default()
        })
        .without_cache()
        .build()
        .unwrap();

    assert!(
        matches!(
            client
                .exa_agent_run(ExaAgentRunRequest::new("  "), PaidMode::Allowed)
                .await,
            Err(ResearchError::InvalidInput(_))
        ),
        "blank Exa agent query must error"
    );
    assert!(
        matches!(
            client
                .perplexity_async_sonar(PerplexityAsyncSonarRequest::new(" "), PaidMode::Allowed)
                .await,
            Err(ResearchError::InvalidInput(_))
        ),
        "blank Sonar prompt must error"
    );
    assert!(
        matches!(
            client
                .parallel_task_run(ParallelTaskRunRequest::new(" "), PaidMode::Allowed)
                .await,
            Err(ResearchError::InvalidInput(_))
        ),
        "blank Parallel task input must error"
    );
    assert!(
        matches!(
            client
                .parallel_response(
                    ParallelResponseRequest::new("ok").with_timeout(Duration::ZERO),
                    PaidMode::Allowed
                )
                .await,
            Err(ResearchError::InvalidInput(_))
        ),
        "zero Parallel response timeout must error"
    );
}

#[tokio::test]
async fn research_runners_surface_failed_job_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/agent/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "agent_run",
            "id": "exa-fail",
            "status": "failed",
            "createdAt": "2026-01-01T00:00:00Z",
            "output": { "text": "", "grounding": [] },
            "error": { "type": "internal_error", "code": "agent_error", "message": "upstream failure" },
            "costDollars": { "total": 0.0, "search": 0.0, "agentCompute": 0.0, "emails": 0.0, "phoneNumbers": 0.0 },
            "usage": { "agentComputeUnits": 0.0, "emails": 0.0, "phoneNumbers": 0.0, "searches": 0.0 }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/async/sonar"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "sonar-fail",
            "model": "sonar-pro",
            "created_at": 1_700_000_000,
            "status": "FAILED",
            "error_message": "quota exceeded"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/tasks/runs"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "run_id": "par-fail",
            "interaction_id": "int-f",
            "processor": "core",
            "status": "failed",
            "is_active": false,
            "error": { "ref_id": "r1", "message": "task aborted" }
        })))
        .mount(&server)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            exa: Some("e-key".to_owned()),
            perplexity: Some("p-key".to_owned()),
            parallel: Some("par-key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            exa: server.uri(),
            perplexity: server.uri(),
            parallel: server.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let exa_err = client
        .exa_agent_run(
            ExaAgentRunRequest::new("fail")
                .with_effort("high")
                .with_poll(fast_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap_err();
    assert_eq!(exa_err.to_string(), "exa: agent_error: upstream failure");
    let sonar_err = client
        .perplexity_async_sonar(
            PerplexityAsyncSonarRequest::new("fail")
                .with_model("sonar-pro")
                .with_system_prompt("be terse")
                .with_poll(fast_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap_err();
    assert_eq!(sonar_err.to_string(), "perplexity: quota exceeded");
    let par_err = client
        .parallel_task_run(
            ParallelTaskRunRequest::new("fail").with_poll(fast_poll()),
            PaidMode::Allowed,
        )
        .await
        .unwrap_err();
    assert_eq!(par_err.to_string(), "parallel: task aborted");
}

#[tokio::test]
async fn parallel_decide_validates_noul_choice_and_score_questions() {
    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            parallel: Some("par-key".to_owned()),
            ..PaidKeys::default()
        })
        .decide_endpoints(DecideEndpoints {
            parallel: "http://127.0.0.1:9".to_owned(),
            ..DecideEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let bad_noul = client
        .decide(
            DecideCallOptions::new(
                "state",
                BTreeMap::from([(
                    "q".to_owned(),
                    DecisionQuestion::Noul {
                        instructions: Some("is valid?".to_owned()),
                        criteria: Some(NoulCriteria {
                            true_criteria: Some("yes".to_owned()),
                            false_criteria: None,
                        }),
                    },
                )]),
            )
            .with_provider(DecideProvider::Parallel),
        )
        .await
        .unwrap_err();
    assert_eq!(
        bad_noul.to_string(),
        "parallel: Parallel noul decision `q` criteria requires both `true` and `false`"
    );

    let bad_choice = client
        .decide(
            DecideCallOptions::new(
                "state",
                BTreeMap::from([(
                    "c".to_owned(),
                    DecisionQuestion::Choice {
                        instructions: None,
                        criteria: BTreeMap::from([("only".to_owned(), None)]),
                    },
                )]),
            )
            .with_provider(DecideProvider::Parallel),
        )
        .await
        .unwrap_err();
    assert_eq!(
        bad_choice.to_string(),
        "parallel: Parallel choice decision `c` requires at least 2 choices"
    );

    let bad_score = client
        .decide(
            DecideCallOptions::new(
                "state",
                BTreeMap::from([(
                    "s".to_owned(),
                    DecisionQuestion::Score {
                        instructions: None,
                        criteria: vec!["only".to_owned()],
                    },
                )]),
            )
            .with_provider(DecideProvider::Parallel),
        )
        .await
        .unwrap_err();
    assert_eq!(
        bad_score.to_string(),
        "parallel: Parallel score decision `s` requires at least 2 rubric levels"
    );
}

#[tokio::test]
async fn firecrawl_batch_pagination_skips_cross_origin_next_link() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/batch/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "job-xorig"
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-xorig"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "status": "completed",
            "total": 1,
            "completed": 1,
            "data": [{ "markdown": "Page one", "metadata": { "url": "https://a.example.test/1" } }],
            "next": "https://evil.example.test/batch/scrape/job-xorig?skip=1"
        })))
        .mount(&srv)
        .await;

    let cfg = Config::default().with_firecrawl(|_| {
        FirecrawlConfig::default()
            .with_batch_poll_interval(Duration::from_millis(10))
            .with_batch_timeout(Duration::from_secs(2))
    });
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            firecrawl: Some("fc_xorig".to_owned()),
            ..PaidKeys::default()
        })
        .paid_endpoints(PaidEndpoints {
            firecrawl: srv.uri(),
            ..PaidEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let res = client
        .firecrawl_batch_scrape(
            FirecrawlBatchScrapeRequest::new(vec!["https://a.example.test/1".to_owned()]),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(res.pages.len(), 1);
    assert_eq!(
        res.notes,
        vec!["skipped cross-origin Firecrawl batch pagination link".to_owned()]
    );
}

#[tokio::test]
async fn firecrawl_batch_pagination_surfaces_upstream_http_error() {
    let err_srv = MockServer::start().await;
    let bad_next = format!("{}/batch/scrape/job-err/page2", err_srv.uri());
    Mock::given(method("POST"))
        .and(path("/batch/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "job-err"
        })))
        .mount(&err_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-err"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "status": "completed",
            "total": 2,
            "completed": 2,
            "data": [{ "markdown": "Page one" }],
            "next": bad_next
        })))
        .mount(&err_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-err/page2"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&err_srv)
        .await;

    let err_client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            firecrawl: Some("fc_err".to_owned()),
            ..PaidKeys::default()
        })
        .paid_endpoints(PaidEndpoints {
            firecrawl: err_srv.uri(),
            ..PaidEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();
    let err = err_client
        .firecrawl_batch_scrape(
            FirecrawlBatchScrapeRequest::new(vec!["https://a.example.test/1".to_owned()]),
            PaidMode::Allowed,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            FirecrawlBatchError::Upstream {
                operation: "batch_scrape",
                detail: _,
            }
        ),
        "expected upstream pagination error, got {err:?}"
    );
}

#[tokio::test]
async fn code_search_lazily_consults_secret_broker_for_each_fallback_engine() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.api/search/stream"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&srv)
        .await;
    let broker = Arc::new(SecretBroker::new(&SecretsConfig::default()).without_process_env());
    let auth = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        Arc::clone(&broker),
    )
    .unwrap();
    let creds = CodeCredentials::default();
    let endpoints = CodeEndpoints::default()
        .with_sourcegraph(srv.uri())
        .with_gitlab(srv.uri())
        .with_firecrawl(srv.uri());
    let ctx = CodeRunContext {
        order: &[
            CodeProvider::Sourcegraph,
            CodeProvider::GitLab,
            CodeProvider::Firecrawl,
        ],
        only: None,
        paid: PaidMode::Allowed,
        github_auth: &auth,
        credentials: &creds,
        secret_broker: Some(broker.as_ref()),
        endpoints: &endpoints,
    };

    let err = run_code_search(&CodeQuery::new("needle"), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "firecrawl: `FIRECRAWL_API_KEY` is not set");
}
