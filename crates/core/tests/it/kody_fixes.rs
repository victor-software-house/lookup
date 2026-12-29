//! Regression tests proving all stack #87 review fixes:
//! - GitHub OAuth persistence-failure retention, single-flight re-read, and
//!   cached `hosts.yml` reads
//! - `site:github` explicit-only auth and rate-limit short-circuit
//! - `lookup code` lazy keystore resolution, endpoint-scoped cache keys, strict
//!   GitHub origin trust, and GitLab global blob URL resolution
//! - Firecrawl keyless default-deny, batch `next` pagination, and best-effort
//!   cancel on timeout
//! - Perplexity lowercase language normalization, strict research deadlines,
//!   `docs.rs` submodule paths, and `osv` / `deps-dev` explicit ecosystem
//!   checks

use std::collections::HashMap;
use std::fs;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use indoc::indoc;
use lookup_core::cache::PaidMode;
use lookup_core::client::{
    CodeCallOptions, DocsCallOptions, LookupClient, PkgCallOptions, SearchCallOptions,
};
use lookup_core::code::{
    CodeCredentials, CodeEndpoints, CodeQuery, CodeRunContext, CodeSearchScope, code_cache_key,
    run_code_search,
};
use lookup_core::config::{
    CodeProvider, Config, DocsProvider, FirecrawlConfig, GitHubConfig, HttpConfig, PkgProvider,
    SearchProvider, SecretsConfig,
};
use lookup_core::credentials::github::GitHubAuth;
use lookup_core::credentials::github_oauth::{GitHubOAuthSession, oauth_account_name};
use lookup_core::credentials::{CredentialError, KeystoreBackend, KeystoreRead, SecretBroker};
use lookup_core::docs::DocsEndpoints;
use lookup_core::fetch::FetchOptions;
use lookup_core::fetch::sites::{self, SiteEndpoints};
use lookup_core::firecrawl_batch::{
    FirecrawlBatchError, FirecrawlBatchScrapeRequest, batch_scrape_firecrawl,
};
use lookup_core::firecrawl_search::KeylessPolicy;
use lookup_core::http::build_fetch_client_with;
use lookup_core::paid_fetch::PaidKeys;
use lookup_core::pkg::{PkgEcosystem, PkgEndpoints};
use lookup_core::research::{ExaAgentRunRequest, ResearchError, ResearchPollConfig, run_exa_agent};
use lookup_core::search::SearchEndpoints;
use serde_json::json;
use url::Url;
use wiremock::matchers::{body_string_contains, header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

#[derive(Debug, Default)]
struct CountingKeystore {
    entries: Mutex<HashMap<(String, String), String>>,
    gets: AtomicUsize,
    fail_reads: AtomicBool,
    fail_writes: AtomicBool,
}

impl KeystoreBackend for CountingKeystore {
    fn label(&self) -> &'static str {
        "counting-keystore"
    }

    fn get<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<KeystoreRead>, CredentialError>> + Send + 'a>>
    {
        let key = (service.to_owned(), account.to_owned());
        Box::pin(async move {
            self.gets.fetch_add(1, Ordering::SeqCst);
            if self.fail_reads.load(Ordering::SeqCst) {
                return Err(CredentialError::Backend("simulated read error".to_owned()));
            }
            let value = self
                .entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .get(&key)
                .cloned();
            Ok(value.map(|secret| KeystoreRead {
                secret,
                backend: "counting-keystore",
            }))
        })
    }

    fn set<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
        secret: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<&'static str, CredentialError>> + Send + 'a>> {
        let key = (service.to_owned(), account.to_owned());
        let secret = secret.to_owned();
        Box::pin(async move {
            if self.fail_writes.load(Ordering::SeqCst) {
                return Err(CredentialError::Backend("simulated write error".to_owned()));
            }
            self.entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .insert(key, secret);
            Ok("counting-keystore")
        })
    }

    fn delete<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, CredentialError>> + Send + 'a>> {
        let key = (service.to_owned(), account.to_owned());
        Box::pin(async move {
            Ok(self
                .entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .remove(&key)
                .is_some())
        })
    }
}

fn broker_for(ks: &Arc<CountingKeystore>) -> Arc<SecretBroker> {
    let ks_clone = Arc::clone(ks);
    let backend: Arc<dyn KeystoreBackend> = ks_clone;
    Arc::new(SecretBroker::with_backend(&SecretsConfig::default(), backend).without_process_env())
}

#[tokio::test]
async fn github_oauth_refresh_retains_rotated_token_when_keystore_write_fails() {
    let oauth = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(20))
                .set_body_json(json!({
                    "access_token": "ghu_rotated_access",
                    "token_type": "bearer",
                    "refresh_token": "ghr_rotated_refresh",
                    "expires_in": 28800,
                    "refresh_token_expires_in": 15_897_600
                })),
        )
        .expect(1)
        .mount(&oauth)
        .await;

    let ks = Arc::new(CountingKeystore::default());
    let expiring = GitHubOAuthSession {
        host: "github.com".to_owned(),
        client_id: "Iv1.test".to_owned(),
        access_token: "ghu_stale".to_owned(),
        scheme: "bearer".to_owned(),
        expires_at: Some(1_000),
        refresh_token: Some("ghr_old".to_owned()),
        refresh_token_expires_at: Some(4_000_000_000),
    };
    let broker = broker_for(&ks);
    broker
        .set_stored_account(
            &oauth_account_name("github.com"),
            &serde_json::to_string(&expiring).unwrap(),
        )
        .await
        .unwrap();
    ks.fail_writes.store(true, Ordering::SeqCst);

    let auth = GitHubAuth::new(GitHubConfig::default().without_gh_cli_fallback(), broker)
        .unwrap()
        .with_oauth_base(oauth.uri());

    let (first, second) = tokio::join!(
        auth.resolve_token("github.com"),
        auth.resolve_token("github.com")
    );
    assert_eq!(first.unwrap().token, "ghu_rotated_access");
    assert_eq!(second.unwrap().token, "ghu_rotated_access");

    let third = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(third.token, "ghu_rotated_access");

    // Keystore read failure while a retained session exists still serves it.
    ks.fail_reads.store(true, Ordering::SeqCst);
    let while_err = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(while_err.token, "ghu_rotated_access");
    ks.fail_reads.store(false, Ordering::SeqCst);

    // Simulate another process updating the keystore with a fresh login:
    // the fresher keystore session supersedes the retained in-memory fallback.
    let newer = GitHubOAuthSession {
        host: "github.com".to_owned(),
        client_id: "Iv1.test".to_owned(),
        access_token: "ghu_other_process_login".to_owned(),
        scheme: "bearer".to_owned(),
        expires_at: Some(4_000_000_000),
        refresh_token: Some("ghr_other_process".to_owned()),
        refresh_token_expires_at: Some(4_100_000_000),
    };
    ks.entries.lock().unwrap().insert(
        ("lookup".to_owned(), oauth_account_name("github.com")),
        serde_json::to_string(&newer).unwrap(),
    );
    let fourth = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(fourth.token, "ghu_other_process_login");

    // Transient keystore read error falls back to the broker's cached copy
    // without poisoning the negative cache for subsequent calls.
    ks.fail_reads.store(true, Ordering::SeqCst);
    let cached_on_err = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(cached_on_err.token, "ghu_other_process_login");
    ks.fail_reads.store(false, Ordering::SeqCst);
    let recovered = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(recovered.token, "ghu_other_process_login");

    // Simulate another process running `lookup auth logout` (removing entry):
    ks.entries.lock().unwrap().clear();
    assert!(
        auth.resolve_token("github.com").await.is_none(),
        "cross-process logout must invalidate cached OAuth session"
    );
}

#[tokio::test]
async fn github_hosts_yml_lookup_is_cached_with_ttl() {
    let dir = common::temp_dir();
    let hosts_file = common::write_file(
        dir.path(),
        "hosts.yml",
        indoc! {"
            git.acme.test:
              oauth_token: gho_cached_hosts
        "},
    );
    let ks = Arc::new(CountingKeystore::default());
    let auth = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        broker_for(&ks),
    )
    .unwrap()
    .with_gh_hosts_path(hosts_file.clone());

    assert_eq!(
        auth.resolve_token("git.acme.test").await.unwrap().token,
        "gho_cached_hosts"
    );
    fs::remove_file(&hosts_file).unwrap();
    assert_eq!(
        auth.resolve_token("git.acme.test").await.unwrap().token,
        "gho_cached_hosts"
    );
}

#[tokio::test]
async fn site_github_short_circuits_on_rate_limit_without_anonymous_fallback() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/demo"))
        .and(header("authorization", "Bearer ghp_limited"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-limit", "5000")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", "1900000999")
                .insert_header("x-ratelimit-resource", "core"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let ks = Arc::new(CountingKeystore::default());
    ks.entries.lock().unwrap().insert(
        ("lookup".to_owned(), "GITHUB_TOKEN".to_owned()),
        "ghp_limited".to_owned(),
    );
    let auth = Arc::new(
        GitHubAuth::new(
            GitHubConfig::default()
                .with_api_base(server.uri())
                .without_gh_cli_fallback(),
            broker_for(&ks),
        )
        .unwrap()
        .with_insecure_test_origin(),
    );

    let http_cfg = HttpConfig {
        allow_private_hosts: true,
        ..HttpConfig::default()
    };
    let client = build_fetch_client_with(&http_cfg).unwrap();
    let opts = FetchOptions::default().with_github_auth(auth);
    let endpoints = SiteEndpoints {
        github_api: server.uri(),
        ..SiteEndpoints::default()
    };
    let url = Url::parse("https://github.com/acme/demo").unwrap();
    assert!(
        sites::fetch_site(&client, &url, &opts, &endpoints)
            .await
            .is_none(),
        "rate-limited site:github call must return None without anonymous retry"
    );
}

#[tokio::test]
async fn code_search_skips_keystore_for_grep_app_and_isolates_endpoint_cache_keys() {
    let grep = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": false,
                "content": [{
                    "type": "text",
                    "text": r#"[{"repo":"acme/demo","path":"src/lib.rs","url":"https://git.acme.test/acme/demo/src/lib.rs","snippet":"pub fn hi() {}"}]"#
                }]
            }
        })))
        .expect(1)
        .mount(&grep)
        .await;

    let ks = Arc::new(CountingKeystore::default());
    let client = LookupClient::builder()
        .secret_broker(broker_for(&ks))
        .code_endpoints(CodeEndpoints::default().with_grep_app_mcp(grep.uri()))
        .without_cache()
        .build()
        .unwrap();

    let res = client.code(CodeCallOptions::new("hi")).await.unwrap();
    assert_eq!(res.method, "grep-app");
    assert_eq!(
        ks.gets.load(Ordering::SeqCst),
        0,
        "grep-app answer must not query OS keystore for later engines"
    );

    let q = CodeQuery::new("hi");
    let ep_a = CodeEndpoints::default().with_sourcegraph("https://sg-a.acme.test");
    let ep_b = CodeEndpoints::default().with_sourcegraph("https://sg-b.acme.test");
    let key_a = code_cache_key(
        &q,
        &[CodeProvider::Sourcegraph],
        PaidMode::Disabled,
        None,
        &ep_a,
    )
    .unwrap();
    let key_b = code_cache_key(
        &q,
        &[CodeProvider::Sourcegraph],
        PaidMode::Disabled,
        None,
        &ep_b,
    )
    .unwrap();
    assert_ne!(key_a.digest(), key_b.digest());
}

#[tokio::test]
async fn code_gitlab_resolves_global_blob_urls_with_project_lookup_and_fallback() {
    let gl = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "path": "src/a.rs",
                "data": "fn a() {}",
                "ref": "main",
                "project_id": 11
            },
            {
                "path": "src/b.rs",
                "data": "fn b() {}",
                "ref": "main",
                "project_id": 22
            }
        ])))
        .mount(&gl)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/11"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path_with_namespace": "acme/alpha"
        })))
        .mount(&gl)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/22"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&gl)
        .await;

    let ks = Arc::new(CountingKeystore::default());
    let auth = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        broker_for(&ks),
    )
    .unwrap();
    let endpoints = CodeEndpoints::default().with_gitlab(gl.uri());
    let creds = CodeCredentials {
        gitlab_token: Some("glpat_tok".to_owned()),
        ..CodeCredentials::default()
    };
    let ctx = CodeRunContext {
        order: &[CodeProvider::GitLab],
        only: Some(CodeProvider::GitLab),
        paid: PaidMode::Disabled,
        github_auth: &auth,
        credentials: &creds,
        secret_broker: None,
        endpoints: &endpoints,
    };
    let res = run_code_search(&CodeQuery::new("fn"), &ctx).await.unwrap();
    assert_eq!(
        res.results[0].url,
        format!("{}/acme/alpha/-/blob/main/src/a.rs", gl.uri())
    );
    assert_eq!(
        res.results[1].url,
        format!("{}/-/project/22/-/blob/main/src/b.rs", gl.uri())
    );
}

#[tokio::test]
async fn code_github_does_not_attach_token_to_untrusted_http_origin() {
    let gh = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/repositories"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&gh)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "full_name": "acme/demo",
                "html_url": "https://git.acme.test/acme/demo",
                "description": "Public repo"
            }]
        })))
        .expect(1)
        .mount(&gh)
        .await;

    let ks = Arc::new(CountingKeystore::default());
    ks.entries.lock().unwrap().insert(
        ("lookup".to_owned(), "GITHUB_TOKEN".to_owned()),
        "ghp_should_not_send_over_http".to_owned(),
    );
    let auth = GitHubAuth::new(
        GitHubConfig::default()
            .with_api_base(gh.uri())
            .without_gh_cli_fallback(),
        broker_for(&ks),
    )
    .unwrap();
    let endpoints = CodeEndpoints::default().with_github_api(gh.uri());
    let ctx = CodeRunContext {
        order: &[CodeProvider::GitHub],
        only: Some(CodeProvider::GitHub),
        paid: PaidMode::Disabled,
        github_auth: &auth,
        credentials: &CodeCredentials::default(),
        secret_broker: None,
        endpoints: &endpoints,
    };
    let repo_q = CodeQuery::new("demo").with_scope(CodeSearchScope::Repos);
    let res = run_code_search(&repo_q, &ctx).await.unwrap();
    assert_eq!(res.results.len(), 1);
}

#[tokio::test]
async fn firecrawl_batch_follows_next_pagination_and_blocks_cross_origin() {
    assert_eq!(
        FetchOptions::default().firecrawl_keyless,
        KeylessPolicy::Disabled
    );

    let server = MockServer::start().await;
    let page2_url = format!("{}/batch/scrape/job-paginated?skip=1", server.uri());
    Mock::given(method("POST"))
        .and(path("/batch/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "job-paginated"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-paginated"))
        .and(query_param("skip", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "completed",
            "data": [{ "markdown": "# Page 2", "metadata": { "sourceURL": "https://b.acme.test/2" } }],
            "next": "https://evil.acme.test/steal"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-paginated"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "completed",
            "creditsUsed": 2,
            "data": [{ "markdown": "# Page 1", "metadata": { "sourceURL": "https://b.acme.test/1" } }],
            "next": page2_url
        })))
        .expect(1)
        .mount(&server)
        .await;

    let cfg = FirecrawlConfig::default()
        .with_batch_poll_interval(Duration::from_millis(10))
        .with_batch_timeout(Duration::from_secs(2));
    let res = batch_scrape_firecrawl(
        &server.uri(),
        Some("fc_secret"),
        &FirecrawlBatchScrapeRequest::new(vec!["https://b.acme.test/1".to_owned()]),
        &cfg,
    )
    .await
    .unwrap();
    assert_eq!(res.pages.len(), 2);
    assert!(
        res.notes.iter().any(|n| n.contains("cross-origin")),
        "expected cross-origin pagination skip note, got {:?}",
        res.notes
    );
}

#[tokio::test]
async fn firecrawl_batch_cancels_remote_job_on_timeout() {
    let cancel_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/batch/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "id": "job-timeout"
        })))
        .mount(&cancel_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/batch/scrape/job-timeout"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "scraping"
        })))
        .mount(&cancel_server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/batch/scrape/job-timeout"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "cancelled"
        })))
        .expect(1)
        .mount(&cancel_server)
        .await;

    let short_cfg = FirecrawlConfig::default()
        .with_batch_poll_interval(Duration::from_millis(20))
        .with_batch_timeout(Duration::from_millis(45));
    let err = batch_scrape_firecrawl(
        &cancel_server.uri(),
        Some("fc_secret"),
        &FirecrawlBatchScrapeRequest::new(vec!["https://b.acme.test/slow".to_owned()]),
        &short_cfg,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            FirecrawlBatchError::TimedOut {
                job_id: _,
                timeout: _,
            }
        ),
        "expected TimedOut, got {err:?}"
    );
}

#[tokio::test]
async fn perplexity_lowercases_language_filters_on_the_wire() {
    let pplx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(body_string_contains(
            r#""search_language_filter":["en","pt"]"#,
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "pplx-lang-1",
            "results": [{
                "title": "Lowercased Filter Hit",
                "url": "https://docs.acme.test/lang",
                "snippet": "Matched lowercase language filter."
            }]
        })))
        .expect(1)
        .mount(&pplx)
        .await;

    let client = LookupClient::builder()
        .config(Config::default())
        .keys(PaidKeys {
            perplexity: Some("pplx_key".to_owned()),
            ..PaidKeys::default()
        })
        .search_endpoints(SearchEndpoints {
            perplexity: pplx.uri(),
            ..SearchEndpoints::default()
        })
        .without_cache()
        .build()
        .unwrap();

    let res = client
        .search(
            SearchCallOptions::new("rust")
                .with_provider(SearchProvider::Perplexity)
                .with_perplexity(|p| p.with_languages(vec![" EN ".to_owned(), "PT".to_owned()])),
        )
        .await
        .unwrap();
    assert_eq!(res.results.len(), 1);
}

#[tokio::test]
async fn research_runner_enforces_strict_overall_deadline() {
    let slow = MockServer::start().await;
    let running_body = json!({
        "id": "run-slow",
        "object": "agent_run",
        "status": "running",
        "createdAt": "2026-06-01T00:00:00Z",
        "output": { "text": "", "grounding": [] },
        "costDollars": { "total": 0.0, "search": 0.0, "agentCompute": 0.0, "emails": 0.0, "phoneNumbers": 0.0 },
        "usage": { "agentComputeUnits": 0.0, "emails": 0.0, "phoneNumbers": 0.0, "searches": 0.0 }
    });
    Mock::given(method("POST"))
        .and(path("/agent/runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(running_body.clone()))
        .mount(&slow)
        .await;
    Mock::given(method("GET"))
        .and(path("/agent/runs/run-slow"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(2))
                .set_body_json(running_body),
        )
        .mount(&slow)
        .await;

    let mut req = ExaAgentRunRequest::new("slow query");
    req.poll = ResearchPollConfig {
        poll_interval: Duration::from_millis(10),
        timeout: Duration::from_millis(80),
    };
    let err = run_exa_agent(&slow.uri(), "exa_key", &req)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            ResearchError::TimedOut {
                provider: _,
                run_id: _,
                elapsed_ms: _,
            }
        ),
        "expected ResearchError::TimedOut, got {err:?}"
    );
}

#[tokio::test]
async fn docs_rs_uses_submodule_paths_and_osv_requires_ecosystem_and_falls_through_on_empty() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/crate/acme-web/latest/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "crate_version": "0.5.0",
            "index": {
                "1": { "name": "Router", "docs": "Nested struct.", "inner": { "struct": {} } },
                "2": { "name": "RouteKind", "docs": "Nested enum.", "inner": { "enum": {} } },
                "3": { "name": "RouteHandler", "docs": "Nested trait.", "inner": { "trait": {} } },
                "4": { "name": "route_now", "docs": "Nested fn.", "inner": { "function": {} } },
                "5": { "name": "routing", "docs": "Nested module.", "inner": { "module": {} } },
                "6": { "name": "ROUTE_MAX", "docs": "Fallback const.", "inner": { "constant": {} } }
            },
            "paths": {
                "1": { "path": ["acme_web", "http", "Router"] },
                "2": { "path": ["acme_web", "http", "RouteKind"] },
                "3": { "path": ["acme_web", "http", "RouteHandler"] },
                "4": { "path": ["acme_web", "route_now"] },
                "5": { "path": ["acme_web", "routing"] },
                "6": { "path": ["acme_web"] }
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "vulns": [] })))
        .mount(&server)
        .await;

    let client = LookupClient::builder()
        .docs_endpoints(DocsEndpoints::default().with_docs_rs(server.uri()))
        .pkg_endpoints(
            PkgEndpoints::default()
                .with_osv(server.uri())
                .with_deps_dev(server.uri()),
        )
        .without_cache()
        .build()
        .unwrap();

    let docs = client
        .docs(
            DocsCallOptions::new("acme-web")
                .with_provider(DocsProvider::DocsRs)
                .with_query(|q| q.with_topic("rout".to_owned()).with_limit(10)),
        )
        .await
        .unwrap();
    let mut urls: Vec<&str> = docs.results.iter().map(|hit| hit.url.as_str()).collect();
    urls.sort_unstable();
    assert_eq!(
        urls,
        vec![
            "https://docs.rs/acme-web/0.5.0/acme_web/?search=ROUTE_MAX",
            "https://docs.rs/acme-web/0.5.0/acme_web/fn.route_now.html",
            "https://docs.rs/acme-web/0.5.0/acme_web/http/enum.RouteKind.html",
            "https://docs.rs/acme-web/0.5.0/acme_web/http/struct.Router.html",
            "https://docs.rs/acme-web/0.5.0/acme_web/http/trait.RouteHandler.html",
            "https://docs.rs/acme-web/0.5.0/acme_web/routing/index.html",
        ]
    );

    let missing_eco_osv = client
        .pkg(PkgCallOptions::new("acme-pkg").with_provider(PkgProvider::Osv))
        .await
        .unwrap_err();
    assert_eq!(
        missing_eco_osv.to_string(),
        "osv: osv requires `--ecosystem`"
    );

    let missing_eco_deps = client
        .pkg(PkgCallOptions::new("acme-pkg").with_provider(PkgProvider::DepsDev))
        .await
        .unwrap_err();
    assert_eq!(
        missing_eco_deps.to_string(),
        "deps-dev: deps-dev requires `--ecosystem`"
    );

    let empty_osv = client
        .pkg(
            PkgCallOptions::new("acme-pkg")
                .with_provider(PkgProvider::Osv)
                .with_query(|q| q.with_ecosystem(PkgEcosystem::Npm)),
        )
        .await
        .unwrap();
    assert!(
        empty_osv.results.is_empty(),
        "empty OSV vulns should yield zero hits so fallback walks continue"
    );
}
