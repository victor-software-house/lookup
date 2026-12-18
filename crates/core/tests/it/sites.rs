//! Fixture-backed integration tests for all nine Step 1 site handlers
//! (`LKP-003`): `github`, `docs-rs`, `crates-io`, `npm`, `pypi`,
//! `stackoverflow`, `wikipedia`, `arxiv`, and `rfc`.

use indoc::indoc;
use lookup_core::config::Config;
use lookup_core::fetch::FetchOptions;
use lookup_core::http::build_fetch_client_with;
use lookup_core::sites::{GitHubTarget, SiteEndpoints, SiteMatch, fetch_site, match_site};
use lookup_core::ssrf::HostPolicy;
use rstest::rstest;
use serde_json::json;
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn local_options() -> FetchOptions {
    FetchOptions {
        host_policy: HostPolicy::AllowPrivate,
        ..FetchOptions::default()
    }
}

fn local_client() -> Result<reqwest::Client, reqwest::Error> {
    let mut http = Config::default().http;
    http.allow_private_hosts = true;
    build_fetch_client_with(&http)
}

#[rstest]
#[case::example("https://example.com/article")]
#[case::github_settings("https://github.com/settings/tokens")]
#[case::github_owner_only("https://github.com/only-owner")]
#[case::docs_rs_about("https://docs.rs/about")]
#[case::crates_io_category("https://crates.io/categories/web-programming")]
#[case::npm_search("https://www.npmjs.com/search?q=zod")]
#[case::pypi_simple("https://pypi.org/simple/requests/")]
#[case::stackoverflow_tags("https://stackoverflow.com/tags/rust")]
#[case::hn_newest("https://news.ycombinator.com/newest")]
#[case::wikipedia_index("https://en.wikipedia.org/w/index.php?title=Rust")]
#[case::arxiv_list("https://arxiv.org/list/cs.AI/recent")]
#[case::rfc_editor_standards("https://www.rfc-editor.org/standards")]
#[case::ietf_wg("https://datatracker.ietf.org/wg/httpbis/about/")]
fn non_matching_and_unsafe_urls_return_none_from_every_handler(#[case] raw: &str) {
    let parsed = Url::parse(raw).unwrap();
    assert_eq!(
        match_site(&parsed),
        None,
        "expected None for non-matching URL: {raw}"
    );
}

#[test]
fn spot_check_matching_urls_across_handlers() {
    // Spot-check URL shapes across all nine handlers.
    assert_eq!(
        match_site(&Url::parse("https://github.com/acme/widget/blob/main/README.md").unwrap()),
        Some(SiteMatch::GitHub(GitHubTarget::Blob {
            owner: "acme".to_owned(),
            repo: "widget".to_owned(),
            git_ref: "main".to_owned(),
            path: "README.md".to_owned(),
        }))
    );
    assert_eq!(
        match_site(&Url::parse("https://www.npmjs.com/package/@scope/pkg/v/1.2.3").unwrap()),
        Some(SiteMatch::Npm {
            package: "@scope/pkg".to_owned(),
            version: Some("1.2.3".to_owned()),
        })
    );
    assert_eq!(
        match_site(&Url::parse("https://datatracker.ietf.org/doc/html/rfc9110").unwrap()),
        Some(SiteMatch::Rfc { number: 9110 })
    );
    assert_eq!(
        match_site(&Url::parse("https://unix.stackexchange.com/questions/42/how").unwrap()),
        Some(SiteMatch::StackOverflow {
            site_param: "unix".to_owned(),
            question_id: 42,
        })
    );
    assert_eq!(
        match_site(&Url::parse("https://news.ycombinator.com/item?id=42000").unwrap()),
        Some(SiteMatch::HackerNews { item_id: 42_000 })
    );
}

#[tokio::test]
async fn github_handler_covers_blob_repo_tree_and_issue_fixtures() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        github_api: server.uri(),
        github_raw: server.uri(),
        ..SiteEndpoints::default()
    };

    // 1. Blob -> raw file content.
    let blob_body = indoc! {"
        # Raw README

        Fetched straight from raw.githubusercontent.com with zero GitHub HTML navigation chrome.
    "};
    Mock::given(method("GET"))
        .and(path("/acme/widget/main/README.md"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(blob_body.as_bytes().to_vec(), "text/plain"),
        )
        .mount(&server)
        .await;
    let blob_hit = fetch_site(
        &client,
        &Url::parse("https://github.com/acme/widget/blob/main/README.md").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(blob_hit.method, "site:github");
    assert_eq!(blob_hit.body, blob_body);

    // 2. Repo -> metadata + README.
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "full_name": "acme/widget",
            "description": "Fast Rust HTTP toolkit for structured document retrieval.",
            "language": "Rust",
            "default_branch": "main",
            "stargazers_count": 4200,
            "forks_count": 310,
            "license": { "spdx_id": "MIT" },
            "topics": ["rust", "cli"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget/readme"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(blob_body.as_bytes().to_vec(), "text/plain"),
        )
        .mount(&server)
        .await;
    let repo_hit = fetch_site(
        &client,
        &Url::parse("https://github.com/acme/widget").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(repo_hit.method, "site:github");
    insta::assert_snapshot!("site_github_repo", repo_hit.body);

    // 3. Issue -> issue + comments.
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget/issues/77"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 77,
            "title": "Support conditional 304 revalidation",
            "state": "open",
            "user": { "login": "alice" },
            "labels": [{ "name": "enhancement" }],
            "body": "Adding ETag and Last-Modified headers avoids downloading unchanged responses on cache refresh."
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget/issues/77/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "user": { "login": "bob" },
            "body": "Implemented conditional cache revalidation."
        }])))
        .mount(&server)
        .await;
    let issue_hit = fetch_site(
        &client,
        &Url::parse("https://github.com/acme/widget/issues/77").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(issue_hit.method, "site:github");
    insta::assert_snapshot!("site_github_issue", issue_hit.body);
}

#[tokio::test]
async fn github_handler_covers_tree_and_pull_fixtures() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        github_api: server.uri(),
        github_raw: server.uri(),
        ..SiteEndpoints::default()
    };

    // Tree -> directory listing at ref.
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget/contents"))
        .and(query_param("ref", "main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "name": "Cargo.toml", "type": "file", "size": 512 },
            { "name": "README.md", "type": "file", "size": 2048 },
            { "name": "LICENSE", "type": "file", "size": 1068 },
            { "name": "src", "type": "dir", "size": 0 }
        ])))
        .mount(&server)
        .await;
    let tree_hit = fetch_site(
        &client,
        &Url::parse("https://github.com/acme/widget/tree/main").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(tree_hit.method, "site:github");
    assert_eq!(
        tree_hit.body,
        indoc! {"
            # acme/widget (main)

            - [file] Cargo.toml (512 bytes)
            - [file] README.md (2048 bytes)
            - [file] LICENSE (1068 bytes)
            - [dir] src
        "}
        .trim_end()
    );

    // Pull request -> issue endpoint formatted with Pull Request heading.
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget/issues/99"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 99,
            "title": "Add HTTP/2 keepalive",
            "state": "closed",
            "user": { "login": "carol" },
            "body": "Keeps pooled connections warm across fetches."
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/widget/issues/99/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "user": null, "body": "   " },
            { "user": null, "body": "Merged cleanly." }
        ])))
        .mount(&server)
        .await;
    let pull_hit = fetch_site(
        &client,
        &Url::parse("https://github.com/acme/widget/pull/99").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(pull_hit.method, "site:github");
    assert!(
        pull_hit
            .body
            .starts_with("# Pull Request #99: Add HTTP/2 keepalive")
    );
    assert!(
        pull_hit.body.ends_with(
            indoc! {"
            ## Comment by @unknown

            Merged cleanly.
        "}
            .trim_end()
        )
    );
}

#[tokio::test]
async fn package_and_docs_handlers_cover_docs_rs_crates_io_npm_and_pypi() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        docs_rs: Some(server.uri()),
        crates_io: server.uri(),
        npm: server.uri(),
        pypi: server.uri(),
        ..SiteEndpoints::default()
    };

    // 1. docs.rs
    let rustdoc_html = indoc! {"
        <!doctype html><html><head><title>widget::Encode - Rust</title></head><body>
        <main><article><h1>Trait widget::Encode</h1>
        <p>A data structure that can be encoded into any data format supported by Widget with zero runtime reflection overhead.</p>
        </article></main></body></html>
    "};
    Mock::given(method("GET"))
        .and(path("/widget/latest/widget/trait.Encode.html"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(rustdoc_html.as_bytes().to_vec(), "text/html"),
        )
        .mount(&server)
        .await;
    let docs_hit = fetch_site(
        &client,
        &Url::parse("https://docs.rs/widget/latest/widget/trait.Encode.html").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(docs_hit.method, "site:docs-rs");
    insta::assert_snapshot!("site_docs_rs", docs_hit.body);

    // 2. crates.io
    Mock::given(method("GET"))
        .and(path("/api/v1/crates/widget"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "crate": {
                "name": "widget",
                "description": "A structured document parsing toolkit for fictional test suites.",
                "max_stable_version": "1.1.0",
                "downloads": 9_500_000,
                "repository": "https://github.com/acme/widget",
                "documentation": "https://docs.rs/widget",
                "keywords": ["parsing", "markdown"],
                "categories": ["parsing"]
            },
            "versions": [{
                "num": "1.1.0",
                "license": "MIT OR Apache-2.0",
                "rust_version": "1.70"
            }]
        })))
        .mount(&server)
        .await;
    let crates_hit = fetch_site(
        &client,
        &Url::parse("https://crates.io/crates/widget").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(crates_hit.method, "site:crates-io");
    insta::assert_snapshot!("site_crates_io", crates_hit.body);
}

#[tokio::test]
async fn npm_and_pypi_handlers_cover_recorded_fixtures() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        npm: server.uri(),
        pypi: server.uri(),
        ..SiteEndpoints::default()
    };

    // 3. npm (scoped package)
    Mock::given(method("GET"))
        .and(path("/@acme%2Ftool"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "@acme/tool",
            "description": "Typed schema validation and code generation toolkit for modern TypeScript workspaces.",
            "dist-tags": { "latest": "4.2.0" },
            "license": "MIT",
            "homepage": "https://example.com/tool",
            "repository": { "url": "git+https://github.com/acme/tool.git" },
            "keywords": ["schema", "typescript"],
            "readme": "Install with bun add @acme/tool and define strict schemas."
        })))
        .mount(&server)
        .await;
    let npm_hit = fetch_site(
        &client,
        &Url::parse("https://www.npmjs.com/package/@acme/tool").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(npm_hit.method, "site:npm");
    insta::assert_snapshot!("site_npm", npm_hit.body);

    // 4. PyPI
    Mock::given(method("GET"))
        .and(path("/pypi/acme-client/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "info": {
                "name": "acme-client",
                "version": "0.28.1",
                "summary": "A fictional HTTP client for Python supporting sync and async APIs.",
                "author": "Alex Rivera",
                "license": "BSD-3-Clause",
                "requires_python": ">=3.9",
                "project_urls": { "Homepage": "https://client.acme.test/" },
                "description": "Acme Client is a fictional HTTP client for Python 3 test fixtures."
            }
        })))
        .mount(&server)
        .await;
    let pypi_hit = fetch_site(
        &client,
        &Url::parse("https://pypi.org/project/acme-client/").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(pypi_hit.method, "site:pypi");
    insta::assert_snapshot!("site_pypi", pypi_hit.body);
}

#[tokio::test]
async fn stackoverflow_handler_renders_question_answers_and_sorted_comments() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        stackexchange: server.uri(),
        ..SiteEndpoints::default()
    };

    Mock::given(method("GET"))
        .and(path("/2.3/questions/12345"))
        .and(query_param("site", "stackoverflow"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "title": "How to avoid unnecessary allocations in Rust?",
                "score": 142,
                "tags": ["rust", "performance"],
                "body": "<p>What is the cleanest way to reuse scratch buffers across calls in Rust?</p>"
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/2.3/questions/12345/comments"))
        .and(query_param("site", "stackoverflow"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [
                {
                    "post_id": 12345,
                    "score": 3,
                    "owner": { "display_name": "low_vote" },
                    "body": "Lower-ranked question comment."
                },
                {
                    "post_id": 12345,
                    "score": 19,
                    "owner": { "display_name": "high_vote" },
                    "body": "Top-ranked question comment with <code>Vec::clear</code>."
                }
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/2.3/questions/12345/answers"))
        .and(query_param("site", "stackoverflow"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "answer_id": 98765,
                "score": 215,
                "is_accepted": true,
                "body": "<p>Keep a reusable workspace struct or <code>thread_local!</code> buffer and recycle backing vectors between parses.</p>"
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/2.3/answers/98765/comments"))
        .and(query_param("site", "stackoverflow"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [
                {
                    "post_id": 98765,
                    "score": 4,
                    "owner": { "display_name": "second_commenter" },
                    "body": "Remember to cap capacity so spikes do not leak memory."
                },
                {
                    "post_id": 98765,
                    "score": 27,
                    "owner": { "display_name": "top_commenter" },
                    "body": "Also watch out for async tasks holding borrows across await points."
                }
            ]
        })))
        .mount(&server)
        .await;
    let so_hit = fetch_site(
        &client,
        &Url::parse("https://stackoverflow.com/questions/12345/how-to-avoid-allocations").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(so_hit.method, "site:stackoverflow");
    insta::assert_snapshot!("site_stackoverflow", so_hit.body);
}

#[tokio::test]
async fn wikipedia_handler_renders_summary_and_article() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        wikipedia: Some(server.uri()),
        ..SiteEndpoints::default()
    };

    Mock::given(method("GET"))
        .and(path("/api/rest_v1/page/summary/HTTP"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "title": "HTTP",
            "description": "Application layer protocol for distributed hypermedia systems",
            "extract": "Hypertext Transfer Protocol is an application layer protocol in the Internet protocol suite model."
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/rest_v1/page/html/HTTP"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            b"<html><body><article><p>HTTP functions as a request-response protocol in the client-server model.</p></article></body></html>"
                .to_vec(),
            "text/html",
        ))
        .mount(&server)
        .await;
    let wiki_hit = fetch_site(
        &client,
        &Url::parse("https://en.wikipedia.org/wiki/HTTP").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(wiki_hit.method, "site:wikipedia");
    insta::assert_snapshot!("site_wikipedia", wiki_hit.body);
}

#[tokio::test]
async fn arxiv_and_rfc_handlers_cover_recorded_fixtures() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        arxiv: server.uri(),
        rfc_editor: server.uri(),
        ..SiteEndpoints::default()
    };

    // 3. arXiv
    let arxiv_xml = indoc! {r#"
        <?xml version="1.0" encoding="UTF-8"?>
        <feed><entry>
        <title>Fast Zero-Copy HTML Extraction &amp; Ranking</title>
        <published>2026-01-15T00:00:00Z</published>
        <updated>2026-02-01T00:00:00Z</updated>
        <author><name>Jane Researcher</name></author>
        <author><name>Alex Engineer</name></author>
        <summary>We present a single-pass DOM extraction pipeline that reduces latency and improves recall across heterogeneous web documents.</summary>
        </entry></feed>
    "#};
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .and(query_param("id_list", "2601.00001"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(arxiv_xml.as_bytes().to_vec(), "application/atom+xml"),
        )
        .mount(&server)
        .await;
    let arxiv_hit = fetch_site(
        &client,
        &Url::parse("https://arxiv.org/abs/2601.00001").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(arxiv_hit.method, "site:arxiv");
    insta::assert_snapshot!("site_arxiv", arxiv_hit.body);

    // 4. RFC
    let rfc_txt = indoc! {"
        Internet Engineering Task Force (IETF)                          A. Rivera
        Request for Comments: 9110                                      June 2026

        Protocol Semantics: This fictional fixture describes test protocol framing and common terminology.
    "};
    Mock::given(method("GET"))
        .and(path("/rfc/rfc9110.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(rfc_txt.as_bytes().to_vec(), "text/plain"),
        )
        .mount(&server)
        .await;
    let rfc_hit = fetch_site(
        &client,
        &Url::parse("https://datatracker.ietf.org/doc/html/rfc9110").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(rfc_hit.method, "site:rfc");
    assert_eq!(rfc_hit.body, rfc_txt);
}

#[tokio::test]
async fn hackernews_handler_renders_story_and_comment_trees_from_firebase_fixtures() {
    let server = MockServer::start().await;
    let client = local_client().unwrap();
    let opts = local_options();
    let endpoints = SiteEndpoints {
        hackernews: server.uri(),
        ..SiteEndpoints::default()
    };

    Mock::given(method("GET"))
        .and(path("/v0/item/1001.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1001,
            "type": "story",
            "by": "founder",
            "title": "Single-pass HTML extraction in Rust",
            "url": "https://example.com/single-pass",
            "score": 321,
            "descendants": 42,
            "kids": [2001, 2002, 2003]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/item/2001.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2001,
            "type": "comment",
            "by": "alice",
            "parent": 1001,
            "text": "<p>Streaming extraction avoids building a second DOM tree and cuts latency noticeably.</p>",
            "kids": [3001]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/item/2002.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2002,
            "type": "comment",
            "deleted": true,
            "text": "should not appear"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/item/2003.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2003,
            "type": "comment",
            "by": "carol",
            "parent": 1001,
            "text": "<p>Benchmarks look great on real documentation pages.</p>",
            "kids": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/item/3001.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 3001,
            "type": "comment",
            "by": "bob",
            "parent": 2001,
            "text": "<p>Agreed, memory usage also drops significantly on large pages.</p>",
            "kids": []
        })))
        .mount(&server)
        .await;

    let story = fetch_site(
        &client,
        &Url::parse("https://news.ycombinator.com/item?id=1001").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(story.method, "site:hackernews");
    insta::assert_snapshot!("site_hackernews_story", story.body);

    let comment = fetch_site(
        &client,
        &Url::parse("https://news.ycombinator.com/item?id=2001").unwrap(),
        &opts,
        &endpoints,
    )
    .await
    .unwrap();
    assert_eq!(comment.method, "site:hackernews");
    insta::assert_snapshot!("site_hackernews_comment", comment.body);
}
