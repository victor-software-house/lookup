//! Single integration test binary for `lookup-cli`.

#![expect(
    clippy::unwrap_used,
    reason = "integration test helpers panic on setup failure like tests do"
)]

mod cli;
mod fetch;
