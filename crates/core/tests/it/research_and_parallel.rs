//! Validation and error-path tests for async research runners (Exa agent,
//! Perplexity async sonar, Parallel tasks & responses) and Parallel grounded
//! decisions.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use lookup_core::cache::{CachePolicy, CacheStatus, PaidMode};
use lookup_core::client::{DecideCallOptions, LookupClient, PkgCallOptions};
use lookup_core::code::{
    CodeCredentials, CodeEndpoints, CodeQuery, CodeRunContext, run_code_search,
};
use lookup_core::config::{
    CodeProvider, Config, DecideProvider, FirecrawlConfig, GitHubConfig, PkgProvider, SecretsConfig,
};
use lookup_core::credentials::SecretBroker;
use lookup_core::credentials::github::GitHubAuth;
use lookup_core::decisions::{DecideEndpoints, DecisionQuestion, NoulCriteria};
use lookup_core::firecrawl_batch::FirecrawlBatchScrapeRequest;
use lookup_core::paid_fetch::{PaidEndpoints, PaidKeys};
use lookup_core::pkg::{PkgEcosystem, PkgEndpoints};
use lookup_core::research::{
    ExaAgentRunRequest, ParallelResponseRequest, ParallelTaskRunRequest,
    PerplexityAsyncSonarRequest, ResearchError, ResearchPollConfig,
};
use lookup_core::search::SearchEndpoints;
use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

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
async fn firecrawl_batch_pagination_preserves_collected_pages_on_http_error() {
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
    let res = err_client
        .firecrawl_batch_scrape(
            FirecrawlBatchScrapeRequest::new(vec!["https://a.example.test/1".to_owned()]),
            PaidMode::Allowed,
        )
        .await
        .unwrap();
    assert_eq!(res.pages.len(), 1);
    assert_eq!(res.pages[0].markdown, "Page one");
    assert_eq!(
        res.notes,
        vec!["stopped Firecrawl batch pagination: HTTP 502".to_owned()]
    );
}

#[tokio::test]
async fn osv_follows_next_page_token_without_truncating_to_query_limit() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .and(body_string_contains("page-2-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [{ "id": "GHSA-0003", "summary": "Third advisory" }]
        })))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [
                { "id": "GHSA-0001", "summary": "First advisory" },
                { "id": "GHSA-0002", "summary": "Second advisory" }
            ],
            "next_page_token": "page-2-tok"
        })))
        .mount(&srv)
        .await;

    let client = LookupClient::builder()
        .pkg_endpoints(PkgEndpoints::default().with_osv(srv.uri()))
        .without_cache()
        .build()
        .unwrap();
    let res = client
        .pkg(
            PkgCallOptions::new("acme-crate")
                .with_provider(PkgProvider::Osv)
                .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo).with_limit(1)),
        )
        .await
        .unwrap();
    assert_eq!(res.results.len(), 1);
    assert_eq!(res.results[0].advisories.len(), 3);
    assert_eq!(
        res.results[0].description,
        "3 OSV advisory(ies) for acme-crate"
    );
}

#[tokio::test]
async fn github_oauth_manifest_rejects_oversized_response_cap() {
    let srv = MockServer::start().await;
    let oversized = "x".repeat(70 * 1024);
    Mock::given(method("GET"))
        .and(path("/app.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(oversized))
        .mount(&srv)
        .await;

    let broker = Arc::new(SecretBroker::new(&SecretsConfig::default()).without_process_env());
    let cfg = GitHubConfig::default()
        .with_oauth_client_id("")
        .with_oauth_client_id_url(format!("{}/app.json", srv.uri()))
        .without_gh_cli_fallback();
    let auth = GitHubAuth::new(cfg, broker)
        .unwrap()
        .with_insecure_test_origin();
    let err = auth
        .login_device_flow(None, None, |_| {})
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "invalid GitHub OAuth response: response exceeded 64 KiB cap"
    );
}

#[tokio::test]
async fn firecrawl_batch_pagination_preserves_pages_on_invalid_json_and_bad_url() {
    let srv = MockServer::start().await;
    let bad_json_next = format!("{}/batch/scrape/job-json/page2", srv.uri());
    Mock::given(method("POST"))
        .and(path("/batch/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "job-json"
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "status": "completed",
            "total": 2,
            "completed": 2,
            "data": [{ "markdown": "Keep page one" }],
            "next": bad_json_next
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-json/page2"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{bad json"))
        .mount(&srv)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            firecrawl: Some("fc_json".to_owned()),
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
    assert!(
        res.notes
            .first()
            .is_some_and(|n| n.starts_with("stopped Firecrawl batch pagination: invalid JSON")),
        "expected invalid JSON pagination note, got {:?}",
        res.notes
    );
}

#[tokio::test]
async fn osv_reports_more_pages_available_past_page_cap_and_surfaces_http_error() {
    let cap_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [{ "id": "GHSA-LOOP", "summary": "Paged advisory" }],
            "next_page_token": "more-pages"
        })))
        .mount(&cap_srv)
        .await;
    let cap_client = LookupClient::builder()
        .pkg_endpoints(PkgEndpoints::default().with_osv(cap_srv.uri()))
        .without_cache()
        .build()
        .unwrap();
    let res = cap_client
        .pkg(
            PkgCallOptions::new("acme-big")
                .with_provider(PkgProvider::Osv)
                .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo)),
        )
        .await
        .unwrap();
    assert_eq!(res.results[0].advisories.len(), 5);
    assert_eq!(
        res.results[0].description,
        "5 OSV advisory(ies) for acme-big (more pages available)"
    );

    let err_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&err_srv)
        .await;
    let err_client = LookupClient::builder()
        .pkg_endpoints(PkgEndpoints::default().with_osv(err_srv.uri()))
        .without_cache()
        .build()
        .unwrap();
    let err = err_client
        .pkg(
            PkgCallOptions::new("acme-err")
                .with_provider(PkgProvider::Osv)
                .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo)),
        )
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "osv: HTTP 503");
}

#[tokio::test]
async fn firecrawl_batch_pagination_handles_timeout_and_invalid_next_url() {
    let srv = MockServer::start().await;
    let slow_next = format!("{}/batch/scrape/job-slow/page2", srv.uri());
    Mock::given(method("POST"))
        .and(path("/batch/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "job-slow"
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-slow"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "status": "completed",
            "total": 2,
            "completed": 2,
            "data": [{ "markdown": "Page before timeout" }],
            "next": slow_next
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-slow/page2"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
        .mount(&srv)
        .await;

    let cfg = Config::default().with_firecrawl(|_| {
        FirecrawlConfig::default()
            .with_batch_poll_interval(Duration::from_millis(10))
            .with_batch_timeout(Duration::from_millis(80))
    });
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            firecrawl: Some("fc_slow".to_owned()),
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
    assert!(
        res.notes
            .first()
            .is_some_and(|n| n.starts_with("stopped Firecrawl batch pagination:")),
        "expected pagination stop note, got {:?}",
        res.notes
    );
}

#[tokio::test]
async fn osv_preserves_partial_advisories_on_later_page_error_and_errors_on_empty_incomplete() {
    let partial_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .and(body_string_contains("p2-fail"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&partial_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [{ "id": "GHSA-PARTIAL", "summary": "Keep page 1" }],
            "next_page_token": "p2-fail"
        })))
        .mount(&partial_srv)
        .await;

    let partial_client = LookupClient::builder()
        .pkg_endpoints(PkgEndpoints::default().with_osv(partial_srv.uri()))
        .without_cache()
        .build()
        .unwrap();
    let res = partial_client
        .pkg(
            PkgCallOptions::new("acme-part")
                .with_provider(PkgProvider::Osv)
                .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo)),
        )
        .await
        .unwrap();
    assert_eq!(res.results[0].advisories.len(), 1);
    assert_eq!(
        res.results[0].description,
        "1 OSV advisory(ies) for acme-part (more pages available)"
    );

    let empty_more_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [],
            "next_page_token": "still-more"
        })))
        .mount(&empty_more_srv)
        .await;
    let empty_client = LookupClient::builder()
        .pkg_endpoints(PkgEndpoints::default().with_osv(empty_more_srv.uri()))
        .without_cache()
        .build()
        .unwrap();
    let err = empty_client
        .pkg(
            PkgCallOptions::new("acme-empty-more")
                .with_provider(PkgProvider::Osv)
                .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo)),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "osv: OSV query incomplete: more pages remain"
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

#[tokio::test]
async fn osv_partial_error_results_skip_cache_and_prefer_complete_stale_entry() {
    let srv = MockServer::start().await;
    let p2 = || method("POST");
    let p2_match = || {
        Mock::given(p2())
            .and(path("/v1/query"))
            .and(body_string_contains("p2-seq"))
    };
    p2_match()
        .respond_with(ResponseTemplate::new(502))
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    p2_match()
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [{ "id": "GHSA-2", "summary": "Page 2" }]
        })))
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    p2_match()
        .respond_with(ResponseTemplate::new(502))
        .mount(&srv)
        .await;
    Mock::given(p2())
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "vulns": [{ "id": "GHSA-1", "summary": "Page 1" }],
            "next_page_token": "p2-seq"
        })))
        .mount(&srv)
        .await;

    let cache_dir = common::temp_dir();
    let client = LookupClient::builder()
        .cache_root(cache_dir.path().to_path_buf())
        .pkg_endpoints(PkgEndpoints::default().with_osv(srv.uri()))
        .build()
        .unwrap();
    let opts = |policy| {
        PkgCallOptions::new("acme-cached-osv")
            .with_provider(PkgProvider::Osv)
            .with_cache_policy(policy)
            .with_query(|q| q.with_ecosystem(PkgEcosystem::Cargo))
    };

    let first = client.pkg(opts(CachePolicy::Normal)).await.unwrap();
    assert_eq!(first.results[0].advisories.len(), 1);
    assert_eq!(first.telemetry.unwrap().cache_status, CacheStatus::Miss);
    assert!(
        first
            .notes
            .iter()
            .any(|n| n.starts_with("osv pagination interrupted:"))
    );
    let second = client.pkg(opts(CachePolicy::Normal)).await.unwrap();
    assert_eq!(second.results[0].advisories.len(), 2);
    assert_eq!(second.telemetry.unwrap().cache_status, CacheStatus::Miss);
    let third = client.pkg(opts(CachePolicy::Refresh)).await.unwrap();
    assert_eq!(third.results[0].advisories.len(), 2);
    assert_eq!(third.telemetry.unwrap().cache_status, CacheStatus::Stale);
}
