#!/usr/bin/env nu
#MISE description="Fail when any committed conversion or generated client differs from a fresh run"

use mise-tasks/lib/openapi.nu

def main [] {
    let cfg = (openapi load-config)
    let toolchain = ($env.RUSTFMT_TOOLCHAIN? | default "")
    let out_dir = "target/generate-check"
    mkdir $out_dir

    for provider in $cfg.providers {
        let tmp_converted = ($out_dir | path join $"($provider.name)-3.0.json")
        let tmp_generated = ($out_dir | path join $"($provider.name).rs")
        openapi convert-spec-file $provider $tmp_converted
        let allow_args = if ($provider.rustdoc_allows | is-empty) {
            []
        } else {
            [ ($provider.rustdoc_allows | str join ",") ]
        }
        ^cargo run --quiet --package codegen -- $tmp_converted $tmp_generated ...$allow_args
        let fmt_args = (if ($toolchain | is-empty) { [] } else { [ $toolchain ] })
        ^rustfmt ...$fmt_args --config-path rustfmt.toml $tmp_generated
        ^diff -u $provider.converted_path $tmp_converted
        ^diff -u $provider.generated_path $tmp_generated
    }
}
