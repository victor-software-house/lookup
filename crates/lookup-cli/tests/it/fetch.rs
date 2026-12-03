//! Local test-server coverage for `lookup fetch` steps 0 to 7, quality gate
//! rules, fallback note, 429 retry, truncation, and binary rejection.

use std::time::Duration;

use lookup_cli::fetch::{
    FetchError, FetchOptions, derive_llms_probe_urls, derive_md_probe_url, fetch_free,
    find_alternate_markdown_links, normalize_url,
};
use lookup_cli::http::HttpError;
use lookup_cli::quality::{is_low_quality, passes_quality_gate};
use url::Url;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn rich_markdown(title: &str) -> String {
    [
        format!("# {title}"),
        String::new(),
        "This document provides complete, self-contained technical documentation covering every detail of the subject cleanly and clearly.".to_owned(),
    ]
    .join("\n")
}

#[test]
fn step_0_normalizes_urls_and_rejects_bad_schemes() {
    assert_eq!(
        normalize_url("https:/example.com/docs").unwrap().as_str(),
        "https://example.com/docs"
    );
    assert_eq!(
        normalize_url("http:/example.com/a").unwrap().as_str(),
        "http://example.com/a"
    );
    assert_eq!(
        normalize_url("example.com/guide").unwrap().as_str(),
        "https://example.com/guide"
    );
    assert!(matches!(
        normalize_url("ftp://example.com/file"),
        Err(FetchError::InvalidUrl(_))
    ));
    assert!(matches!(
        normalize_url("   "),
        Err(FetchError::InvalidUrl(_))
    ));
}

#[test]
fn md_and_llms_probe_urls_follow_design_contract() {
    let dir_url = Url::parse("https://example.com/a/b/").unwrap();
    assert_eq!(
        derive_md_probe_url(&dir_url).unwrap().as_str(),
        "https://example.com/a/b/index.html.md"
    );
    let file_url = Url::parse("https://example.com/a/page.html?x=1#top").unwrap();
    assert_eq!(
        derive_md_probe_url(&file_url).unwrap().as_str(),
        "https://example.com/a/page.html.md"
    );
    let already_md = Url::parse("https://example.com/readme.md").unwrap();
    assert!(derive_md_probe_url(&already_md).is_none());

    // Deep path probes at most 3 parent directories (6 files) + 3 root files =
    // 9.
    let deep = Url::parse("https://example.com/a/b/c/d/page.html").unwrap();
    let probes = derive_llms_probe_urls(&deep);
    let paths: Vec<&str> = probes.iter().map(Url::path).collect();
    assert_eq!(
        paths,
        vec![
            "/a/b/c/d/llms.txt",
            "/a/b/c/d/llms.md",
            "/a/b/c/llms.txt",
            "/a/b/c/llms.md",
            "/a/b/llms.txt",
            "/a/b/llms.md",
            "/.well-known/llms.txt",
            "/llms.txt",
            "/llms.md",
        ]
    );

    let root = Url::parse("https://example.com/").unwrap();
    let root_probes = derive_llms_probe_urls(&root);
    let root_paths: Vec<&str> = root_probes.iter().map(Url::path).collect();
    assert_eq!(
        root_paths,
        vec!["/.well-known/llms.txt", "/llms.txt", "/llms.md"]
    );
}

#[test]
fn quality_gate_table_covers_both_low_quality_rules() {
    let nav_lines = (1..=12)
        .map(|i| format!("Nav item {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let cases = [
        ("short body", false, false),
        (
            "Please enable JavaScript to continue reading this application page and load interactive widgets properly.",
            true,
            false,
        ),
        (nav_lines.as_str(), true, false),
        (
            "This is a substantive technical paragraph with well over one hundred characters of clear, meaningful prose that requires no JavaScript to read.",
            false,
            true,
        ),
    ];

    for (input, expect_low_quality, expect_pass) in cases {
        assert_eq!(
            is_low_quality(input),
            expect_low_quality,
            "is_low_quality mismatch for: {input}"
        );
        assert_eq!(
            passes_quality_gate(input),
            expect_pass,
            "passes_quality_gate mismatch for: {input}"
        );
    }
}

#[tokio::test]
async fn step_2_and_3_direct_markdown_sends_identity_and_accept_headers() {
    let server = MockServer::start().await;
    let body = rich_markdown("Direct Markdown");
    Mock::given(method("GET"))
        .and(path("/doc"))
        .and(header("accept-encoding", "identity"))
        .and(header(
            "accept",
            "text/markdown, text/plain;q=0.9, text/html;q=0.8",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/markdown; charset=utf-8")
                .set_body_string(body.clone()),
        )
        .mount(&server)
        .await;

    let result = fetch_free(&format!("{}/doc", server.uri()), &FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(result.method, "direct-markdown");
    assert_eq!(result.content_type, "text/markdown");
    assert_eq!(result.body, body);
    assert!(!result.truncated);
}

#[tokio::test]
async fn step_4_alternate_markdown_link_wins_when_present() {
    let server = MockServer::start().await;
    let html = r#"<!doctype html><html><head><link rel="alternate" type="text/markdown" href="/doc.md"></head><body><p>tiny</p></body></html>"#;
    let alt_md = rich_markdown("Alternate Markdown");

    Mock::given(method("GET"))
        .and(path("/doc"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(html),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/doc.md"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/markdown")
                .set_body_string(alt_md.clone()),
        )
        .mount(&server)
        .await;

    let result = fetch_free(&format!("{}/doc", server.uri()), &FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(result.method, "alternate-link");
    assert_eq!(result.body, alt_md);
}

#[tokio::test]
async fn step_5_md_probe_resolves_directory_index_and_falls_through_on_html() {
    let server = MockServer::start().await;
    let html = "<!doctype html><html><head><title>x</title></head><body><p>short</p></body></html>";
    let md = rich_markdown("Index Mirror");

    Mock::given(method("GET"))
        .and(path("/docs/"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(html),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/docs/index.html.md"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/markdown")
                .set_body_string(md.clone()),
        )
        .mount(&server)
        .await;

    let result = fetch_free(&format!("{}/docs/", server.uri()), &FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(result.method, "md-probe");
    assert_eq!(result.body, md);
}

#[tokio::test]
async fn step_6_readability_extracts_article_and_converts_to_markdown() {
    let server = MockServer::start().await;
    let html = [
        "<!doctype html><html><head><title>Article</title></head><body>",
        "<nav><ul><li>Home</li><li>About</li></ul></nav>",
        "<article><h1>Rust Systems Guide</h1>",
        "<p>This article explains how to extract the primary content of an HTML document cleanly using dom_smoothie and convert it to clean Markdown with htmd.</p>",
        "<p>Secondary paragraphs provide enough substance for readability scoring to select the article element over surrounding navigation chrome.</p>",
        "</article></body></html>",
    ]
    .join("\n");

    Mock::given(method("GET"))
        .and(path("/post.html"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(html),
        )
        .mount(&server)
        .await;

    let result = fetch_free(
        &format!("{}/post.html", server.uri()),
        &FetchOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.method, "readability");
    assert!(result.body.contains("Rust Systems Guide"));
    assert!(result.body.contains("dom_smoothie"));
}

#[tokio::test]
async fn step_7_llms_txt_prefers_deeper_match_even_when_root_answers_first() {
    let server = MockServer::start().await;
    let shell_html = "<!doctype html><html><body><div>Loading...</div></body></html>";
    let deeper_body = rich_markdown("Deeper Section llms.txt");
    let root_body = rich_markdown("Root llms.txt");

    Mock::given(method("GET"))
        .and(path("/docs/guide/intro"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(shell_html),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/docs/guide/llms.txt"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/plain")
                .set_body_string(deeper_body.clone())
                .set_delay(Duration::from_millis(80)),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/llms.txt"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/plain")
                .set_body_string(root_body),
        )
        .mount(&server)
        .await;

    let result = fetch_free(
        &format!("{}/docs/guide/intro", server.uri()),
        &FetchOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.method, "llms-txt");
    assert_eq!(result.body, deeper_body);
}

#[tokio::test]
async fn low_quality_fallback_returns_first_body_over_100_chars_with_note() {
    let server = MockServer::start().await;
    let js_gate_html = [
        "<!doctype html><html><head><title>App</title></head><body>",
        "<article><p>Please enable JavaScript in your browser settings to view this interactive dashboard and all of its dynamic panels.</p></article>",
        "</body></html>",
    ]
    .join("\n");

    Mock::given(method("GET"))
        .and(path("/spa"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string(js_gate_html),
        )
        .mount(&server)
        .await;

    let result = fetch_free(&format!("{}/spa", server.uri()), &FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(result.method, "readability");
    assert!(
        result
            .notes
            .iter()
            .any(|note| note.contains("quality gate")),
        "expected fallback note, got {:?}",
        result.notes
    );
}

#[tokio::test]
async fn retries_429_once_rejects_pdf_and_marks_truncation() {
    let server = MockServer::start().await;
    let md = rich_markdown("After 429");

    // 429 on first attempt, 200 on second.
    Mock::given(method("GET"))
        .and(path("/rate-limited"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rate-limited"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/markdown")
                .set_body_string(md.clone()),
        )
        .mount(&server)
        .await;

    let retried = fetch_free(
        &format!("{}/rate-limited", server.uri()),
        &FetchOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(retried.body, md);

    // PDF rejected naming content-type.
    Mock::given(method("GET"))
        .and(path("/paper.pdf"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/pdf")
                .set_body_bytes(b"%PDF-1.7"),
        )
        .mount(&server)
        .await;
    let pdf_err = fetch_free(
        &format!("{}/paper.pdf", server.uri()),
        &FetchOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        pdf_err,
        FetchError::Http(HttpError::UnsupportedContentType { ref content_type })
            if content_type == "application/pdf"
    ));

    // Truncation sets truncated = true and trims partial trailing UTF-8 bytes
    // without inserting U+FFFD.
    Mock::given(method("GET"))
        .and(path("/huge"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/plain")
                .set_body_string("é".repeat(400)),
        )
        .mount(&server)
        .await;
    let truncated = fetch_free(
        &format!("{}/huge", server.uri()),
        &FetchOptions {
            max_body_bytes: 511,
            ..FetchOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(truncated.truncated);
    assert_eq!(truncated.body.len(), 510);
    assert!(!truncated.body.contains('\u{fffd}'));

    // Cross-origin `<link rel="alternate">` is rejected to prevent SSRF.
    let base = Url::parse("https://example.com/page").unwrap();
    let hostile = r#"<html><head><link rel="alternate" type="text/markdown" href="http://169.254.169.254/latest.md"><link rel="alternate" type="text/markdown" href="/safe.md"></head></html>"#;
    let links = find_alternate_markdown_links(hostile, &base);
    assert_eq!(
        links,
        vec![Url::parse("https://example.com/safe.md").unwrap()]
    );
}
