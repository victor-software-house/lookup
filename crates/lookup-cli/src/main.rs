//! Binary entry point for `lookup`.

use std::process::ExitCode;

fn main() -> ExitCode {
    lookup_cli::cli::run()
}
