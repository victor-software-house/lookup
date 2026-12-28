//! CLI integration tests for `lookup code` (`--json` and `--format markdown`)
//! backed by a local wiremock `grep.app` MCP server.

use std::process::Command;

use indoc::{formatdoc, indoc};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::common;

#[tokio::test]
async fn lookup_code_cli_renders_json_and_markdown_from_grep_app_mcp() {
    let grep_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/"))
        .and(body_string_contains("searchGitHub"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": false,
                "content": [{
                    "type": "text",
                    "text": indoc! {"
                        Repository: `acme/demo`
                        Path: `src/lib.rs`
                        URL: https://git.example.test/acme/demo/blob/main/src/lib.rs
                        ```rust
                        pub fn demo_fn() {}
                        ```
                    "}
                }]
            }
        })))
        .expect(2)
        .mount(&grep_server)
        .await;

    let dir = common::temp_dir();
    let cfg_path = common::write_file(
        dir.path(),
        "config.toml",
        &formatdoc! {r#"
            [code]
            order = ["grep-app"]
            grep_app_mcp_url = "{uri}"
        "#, uri = grep_server.uri()},
    );

    let json_out = Command::new(env!("CARGO_BIN_EXE_lookup"))
        .args(["--config"])
        .arg(&cfg_path)
        .args(["code", "demo_fn", "--lang", "Rust", "--no-cache", "--json"])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["method"], "grep-app");
    assert_eq!(parsed["results"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["results"][0]["title"], "acme/demo:src/lib.rs");

    let md_out = Command::new(env!("CARGO_BIN_EXE_lookup"))
        .args(["--config"])
        .arg(&cfg_path)
        .args(["code", "demo_fn", "--no-cache", "--format", "markdown"])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .output()
        .unwrap();
    assert!(
        md_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md_text = String::from_utf8(md_out.stdout).unwrap();
    assert_eq!(
        md_text.trim(),
        indoc! {"
            1. [acme/demo:src/lib.rs](<https://git.example.test/acme/demo/blob/main/src/lib.rs>)
            ```
            pub fn demo_fn() {}
            ```
        "}
        .trim()
    );
}

#[tokio::test]
async fn lookup_pkg_cli_renders_text_output() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/crates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "crates": [{
                "name": "acme-cli",
                "max_stable_version": "1.2.0",
                "description": "Synthetic CLI crate",
                "downloads": 500,
                "repository": "https://git.example.test/acme/cli"
            }]
        })))
        .mount(&srv)
        .await;

    let dir = common::temp_dir();
    let cfg_path = common::write_file(
        dir.path(),
        "config.toml",
        &formatdoc! {r#"
            [pkg]
            order = ["crates-io"]
            crates_io_url = "{uri}"
        "#, uri = srv.uri()},
    );

    let pkg_text = Command::new(env!("CARGO_BIN_EXE_lookup"))
        .args(["--config"])
        .arg(&cfg_path)
        .args([
            "pkg",
            "acme-cli",
            "--provider",
            "crates-io",
            "--no-cache",
            "--format",
            "text",
        ])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .output()
        .unwrap();
    assert!(
        pkg_text.status.success(),
        "pkg stderr: {}",
        String::from_utf8_lossy(&pkg_text.stderr)
    );
    let pkg_out = String::from_utf8(pkg_text.stdout).unwrap();
    assert_eq!(
        pkg_out.trim_end(),
        indoc! {"
              query  acme-cli
             method  crates-io
            results  1

            1. [acme-cli 1.2.0](<https://crates.io/crates/acme-cli>) [cargo]
               Synthetic CLI crate
               downloads: 500 | repo: https://git.example.test/acme/cli
        "}
        .trim_end()
    );
}

#[tokio::test]
async fn lookup_docs_cli_renders_text_output() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "isError": false,
                "content": [{ "type": "text", "text": "Acme CLI architecture guide." }]
            }
        })))
        .mount(&srv)
        .await;

    let dir = common::temp_dir();
    let cfg_path = common::write_file(
        dir.path(),
        "config.toml",
        &formatdoc! {r#"
            [docs]
            order = ["deepwiki"]
            deepwiki_mcp_url = "{uri}/mcp"
        "#, uri = srv.uri()},
    );

    let docs_text = Command::new(env!("CARGO_BIN_EXE_lookup"))
        .args(["--config"])
        .arg(&cfg_path)
        .args([
            "docs",
            "acme/cli",
            "--provider",
            "deepwiki",
            "--no-cache",
            "--format",
            "text",
        ])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_CACHE_HOME", dir.path())
        .output()
        .unwrap();
    assert!(
        docs_text.status.success(),
        "docs stderr: {}",
        String::from_utf8_lossy(&docs_text.stderr)
    );
    let docs_out = String::from_utf8(docs_text.stdout).unwrap();
    assert_eq!(
        docs_out.trim_end(),
        indoc! {"
              query  acme/cli
             method  deepwiki
            results  1

            1. [acme/cli wiki structure](<https://deepwiki.com/acme/cli>) [wiki]
            Acme CLI architecture guide.
        "}
        .trim_end()
    );
}
