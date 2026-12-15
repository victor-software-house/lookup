#!/usr/bin/env nu
#MISE description="Convert vendored OpenAPI descriptions to 3.0 and generate all API clients"

use mise-tasks/lib/openapi.nu

def main [] {
    let cfg = (openapi load-config)
    let toolchain = ($env.RUSTFMT_TOOLCHAIN? | default "")

    for provider in $cfg.providers {
        openapi convert-spec-file $provider $provider.converted_path
        let allow_args = if ($provider.rustdoc_allows | is-empty) {
            []
        } else {
            [ ($provider.rustdoc_allows | str join ",") ]
        }
        ^cargo run --quiet --package codegen -- $provider.converted_path $provider.generated_path ...$allow_args
        let fmt_args = (if ($toolchain | is-empty) { [] } else { [ $toolchain ] })
        ^rustfmt ...$fmt_args --config-path rustfmt.toml $provider.generated_path
    }
}
