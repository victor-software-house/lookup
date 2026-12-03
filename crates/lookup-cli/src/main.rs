//! Binary entry point for `lookup`.

use std::process::ExitCode;

use lookup_cli::cli;

fn main() -> ExitCode {
    cli::run()
}
