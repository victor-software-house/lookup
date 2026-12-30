//! Integration test binary for `lookup`.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure like tests do"
)]

mod answer_retry;
mod cache_daemon;
mod cli;
mod code_search;
mod common;
mod config;
mod decisions;
mod exa_additional_queries;
mod fetch;
mod github_auth;
mod paid_fetch;
mod research_extract;
mod search_answer;
mod surface;
