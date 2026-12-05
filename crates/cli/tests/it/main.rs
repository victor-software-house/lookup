//! Integration test binary for `lookup-cli`.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure like tests do"
)]

mod cache_daemon;
mod cli;
mod common;
mod config;
mod decisions;
mod exa_additional_queries;
mod fetch;
mod paid_fetch;
mod search_answer;
