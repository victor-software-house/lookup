//! Full CLI surface snapshot suite (`--help`, `skill`, and `describe`) for
//! `lookup`.

use ctl_fixture::{SurfaceRunner, surface_snapshot_tests};
use lookup::cli::app;

surface_snapshot_tests! {
    app: app(),
    runner: SurfaceRunner::builder()
        .binary(env!("CARGO_BIN_EXE_lookup"))
        .redact_version(env!("CARGO_PKG_VERSION"))
        .build(),
}
