//! Binary entry point for `lookup`.

use std::process::ExitCode;

use lookup::cli;

fn main() -> ExitCode {
    cli::run()
}
