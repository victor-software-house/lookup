//! Integration tests for GitHub App RFC 8628 Device Flow OAuth login, remote
//! client-ID manifest resolution, and single-flight refresh token rotation.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use lookup_core::{
    config::GitHubConfig,
    credentials::{
        github::{GitHubAuth, GitHubAuthError, GitHubTokenSource},
        github_oauth::{GitHubOAuthSession, oauth_account_name},
    },
};
use serde_json::json;
use wiremock::{
    Mock, MockServer, Request, Respond, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

use super::{now_unix_epoch, test_broker};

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
    assert!(matches!(
        err,
        GitHubAuthError::ManifestFetch { url: _, detail: _ }
    ));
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
    let ghe = GitHubAuth::new(
        GitHubConfig::default().without_gh_cli_fallback(),
        test_broker(),
    )
    .unwrap()
    .login_device_flow(Some("ghe.example.test"), None, |_| {})
    .await;
    assert!(matches!(ghe, Err(GitHubAuthError::MissingClientId)));
}
