//! Integration tests for host-scoped GitHub authentication, `gh` CLI
//! discovery, RFC 8628 Device Flow OAuth, single-flight refresh rotation,
//! strict origin binding, and rate-limit header tracking.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use indoc::indoc;
use insta::assert_snapshot;
use lookup_core::config::{GitHubConfig, HttpConfig, SecretsConfig, parse_config};
use lookup_core::credentials::github::{
    GITHUB_API_VERSION, GitHubAuth, GitHubAuthError, GitHubGetRequest, GitHubTokenSource,
    parse_gh_hosts_yml,
};
use lookup_core::credentials::github_oauth::{GitHubOAuthSession, oauth_account_name};
use lookup_core::credentials::{
    CredentialError, KeystoreBackend, KeystoreRead, ProviderKey, SecretBroker,
};
use lookup_core::fetch::FetchOptions;
use lookup_core::fetch::sites::{SiteEndpoints, fetch_site};
use lookup_core::http::build_fetch_client_with;
use rstest::rstest;
use serde_json::json;
use url::Url;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::common;

#[derive(Debug, Default)]
struct TestKeystore {
    entries: Mutex<HashMap<(String, String), String>>,
}

impl KeystoreBackend for TestKeystore {
    fn label(&self) -> &'static str {
        "test-keystore"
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
                backend: "test-keystore",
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
            Ok("test-keystore")
        })
    }

    fn delete<'a>(
        &'a self,
        service: &'a str,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, CredentialError>> + Send + 'a>> {
        let key = (service.to_owned(), account.to_owned());
        Box::pin(async move {
            let removed = self
                .entries
                .lock()
                .map_err(|err| CredentialError::Backend(err.to_string()))?
                .remove(&key)
                .is_some();
            Ok(removed)
        })
    }
}

fn test_broker() -> Arc<SecretBroker> {
    Arc::new(
        SecretBroker::with_backend(&SecretsConfig::default(), Arc::new(TestKeystore::default()))
            .without_process_env(),
    )
}

fn now_unix_epoch() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    i64::try_from(secs).unwrap()
}

#[test]
fn github_config_parses_defaults_and_rejects_invalid_values() {
    let default_cfg = parse_config("").unwrap();
    assert_eq!(default_cfg.github.host, "github.com");
    assert_eq!(
        default_cfg.github.effective_api_base("github.com"),
        "https://api.github.com"
    );
    assert_eq!(
        default_cfg.github.effective_api_base("ghe.example.test"),
        "https://ghe.example.test/api/v3"
    );
    assert!(default_cfg.github.gh_cli_fallback);
    assert_eq!(default_cfg.github.gh_cli_timeout, Duration::from_secs(2));

    let custom = parse_config(indoc! {r#"
        [github]
        host = "ghe.example.test"
        api_base = "https://ghe.example.test/api/v3/"
        oauth_client_id = "Iv23liExample0001"
        oauth_client_id_url = "https://cdn.example.test/github-app.json"
        gh_cli_fallback = false
        gh_cli_timeout = "500ms"
    "#})
    .unwrap();
    assert_eq!(custom.github.host, "ghe.example.test");
    assert_eq!(
        custom.github.effective_api_base("ghe.example.test"),
        "https://ghe.example.test/api/v3"
    );
    assert_eq!(custom.github.oauth_client_id, "Iv23liExample0001");
    assert!(!custom.github.gh_cli_fallback);

    assert_eq!(
        parse_config(indoc! {r#"
            [github]
            host = "https://github.com"
        "#})
        .unwrap_err()
        .to_string(),
        "invalid config key `github.host`: must be a bare hostname such as `github.com`"
    );
    assert_eq!(
        parse_config(indoc! {r#"
            [github]
            oauth_client_id_url = "http://insecure.example.test/app.json"
        "#})
        .unwrap_err()
        .to_string(),
        "invalid config key `github.oauth_client_id_url`: must be an https:// URL"
    );
    assert_eq!(
        parse_config(indoc! {r#"
            [github]
            gh_cli_fallback = true
            gh_cli_timeout = "0s"
        "#})
        .unwrap_err()
        .to_string(),
        "invalid config key `github.gh_cli_timeout`: must be greater than zero when `github.gh_cli_fallback` is enabled"
    );
}

#[rstest]
#[case::top_level_github(
    indoc! {"
        github.com:
            oauth_token: gho_top_level_example
            user: alice
            git_protocol: https
    "},
    "github.com",
    Some("gho_top_level_example")
)]
#[case::nested_active_user(
    indoc! {r#"
        github.com:
            users:
                bob:
                    oauth_token: "gho_bob_token"
                alice:
                    oauth_token: 'gho_alice_token'
            user: alice
    "#},
    "github.com",
    Some("gho_alice_token")
)]
#[case::host_isolation(
    indoc! {"
        github.com:
            oauth_token: gho_public_token
        ghe.example.test:
            oauth_token: gho_enterprise_token # inline comment
    "},
    "ghe.example.test",
    Some("gho_enterprise_token")
)]
#[case::missing_host(
    indoc! {"
        github.com:
            oauth_token: gho_public_token
    "},
    "other.example.test",
    None
)]
fn gh_hosts_yml_parser_is_host_scoped(
    #[case] yaml: &str,
    #[case] host: &str,
    #[case] expected: Option<&str>,
) {
    assert_eq!(parse_gh_hosts_yml(yaml, host).as_deref(), expected);
}

#[tokio::test]
async fn github_auth_precedence_and_gh_cli_fallback_work_without_env() {
    let dir = common::temp_dir();
    let hosts_path = common::write_file(
        dir.path(),
        "hosts.yml",
        indoc! {"
            github.com:
                oauth_token: gho_from_hosts_yml
            ghe.example.test:
                oauth_token: gho_from_ghe_hosts
        "},
    );
    let fake_gh = common::write_executable_script(
        dir.path(),
        "fake-gh",
        indoc! {r#"
            #!/bin/sh
            if [ "$1" = "auth" ] && [ "$2" = "token" ] && [ "$3" = "--hostname" ] && [ "$4" = "cli.example.test" ]; then
                printf 'gho_from_cli_fallback\n'
                exit 0
            fi
            exit 1
        "#},
    );

    let broker = test_broker();
    let auth = GitHubAuth::new(GitHubConfig::default(), Arc::clone(&broker))
        .unwrap()
        .with_gh_hosts_path(hosts_path)
        .with_gh_program(fake_gh);

    let from_hosts = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(from_hosts.token, "gho_from_hosts_yml");
    assert_eq!(from_hosts.source, GitHubTokenSource::GhHostsFile);

    let from_ghe = auth.resolve_token("ghe.example.test").await.unwrap();
    assert_eq!(from_ghe.token, "gho_from_ghe_hosts");
    assert_eq!(from_ghe.source, GitHubTokenSource::GhHostsFile);

    let from_cli = auth.resolve_token("cli.example.test").await.unwrap();
    assert_eq!(from_cli.token, "gho_from_cli_fallback");
    assert_eq!(from_cli.source, GitHubTokenSource::GhCli);

    broker
        .set_secret(ProviderKey::GitHub, "github_pat_from_keystore")
        .await
        .unwrap();
    let from_pat = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(from_pat.token, "github_pat_from_keystore");
    assert_eq!(from_pat.source, GitHubTokenSource::PatBroker);
    assert_snapshot!(
        format!("{from_pat:?}"),
        @r#"ResolvedGitHubToken { host: "github.com", source: PatBroker, token: "<redacted>" }"#
    );

    let session = GitHubOAuthSession {
        host: "github.com".to_owned(),
        client_id: "Iv23liTestApp01".to_owned(),
        access_token: "ghu_oauth_beats_pat".to_owned(),
        scheme: "bearer".to_owned(),
        expires_at: Some(now_unix_epoch() + 3_600),
        refresh_token: Some("ghr_refresh_token".to_owned()),
        refresh_token_expires_at: Some(now_unix_epoch() + 86_400),
    };
    broker
        .set_stored_account(
            &oauth_account_name("github.com"),
            &serde_json::to_string(&session).unwrap(),
        )
        .await
        .unwrap();
    let from_oauth = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(from_oauth.token, "ghu_oauth_beats_pat");
    assert_eq!(from_oauth.source, GitHubTokenSource::OAuthKeystore);

    let status = auth.status(Some("github.com")).await;
    assert!(status.configured);
    assert_eq!(status.source, "oauth:keystore");
    assert_eq!(status.oauth_expires_at, session.expires_at);
}

struct PollSequence {
    step: AtomicUsize,
}

impl Respond for PollSequence {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        match self.step.fetch_add(1, Ordering::SeqCst) {
            0 => ResponseTemplate::new(200).set_body_json(json!({
                "error": "authorization_pending",
                "error_description": "pending"
            })),
            1 => ResponseTemplate::new(200).set_body_json(json!({
                "error": "slow_down",
                "interval": 1
            })),
            _ => ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "ghu_device_flow_access",
                "token_type": "bearer",
                "expires_in": 28800,
                "refresh_token": "ghr_device_flow_refresh",
                "refresh_token_expires_in": 15_897_600
            })),
        }
    }
}

#[tokio::test]
async fn device_flow_login_remote_manifest_and_logout_work_end_to_end() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/github-app.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "schema_version": 1,
            "client_id": "Iv23liFromManifest"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/login/device/code"))
        .and(body_string_contains("client_id=Iv23liFromManifest"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "dev_code_123",
            "user_code": "ABCD-1234",
            "verification_uri": "https://oauth.example.test/login/device",
            "expires_in": 600,
            "interval": 1
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains("device_code=dev_code_123"))
        .respond_with(PollSequence {
            step: AtomicUsize::new(0),
        })
        .expect(3)
        .mount(&server)
        .await;

    let cfg = GitHubConfig::default()
        .with_oauth_client_id("")
        .with_oauth_client_id_url(format!("{}/github-app.json", server.uri()))
        .without_gh_cli_fallback();
    let broker = test_broker();
    let auth = GitHubAuth::new(cfg, Arc::clone(&broker))
        .unwrap()
        .with_oauth_base(server.uri())
        .with_insecure_test_origin();

    let mut seen_code = String::new();
    let session = auth
        .login_device_flow(None, None, |prompt| {
            seen_code = format!("{} {}", prompt.verification_uri, prompt.user_code);
        })
        .await
        .unwrap();
    assert_eq!(
        seen_code,
        "https://oauth.example.test/login/device ABCD-1234"
    );
    assert_eq!(session.access_token, "ghu_device_flow_access");
    assert_eq!(session.client_id, "Iv23liFromManifest");

    let resolved = auth.resolve_token("github.com").await.unwrap();
    assert_eq!(resolved.token, "ghu_device_flow_access");
    assert_eq!(resolved.source, GitHubTokenSource::OAuthKeystore);

    assert!(auth.logout(None).await.unwrap());
    assert!(!auth.logout(None).await.unwrap());
    assert!(auth.resolve_token("github.com").await.is_none());
}

#[tokio::test]
async fn device_flow_reports_missing_client_id_and_denied_authorization() {
    let missing_cfg = GitHubConfig::default()
        .with_oauth_client_id("")
        .with_oauth_client_id_url("")
        .without_gh_cli_fallback();
    let missing_auth = GitHubAuth::new(missing_cfg, test_broker()).unwrap();
    let missing_err = missing_auth
        .login_device_flow(None, None, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(missing_err, GitHubAuthError::MissingClientId));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "dev_denied_1",
            "user_code": "DENY-0001",
            "verification_uri": "https://oauth.example.test/login/device",
            "expires_in": 60,
            "interval": 1
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "error": "access_denied",
            "error_description": "user cancelled"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let cfg = GitHubConfig::default()
        .with_oauth_client_id("Iv23liDenied01")
        .without_gh_cli_fallback();
    let auth = GitHubAuth::new(cfg, test_broker())
        .unwrap()
        .with_oauth_base(server.uri());
    let denied_err = auth
        .login_device_flow(None, None, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(denied_err, GitHubAuthError::DeviceFlowDenied));
}

#[tokio::test]
async fn expiring_oauth_token_refreshes_once_across_concurrent_callers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=ghr_initial_refresh"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(40))
                .set_body_json(json!({
                    "access_token": "ghu_rotated_access",
                    "token_type": "bearer",
                    "expires_in": 28800,
                    "refresh_token": "ghr_rotated_refresh",
                    "refresh_token_expires_in": 15_897_600
                })),
        )
        .expect(1)
        .mount(&server)
        .await;

    let cfg = GitHubConfig::default().without_gh_cli_fallback();
    let broker = test_broker();
    let expiring = GitHubOAuthSession {
        host: "github.com".to_owned(),
        client_id: "Iv23liRotate01".to_owned(),
        access_token: "ghu_expiring_access".to_owned(),
        scheme: "bearer".to_owned(),
        expires_at: Some(now_unix_epoch() + 30),
        refresh_token: Some("ghr_initial_refresh".to_owned()),
        refresh_token_expires_at: Some(now_unix_epoch() + 86_400),
    };
    broker
        .set_stored_account(
            &oauth_account_name("github.com"),
            &serde_json::to_string(&expiring).unwrap(),
        )
        .await
        .unwrap();

    let auth = Arc::new(
        GitHubAuth::new(cfg, Arc::clone(&broker))
            .unwrap()
            .with_oauth_base(server.uri()),
    );

    let (r1, r2, r3, r4) = tokio::join!(
        auth.resolve_token("github.com"),
        auth.resolve_token("github.com"),
        auth.resolve_token("github.com"),
        auth.resolve_token("github.com"),
    );
    assert_eq!(r1.unwrap().token, "ghu_rotated_access");
    assert_eq!(r2.unwrap().token, "ghu_rotated_access");
    assert_eq!(r3.unwrap().token, "ghu_rotated_access");
    let last = r4.unwrap();
    assert_eq!(last.token, "ghu_rotated_access");
    assert_eq!(last.source, GitHubTokenSource::OAuthKeystore);
}

#[tokio::test]
async fn site_github_uses_origin_bound_auth_and_records_rate_limits() {
    let api_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/acme/demo"))
        .and(header("authorization", "Bearer ghp_site_secret_token"))
        .and(header("x-github-api-version", GITHUB_API_VERSION))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-ratelimit-limit", "5000")
                .insert_header("x-ratelimit-remaining", "4998")
                .insert_header("x-ratelimit-used", "2")
                .insert_header("x-ratelimit-reset", "1900000000")
                .insert_header("x-ratelimit-resource", "core")
                .set_body_json(json!({
                    "full_name": "acme/demo",
                    "description": "Synthetic repository fixture for authenticated site:github verification",
                    "language": "Rust",
                    "stargazers_count": 42,
                    "forks_count": 5,
                    "default_branch": "main"
                })),
        )
        .expect(1)
        .mount(&api_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/demo/readme"))
        .and(header("authorization", "Bearer ghp_site_secret_token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                "This synthetic repository README contains enough content to pass the site handler quality gate cleanly.",
            ),
        )
        .expect(1)
        .mount(&api_server)
        .await;

    let broker = test_broker();
    broker
        .set_secret(ProviderKey::GitHub, "ghp_site_secret_token")
        .await
        .unwrap();
    let cfg = GitHubConfig::default()
        .with_api_base(api_server.uri())
        .without_gh_cli_fallback();
    let auth = Arc::new(
        GitHubAuth::new(cfg, broker)
            .unwrap()
            .with_insecure_test_origin(),
    );

    let endpoints = SiteEndpoints {
        github_api: api_server.uri(),
        ..SiteEndpoints::default()
    };
    let fetch_opts = FetchOptions::default().with_github_auth(Arc::clone(&auth));
    let http_cfg = HttpConfig::default().with_allow_private_hosts();
    let free_client = build_fetch_client_with(&http_cfg).unwrap();

    let repo_url = Url::parse("https://github.com/acme/demo").unwrap();
    let fetched = fetch_site(&free_client, &repo_url, &fetch_opts, &endpoints)
        .await
        .unwrap();
    assert_eq!(fetched.method, "site:github");
    assert_snapshot!("site_github_authenticated_repo", fetched.body);

    let limits = auth.rate_limits().snapshot("github.com");
    let core = limits.get("core").unwrap();
    assert_eq!(core.limit, 5000);
    assert_eq!(core.remaining, 4998);
    assert_eq!(core.used, 2);
}

#[tokio::test]
async fn github_auth_blocks_untrusted_origins_redirects_and_reports_rate_limits() {
    let api_server = MockServer::start().await;
    let untrusted_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/rate-limited"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-limit", "5000")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", "1900000999")
                .insert_header("x-ratelimit-resource", "search"),
        )
        .expect(1)
        .mount(&api_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirect-leak"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/stolen", untrusted_server.uri())),
        )
        .expect(1)
        .mount(&api_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/stolen"))
        .respond_with(ResponseTemplate::new(200).set_body_string("should never be called"))
        .expect(0)
        .mount(&untrusted_server)
        .await;

    let broker = test_broker();
    broker
        .set_secret(ProviderKey::GitHub, "ghp_site_secret_token")
        .await
        .unwrap();
    let cfg = GitHubConfig::default()
        .with_api_base(api_server.uri())
        .without_gh_cli_fallback();
    let auth = GitHubAuth::new(cfg, broker)
        .unwrap()
        .with_insecure_test_origin();

    let req = GitHubGetRequest {
        accept: "application/vnd.github+json",
        deadline: Instant::now() + Duration::from_secs(5),
        ttfb_timeout: Duration::from_secs(2),
        max_body_bytes: 64 * 1024,
    };

    let untrusted_url = Url::parse(&format!("{}/stolen", untrusted_server.uri())).unwrap();
    assert!(!auth.is_trusted_api_url("github.com", &untrusted_url));
    assert!(
        auth.get_authenticated_text("github.com", &untrusted_url, &req)
            .await
            .unwrap()
            .is_none()
    );

    let redirect_url = Url::parse(&format!("{}/redirect-leak", api_server.uri())).unwrap();
    assert!(
        auth.get_authenticated_text("github.com", &redirect_url, &req)
            .await
            .unwrap()
            .is_none()
    );

    let limited_url = Url::parse(&format!("{}/rate-limited", api_server.uri())).unwrap();
    let err = auth
        .get_authenticated_text("github.com", &limited_url, &req)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        GitHubAuthError::RateLimited {
            host: _,
            ref resource,
            reset_epoch: Some(1_900_000_999),
            retry_after_secs: None,
            authenticated: true,
        } if resource == "search"
    ));
    assert_snapshot!(
        err.to_string(),
        @"GitHub search rate limit reached on github.com (resets at unix 1900000999)"
    );
}

#[rstest]
#[case::empty_api_base(indoc! {r#"
    [github]
    api_base = "   "
"#})]
#[case::malformed_api_base(indoc! {r#"
    [github]
    api_base = "://not-a-url"
"#})]
#[case::ftp_api_base(indoc! {r#"
    [github]
    api_base = "ftp://api.github.test"
"#})]
#[case::malformed_manifest_url(indoc! {r#"
    [github]
    oauth_client_id_url = "://not-a-url"
"#})]
#[case::http_manifest_url(indoc! {r#"
    [github]
    oauth_client_id_url = "http://insecure.example.test/app.json"
"#})]
#[case::zero_gh_timeout(indoc! {r#"
    [github]
    gh_cli_timeout = "0s"
"#})]
fn github_config_validation_rejects_invalid_fields(#[case] raw: &str) {
    assert!(parse_config(raw).is_err(), "expected invalid config: {raw}");
}

#[test]
fn github_config_validation_accepts_https_endpoints() {
    let valid = parse_config(indoc! {r#"
        [github]
        api_base = "https://api.github.test"
        oauth_client_id_url = "https://config.example.test/github-app.json"
    "#});
    assert!(valid.is_ok(), "expected valid config, got: {valid:?}");
}

#[tokio::test]
async fn device_flow_scopes_baked_client_id_to_github_com_and_propagates_custom_manifest_errors() {
    let default_cfg = GitHubConfig::default();
    assert!(default_cfg.oauth_client_id.starts_with("Iv23li"));

    let srv = MockServer::start().await;
    let m_get = || Mock::given(method("GET")).and(path("/github-app.json"));
    m_get()
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"client_id": "Iv23liCustomManifest"})),
        )
        .up_to_n_times(1)
        .mount(&srv)
        .await;
    m_get()
        .respond_with(ResponseTemplate::new(503))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/login/device/code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "dc_rot",
            "user_code": "ROT-1234",
            "verification_uri": "https://github.example.test/login/device",
            "expires_in": 900,
            "interval": 1
        })))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "ghu_live_or_baked",
            "token_type": "bearer",
            "expires_in": 28_800
        })))
        .mount(&srv)
        .await;

    let custom_auth = GitHubAuth::new(
        GitHubConfig::default()
            .with_oauth_client_id_url(format!("{}/github-app.json", srv.uri()))
            .without_gh_cli_fallback(),
        test_broker(),
    )
    .unwrap()
    .with_oauth_base(srv.uri())
    .with_insecure_test_origin();
    let live = custom_auth
        .login_device_flow(None, None, |_| {})
        .await
        .unwrap();
    assert_eq!(live.client_id, "Iv23liCustomManifest");
    let err = custom_auth
        .login_device_flow(None, None, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, GitHubAuthError::ManifestFetch { .. }));

    let offline_auth = GitHubAuth::new(
        GitHubConfig::default()
            .with_oauth_client_id_url("")
            .without_gh_cli_fallback(),
        test_broker(),
    )
    .unwrap()
    .with_oauth_base(srv.uri());
    let baked = offline_auth
        .login_device_flow(None, None, |_| {})
        .await
        .unwrap();
    assert_eq!(baked.client_id, default_cfg.oauth_client_id);

    let ghe_auth = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        test_broker(),
    )
    .unwrap();
    let ghe_err = ghe_auth
        .login_device_flow(Some("ghe.example.test"), None, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(ghe_err, GitHubAuthError::MissingClientId));
}
