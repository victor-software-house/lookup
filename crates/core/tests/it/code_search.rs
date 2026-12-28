//! Integration tests for `lookup code`: all five code search engines
//! (`grep-app` MCP, `github` REST via `GitHubAuth`, `sourcegraph` SSE,
//! `gitlab` v4, and paid `firecrawl` `/search/developer`), ordered fallback
//! walks, `--regex` capability routing, `--no-paid`, and `LookupClient::code`
//! caching.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use indoc::indoc;
use insta::assert_snapshot;
use lookup_core::cache::{CachePolicy, PaidMode};
use lookup_core::client::{CodeCallOptions, LookupClient};
use lookup_core::code::{
    CodeCredentials, CodeEndpoints, CodeError, CodeQuery, CodeRunContext, CodeSearchScope,
    run_code_search,
};
use lookup_core::config::{CodeProvider, Config, GitHubConfig, SecretsConfig, parse_config};
use lookup_core::credentials::github::{GITHUB_API_VERSION, GitHubAuth};
use lookup_core::credentials::{
    CredentialError, KeystoreBackend, KeystoreRead, ProviderKey, SecretBroker,
};
use lookup_core::paid_fetch::PaidKeys;
use serde_json::json;
use wiremock::matchers::{body_string_contains, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

#[derive(Debug, Default)]
struct MemKeystore {
    entries: Mutex<HashMap<(String, String), String>>,
}

impl KeystoreBackend for MemKeystore {
    fn label(&self) -> &'static str {
        "mem-keystore"
    }

    fn get<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<KeystoreRead>, CredentialError>> + Send + 'a>>
    {
        let key = (service.to_owned(), account.to_owned());
        Box::pin(async move {
            let value = self
                .entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .get(&key)
                .cloned();
            Ok(value.map(|secret| KeystoreRead {
                secret,
                backend: "mem-keystore",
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
            self.entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .insert(key, secret);
            Ok("mem-keystore")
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

fn isolated_broker() -> Arc<SecretBroker> {
    Arc::new(
        SecretBroker::with_backend(&SecretsConfig::default(), Arc::new(MemKeystore::default()))
            .without_process_env(),
    )
}

#[test]
fn code_config_parses_defaults_custom_order_and_rejects_invalid_values() {
    let default_cfg = parse_config("").unwrap();
    assert_eq!(
        default_cfg.code.order,
        vec![
            CodeProvider::GrepApp,
            CodeProvider::GitHub,
            CodeProvider::Sourcegraph,
            CodeProvider::GitLab,
            CodeProvider::Firecrawl,
        ]
    );
    assert_eq!(default_cfg.code.default_limit, 10);

    let custom = parse_config(indoc! {r#"
        [code]
        order = ["github", "grep-app"]
        default_limit = 15
        grep_app_mcp_url = "https://grep.example.test/mcp"
        sourcegraph_endpoint = "https://sg.example.test"
        gitlab_base_url = "https://gl.example.test"
    "#})
    .unwrap();
    assert_eq!(
        custom.code.order,
        vec![CodeProvider::GitHub, CodeProvider::GrepApp]
    );
    assert_eq!(custom.code.default_limit, 15);
    assert_eq!(
        custom.code.grep_app_mcp_url,
        "https://grep.example.test/mcp"
    );

    assert_eq!(
        parse_config(indoc! {"
            [code]
            default_limit = 0
        "})
        .unwrap_err()
        .to_string(),
        "invalid config key `code.default_limit`: must be between 1 and 30"
    );
    assert_eq!(
        parse_config(indoc! {"
            [code]
            order = []
        "})
        .unwrap_err()
        .to_string(),
        "invalid config key `code.order`: provider list must not be empty"
    );
    assert!(!default_cfg.daemon.lifecycle().reclaim_on_pressure);
}

#[tokio::test]
async fn grep_app_rate_limit_fails_over_to_authenticated_github_rest() {
    let grep_server = MockServer::start().await;
    let gh_server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/"))
        .and(body_string_contains("searchGitHub"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": true,
                "content": [{ "type": "text", "text": "Too Many Requests" }]
            }
        })))
        .expect(1)
        .mount(&grep_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search/code"))
        .and(header("authorization", "Bearer ghp_code_search_token"))
        .and(header("x-github-api-version", GITHUB_API_VERSION))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-ratelimit-limit", "10")
                .insert_header("x-ratelimit-remaining", "9")
                .insert_header("x-ratelimit-reset", "1900001234")
                .insert_header("x-ratelimit-resource", "code_search")
                .set_body_json(json!({
                    "items": [{
                        "name": "lib.rs",
                        "path": "src/lib.rs",
                        "html_url": "https://git.example.test/acme/demo/blob/main/src/lib.rs",
                        "sha": "abc12345",
                        "repository": {
                            "full_name": "acme/demo",
                            "language": "Rust"
                        },
                        "text_matches": [{
                            "fragment": "pub struct AsyncSingleFlight<K, V, E>"
                        }]
                    }]
                })),
        )
        .expect(1)
        .mount(&gh_server)
        .await;

    let broker = isolated_broker();
    broker
        .set_secret(ProviderKey::GitHub, "ghp_code_search_token")
        .await
        .unwrap();
    let gh_cfg = GitHubConfig::default()
        .with_api_base(gh_server.uri())
        .without_gh_cli_fallback();
    let gh_auth = GitHubAuth::new(gh_cfg, broker)
        .unwrap()
        .with_insecure_test_origin();

    let endpoints = CodeEndpoints::default()
        .with_grep_app_mcp(grep_server.uri())
        .with_github_api(gh_server.uri());
    let order = [CodeProvider::GrepApp, CodeProvider::GitHub];
    let creds = CodeCredentials::default();
    let ctx = CodeRunContext {
        order: &order,
        only: None,
        paid: PaidMode::Disabled,
        github_auth: &gh_auth,
        credentials: &creds,
        secret_broker: None,
        endpoints: &endpoints,
    };
    let query = CodeQuery::new("AsyncSingleFlight")
        .with_language("Rust")
        .with_limit(5);
    let result = run_code_search(&query, &ctx).await.unwrap();
    assert_eq!(result.method, "github");
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].title, "acme/demo:src/lib.rs");
    assert_eq!(
        result.notes,
        vec!["skipped grep-app: Too Many Requests".to_owned()]
    );
    assert_eq!(
        gh_auth
            .rate_limits()
            .snapshot("github.com")
            .get("code_search")
            .unwrap()
            .remaining,
        9
    );
}

#[tokio::test]
async fn regex_skips_github_and_parses_sourcegraph_sse_and_gitlab_zoekt() {
    let sg_server = MockServer::start().await;
    let gl_server = MockServer::start().await;

    let sse_body = indoc! {r#"
        event: matches
        data: [{"type":"content","repository":"git.example.test/acme/demo","path":"src/router.rs","commit":"deadbeef","language":"Rust","lineMatches":[{"line":"pub fn route_regex() {}","lineNumber":41}]}]

        event: done
        data: {}
    "#};
    Mock::given(method("GET"))
        .and(path("/.api/search/stream"))
        .and(header("authorization", "token sgp_test_token"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .expect(1)
        .mount(&sg_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v4/projects/acme%2Fdemo/search"))
        .and(query_param("scope", "blobs"))
        .and(query_param("search_type", "zoekt"))
        .and(header("private-token", "glpat_test_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "basename": "router.rs",
            "path": "src/router.rs",
            "data": "pub fn route_regex() {}",
            "ref": "main",
            "startline": 42,
            "project_id": 7
        }])))
        .expect(1)
        .mount(&gl_server)
        .await;

    let gh_auth = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        isolated_broker(),
    )
    .unwrap();
    let endpoints = CodeEndpoints::default()
        .with_sourcegraph(sg_server.uri())
        .with_gitlab(gl_server.uri());
    let creds = CodeCredentials {
        sourcegraph_token: Some("sgp_test_token".to_owned()),
        gitlab_token: Some("glpat_test_token".to_owned()),
        firecrawl_key: None,
    };

    let order = [CodeProvider::GitHub, CodeProvider::Sourcegraph];
    let mut sg_query = CodeQuery::new("fn route_\\w+").with_language("Rust");
    sg_query.regex = true;
    let sg_ctx = CodeRunContext {
        order: &order,
        only: None,
        paid: PaidMode::Disabled,
        github_auth: &gh_auth,
        credentials: &creds,
        secret_broker: None,
        endpoints: &endpoints,
    };
    let sg_res = run_code_search(&sg_query, &sg_ctx).await.unwrap();
    assert_eq!(sg_res.method, "sourcegraph");
    assert_eq!(sg_res.results.len(), 1);
    assert_eq!(sg_res.results[0].line, Some(42));
    assert_eq!(
        sg_res.notes,
        vec!["skipped github: github REST search does not support `--regex`".to_owned()]
    );

    let mut gl_query = CodeQuery::new("fn route_\\w+").with_repo("acme/demo");
    gl_query.regex = true;
    let gl_ctx = CodeRunContext {
        order: &[CodeProvider::GitLab],
        only: Some(CodeProvider::GitLab),
        paid: PaidMode::Disabled,
        github_auth: &gh_auth,
        credentials: &creds,
        secret_broker: None,
        endpoints: &endpoints,
    };
    let gl_res = run_code_search(&gl_query, &gl_ctx).await.unwrap();
    assert_eq!(gl_res.method, "gitlab");
    assert_eq!(gl_res.results.len(), 1);
    assert_eq!(gl_res.results[0].title, "acme/demo:src/router.rs");
}

#[tokio::test]
async fn firecrawl_developer_respects_no_paid_and_lookup_client_caches_results() {
    let fc_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search/developer"))
        .and(header("authorization", "Bearer fc_dev_secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "partial": false,
            "results": [{
                "id": "issue:acme/demo#99",
                "url": "https://git.example.test/acme/demo/issues/99",
                "title": "Retry backoff for 429 responses",
                "passages": [{ "text": "Honor Retry-After header before retrying." }]
            }]
        })))
        .expect(1)
        .mount(&fc_server)
        .await;

    let cache_dir = common::temp_dir();
    let cfg = Config::default();
    let client = LookupClient::builder()
        .config(cfg)
        .keys(PaidKeys {
            firecrawl: Some("fc_dev_secret".to_owned()),
            ..PaidKeys::default()
        })
        .secret_broker(isolated_broker())
        .cache_root(cache_dir.path().to_path_buf())
        .code_endpoints(CodeEndpoints::default().with_firecrawl(fc_server.uri()))
        .build()
        .unwrap();

    let blocked = client
        .code(
            CodeCallOptions::new("retry backoff")
                .with_provider(CodeProvider::Firecrawl)
                .with_paid(PaidMode::Disabled),
        )
        .await
        .unwrap_err();
    assert_snapshot!(
        blocked.to_string(),
        @"provider `firecrawl` requires paid access and `--no-paid` is set"
    );

    let first = client
        .code(
            CodeCallOptions::new("retry backoff")
                .with_provider(CodeProvider::Firecrawl)
                .with_query(|q| q.with_scope(CodeSearchScope::Issues)),
        )
        .await
        .unwrap();
    assert_eq!(first.method, "firecrawl");
    assert_eq!(first.results.len(), 1);
    assert_eq!(first.results[0].repo.as_deref(), Some("acme/demo"));

    // Second call serves from disk cache without hitting wiremock again
    // (expect(1)).
    let second = client
        .code(
            CodeCallOptions::new("retry backoff")
                .with_provider(CodeProvider::Firecrawl)
                .with_query(|q| q.with_scope(CodeSearchScope::Issues))
                .with_cache_policy(CachePolicy::Normal),
        )
        .await
        .unwrap();
    assert_eq!(second.results, first.results);
}

#[tokio::test]
async fn github_code_search_covers_repos_and_issues() {
    let gh = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/repositories"))
        .and(query_param("q", "router language:Rust org:acme path:src"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "full_name": "acme/router",
                "html_url": "https://git.example.test/acme/router",
                "description": "Fast router",
                "language": "Rust",
                "default_branch": "main",
                "stargazers_count": 42
            }]
        })))
        .mount(&gh)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "number": 7,
                "title": "Fix timeout",
                "html_url": "https://git.example.test/acme/router/issues/7",
                "state": "closed",
                "body": indoc! {"
                    Line one
                    Line two
                "},
                "repository_url": "https://api.example.test/repos/acme/router"
            }]
        })))
        .mount(&gh)
        .await;

    let gh_cfg = GitHubConfig::default()
        .with_host("git.example.test")
        .with_api_base(gh.uri())
        .without_gh_cli_fallback();
    let anon_auth = GitHubAuth::new(gh_cfg, isolated_broker())
        .unwrap()
        .with_insecure_test_origin();
    let creds = CodeCredentials::default();
    let endpoints = CodeEndpoints::default().with_github_api(gh.uri());
    let ctx = CodeRunContext {
        order: &[CodeProvider::GitHub],
        only: Some(CodeProvider::GitHub),
        paid: PaidMode::Disabled,
        github_auth: &anon_auth,
        credentials: &creds,
        secret_broker: None,
        endpoints: &endpoints,
    };

    let repos_q = CodeQuery::new("router")
        .with_scope(CodeSearchScope::Repos)
        .with_language("Rust")
        .with_org("acme")
        .with_path("src");
    let repos = run_code_search(&repos_q, &ctx).await.unwrap();
    assert_eq!(repos.results[0].snippet, "Fast router | 42 stars");

    let issues = run_code_search(
        &CodeQuery::new("timeout").with_scope(CodeSearchScope::Issues),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(issues.results[0].title, "#7 [closed]: Fix timeout");
    assert_eq!(issues.results[0].repo.as_deref(), Some("acme/router"));
}

#[tokio::test]
async fn github_code_search_commits_require_auth_and_decode_results() {
    let gh = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/commits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "sha": "abcdef1234567890",
                "html_url": "https://git.example.test/acme/router/commit/abcdef12",
                "repository": { "full_name": "acme/router", "language": "Rust" },
                "commit": { "message": indoc! {"
                    feat: add router

                    details
                "} }
            }]
        })))
        .mount(&gh)
        .await;

    let gh_cfg = GitHubConfig::default()
        .with_host("git.example.test")
        .with_api_base(gh.uri())
        .without_gh_cli_fallback();
    let anon_auth = GitHubAuth::new(gh_cfg.clone(), isolated_broker())
        .unwrap()
        .with_insecure_test_origin();
    let creds = CodeCredentials::default();
    let endpoints = CodeEndpoints::default().with_github_api(gh.uri());
    let anon_ctx = CodeRunContext {
        order: &[CodeProvider::GitHub],
        only: Some(CodeProvider::GitHub),
        paid: PaidMode::Disabled,
        github_auth: &anon_auth,
        credentials: &creds,
        secret_broker: None,
        endpoints: &endpoints,
    };

    let unauth = run_code_search(
        &CodeQuery::new("router").with_scope(CodeSearchScope::Commits),
        &anon_ctx,
    )
    .await
    .unwrap_err();
    assert!(
        unauth.to_string().contains("requires authentication"),
        "unexpected error: {unauth}"
    );

    let broker = isolated_broker();
    broker
        .set_secret(ProviderKey::GitHub, "ghp_commit_token")
        .await
        .unwrap();
    let authed = GitHubAuth::new(gh_cfg, broker)
        .unwrap()
        .with_insecure_test_origin();
    let commits = run_code_search(
        &CodeQuery::new("router").with_scope(CodeSearchScope::Commits),
        &CodeRunContext {
            github_auth: &authed,
            ..anon_ctx
        },
    )
    .await
    .unwrap();
    assert_eq!(
        commits.results[0].title,
        "acme/router (abcdef12): feat: add router"
    );
}

#[tokio::test]
async fn github_code_search_handles_rate_limit_and_http_errors() {
    let gh = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/repositories"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-resource", "search"),
        )
        .mount(&gh)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/issues"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "message": "Validation Failed"
        })))
        .mount(&gh)
        .await;

    let gh_cfg = GitHubConfig::default()
        .with_host("git.example.test")
        .with_api_base(gh.uri())
        .without_gh_cli_fallback();
    let auth = GitHubAuth::new(gh_cfg, isolated_broker())
        .unwrap()
        .with_insecure_test_origin();
    let creds = CodeCredentials::default();
    let endpoints = CodeEndpoints::default().with_github_api(gh.uri());
    let ctx = CodeRunContext {
        order: &[CodeProvider::GitHub],
        only: Some(CodeProvider::GitHub),
        paid: PaidMode::Disabled,
        github_auth: &auth,
        credentials: &creds,
        secret_broker: None,
        endpoints: &endpoints,
    };

    let rl_err = run_code_search(
        &CodeQuery::new("x").with_scope(CodeSearchScope::Repos),
        &ctx,
    )
    .await
    .unwrap_err();
    assert_eq!(
        rl_err.to_string(),
        "github: GitHub search rate limit exhausted (HTTP 403)"
    );
    let http_err = run_code_search(
        &CodeQuery::new("x").with_scope(CodeSearchScope::Issues),
        &ctx,
    )
    .await
    .unwrap_err();
    assert_eq!(http_err.to_string(), "github: HTTP 422: Validation Failed");
}

#[tokio::test]
async fn gitlab_code_search_covers_repos_issues_commits_group_and_errors() {
    let gl = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v4/groups/acme/search"))
        .and(query_param("scope", "projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "path_with_namespace": "acme/core",
            "web_url": "https://gl.example.test/acme/core",
            "description": "Core library",
            "default_branch": "main"
        }])))
        .mount(&gl)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/search"))
        .and(query_param("scope", "issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "iid": 11,
            "title": "Add metrics",
            "web_url": "https://gl.example.test/acme/core/-/issues/11",
            "state": "opened",
            "description": "Track latency"
        }])))
        .mount(&gl)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/search"))
        .and(query_param("scope", "commits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "id": "deadbeef01234567",
            "title": "Fix race",
            "message": "Fix race condition"
        }])))
        .mount(&gl)
        .await;

    let auth = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        isolated_broker(),
    )
    .unwrap();
    let endpoints = CodeEndpoints::default().with_gitlab(gl.uri());
    let no_tok = CodeCredentials::default();
    let missing_ctx = CodeRunContext {
        order: &[CodeProvider::GitLab],
        only: Some(CodeProvider::GitLab),
        paid: PaidMode::Disabled,
        github_auth: &auth,
        credentials: &no_tok,
        secret_broker: None,
        endpoints: &endpoints,
    };
    let no_tok_err = run_code_search(&CodeQuery::new("race"), &missing_ctx)
        .await
        .unwrap_err();
    assert!(
        no_tok_err.to_string().contains("GITLAB_TOKEN"),
        "expected missing token error, got {no_tok_err}"
    );

    let creds = CodeCredentials {
        gitlab_token: Some("glpat-test".to_owned()),
        ..CodeCredentials::default()
    };
    let ctx = CodeRunContext {
        credentials: &creds,
        ..missing_ctx
    };
    let repos = run_code_search(
        &CodeQuery::new("core")
            .with_scope(CodeSearchScope::Repos)
            .with_org("acme"),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(repos.results[0].repo.as_deref(), Some("acme/core"));

    let issues = run_code_search(
        &CodeQuery::new("metrics").with_scope(CodeSearchScope::Issues),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(issues.results[0].title, "#11 [opened]: Add metrics");

    let commits = run_code_search(
        &CodeQuery::new("race").with_scope(CodeSearchScope::Commits),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(commits.results[0].title, "(deadbeef) Fix race");
    assert_eq!(
        commits.results[0].url,
        format!("{}/commit/deadbeef01234567", gl.uri())
    );
}

#[tokio::test]
async fn code_search_validates_inputs_handles_empty_walk_and_redacts_creds() {
    let auth = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        isolated_broker(),
    )
    .unwrap();
    let creds = CodeCredentials {
        sourcegraph_token: Some("sgp_secret".to_owned()),
        gitlab_token: Some("gl_secret".to_owned()),
        firecrawl_key: Some("fc_secret".to_owned()),
    };
    assert_eq!(
        format!("{creds:?}"),
        r#"CodeCredentials { sourcegraph_token: Some("<redacted>"), gitlab_token: Some("<redacted>"), firecrawl_key: Some("<redacted>") }"#
    );

    let empty_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": [] })))
        .mount(&empty_server)
        .await;
    let endpoints = CodeEndpoints::default().with_github_api(empty_server.uri());
    let ctx = CodeRunContext {
        order: &[CodeProvider::GitHub, CodeProvider::Firecrawl],
        only: None,
        paid: PaidMode::Disabled,
        github_auth: &auth,
        credentials: &CodeCredentials::default(),
        secret_broker: None,
        endpoints: &endpoints,
    };

    assert!(
        matches!(
            run_code_search(&CodeQuery::new("   "), &ctx).await,
            Err(CodeError::EmptyQuery)
        ),
        "empty query must error"
    );
    assert!(
        matches!(
            run_code_search(&CodeQuery::new("q").with_limit(0), &ctx).await,
            Err(CodeError::InvalidLimit { limit: 0, max: 30 })
        ),
        "limit 0 must error"
    );

    let empty_res = run_code_search(
        &CodeQuery::new("nothing").with_scope(CodeSearchScope::Repos),
        &ctx,
    )
    .await
    .unwrap();
    assert_eq!(empty_res.method, "github");
    assert!(empty_res.results.is_empty(), "expected 0 hits");
    assert_eq!(empty_res.notes.len(), 2);

    let no_providers_ctx = CodeRunContext { order: &[], ..ctx };
    let no_prov = run_code_search(&CodeQuery::new("x"), &no_providers_ctx)
        .await
        .unwrap_err();
    assert!(no_prov.is_failed(), "expected Failed variant");
}
