#!/usr/bin/env nu
#MISE description="Offline self-test for OpenAPI upstream drift checker and vendored spec integrity"
#MISE tags=["check"]

use mise-tasks/lib/openapi.nu

def assert-true [cond: bool, msg: string]: nothing -> nothing {
    if not $cond {
        error make { msg: $"assertion failed: ($msg)" }
    }
}

def assert-eq [actual: any, expected: any, label: string]: nothing -> nothing {
    if $actual != $expected {
        error make { msg: $"assertion failed \(($label)\): expected ($expected | to json --raw), got ($actual | to json --raw)" }
    }
}

def verify-vendored-specs [cfg: record]: nothing -> nothing {
    for provider in $cfg.providers {
        assert-true ($provider.spec_path | path exists) $"missing spec: ($provider.spec_path)"
        assert-true ($provider.converted_path | path exists) $"missing converted spec: ($provider.converted_path)"
        assert-true ($provider.generated_path | path exists) $"missing generated client: ($provider.generated_path)"
        assert-true ($provider.jq_path | path exists) $"missing jq filter: ($provider.jq_path)"

        let decoded = (openapi decode-spec-text (open --raw $provider.spec_path) $provider.format)
        assert-true $decoded.ok $"failed to parse vendored ($provider.name): ($decoded | get --optional error | default '')"
        let issues = (openapi validate-openapi-document $decoded.doc $provider.required_paths)
        assert-true ($issues | is-empty) $"vendored ($provider.name) failed validation: ($issues | str join '; ')"

        let converted = (openapi run-jq-conversion $decoded.doc $provider.jq_path)
        assert-true $converted.ok $"jq conversion failed for ($provider.name): ($converted | get --optional error | default '')"
        let post_issues = (openapi validate-openapi-document $converted.doc $provider.required_paths)
        assert-true ($post_issues | is-empty) $"post-conversion ($provider.name) failed validation: ($post_issues | str join '; ')"
    }
}

def test-retry-after []: nothing -> nothing {
    assert-eq (openapi parse-retry-after null 30.0) null "null header"
    assert-eq (openapi parse-retry-after "" 30.0) null "empty header"
    assert-eq (openapi parse-retry-after "0" 30.0) 0.0 "zero delta"
    assert-eq (openapi parse-retry-after "12" 30.0) 12.0 "small delta"
    assert-eq (openapi parse-retry-after "120" 30.0) 30.0 "capped delta"
    assert-eq (openapi parse-retry-after "garbage" 30.0) null "invalid header"

    let now = ("Sat, 05 Dec 2026 12:00:00 GMT" | into datetime)
    assert-eq (openapi parse-retry-after "Sat, 05 Dec 2026 12:00:10 GMT" 30.0 --now $now) 10.0 "future HTTP date"
    assert-eq (openapi parse-retry-after "Sat, 05 Dec 2026 12:05:00 GMT" 30.0 --now $now) 30.0 "capped HTTP date"
    assert-eq (openapi parse-retry-after "Sat, 05 Dec 2026 11:59:50 GMT" 30.0 --now $now) 0.0 "past HTTP date clamped to 0"
}

def test-curl-headers []: nothing -> nothing {
    let raw = (
        "HTTP/1.1 302 Found\r\n"
        + "Location: https://api.example.test/openapi.json\r\n"
        + "\r\n"
        + "HTTP/2 429 Too Many Requests\r\n"
        + "Retry-After: 7\r\n"
        + "Content-Type: application/json\r\n"
        + "\r\n"
    )
    let parsed = (openapi parse-curl-headers $raw)
    assert-eq $parsed.status 429 "final status after redirect"
    assert-eq $parsed.reason "Too Many Requests" "final reason phrase"
    assert-eq ($parsed.headers | get "retry-after") "7" "lowercased retry-after header"
}

def test-json-pointers []: nothing -> nothing {
    assert-eq (openapi unescape-json-pointer "a~1b~0c~01d") "a/b~c~1d" "RFC 6901 unescape order"
    let doc = {
        components: {
            schemas: {
                "a/b": { items: [ { name: "zero" }, { name: "one" } ] }
                "tilde~key": { type: "string" }
            }
        }
    }
    assert-true (openapi resolve-internal-pointer $doc "#").found "root pointer"
    assert-true (openapi resolve-internal-pointer $doc "#/components/schemas/a~1b/items/1/name").found "escaped slash + array index"
    assert-eq (openapi resolve-internal-pointer $doc "#/components/schemas/a~1b/items/1/name").value "one" "resolved value"
    assert-true (openapi resolve-internal-pointer $doc "#/components/schemas/tilde~0key").found "escaped tilde"
    assert-true (not (openapi resolve-internal-pointer $doc "#/components/schemas/a~1b/items/01").found) "leading-zero array index rejected"
    assert-true (not (openapi resolve-internal-pointer $doc "#/components/schemas/missing").found) "missing pointer rejected"
}

def test-checker-scenarios [cfg: record]: nothing -> nothing {
    let base_doc = {
        openapi: "3.1.0"
        info: { title: "Mock API", version: "1.0.0" }
        paths: {
            "/search": {
                post: {
                    responses: {
                        "200": {
                            description: "ok"
                            content: {
                                "application/json": {
                                    schema: { "$ref": "#/components/schemas/SearchResp" }
                                }
                            }
                        }
                    }
                }
            }
        }
        components: {
            schemas: {
                SearchResp: {
                    type: "object"
                    properties: {
                        ok: { type: "boolean" }
                        nested: { "$ref": "#/components/schemas/NestedMeta" }
                    }
                }
                NestedMeta: {
                    type: "object"
                    properties: { id: { type: "string" } }
                }
            }
        }
    }

    let additive_doc = (
        $base_doc
        | upsert info.version "1.1.0"
        | upsert components.schemas.SearchResp.properties.requestId { type: "string" }
    )
    let missing_path_doc = ($base_doc | upsert paths {})
    let broken_ref_doc = ($base_doc | upsert components.schemas { SearchResp: $base_doc.components.schemas.SearchResp })

    let tmp_dir = (^mktemp -d | str trim)
    try {
        let spec_file = ($tmp_dir | path join "mock.json")
        let yaml_file = ($tmp_dir | path join "mock.yaml")
        let jq_file = ($tmp_dir | path join "to-3.0.jq")
        let state_file = ($tmp_dir | path join "attempts.txt")

        (($base_doc | to json --indent 2) + "\n") | save --force $spec_file
        ("# Upstream: https://api.example.test/old.yaml\n# Retrieved: 2026-01-01\n" + ($base_doc | to yaml)) | save --force $yaml_file
        ".\n" | save --force $jq_file
        "0" | save --force $state_file

        let mock_provider = {
            name: "mock"
            url: "https://api.example.test/openapi.json"
            format: "json"
            spec_path: $spec_file
            converted_path: ($tmp_dir | path join "mock-3.0.json")
            generated_path: ($tmp_dir | path join "generated.rs")
            jq_path: $jq_file
            rustdoc_allows: []
            required_paths: [ "/search" ]
        }
        let no_sleep = {|_delay| }

        # 1. Transient 503 + 429 recovers on attempt 3 -> unchanged.
        let flaky_fetch = {|_url, _ua, _max, _timeout|
            let n = ((open --raw $state_file | str trim | into int) + 1)
            ($n | into string) | save --force $state_file
            if $n == 1 {
                { kind: "http", status: 503, reason: "Service Unavailable", retry_after: null }
            } else if $n == 2 {
                { kind: "http", status: 429, reason: "Too Many Requests", retry_after: "0" }
            } else {
                { kind: "ok", status: 200, body: ($base_doc | to json) }
            }
        }
        let flaky = (
            openapi check-provider $mock_provider $cfg.settings
                --max-attempts 3
                --base-backoff 0.01
                --today "2026-12-05"
                --fetch-fn $flaky_fetch
                --sleep-fn $no_sleep
        )
        assert-eq $flaky.status "unchanged" "flaky recovers to unchanged"
        assert-eq $flaky.attempts 3 "flaky took 3 attempts"

        # 2. Persistent 503 -> outage (never breaking, vendored file untouched).
        let outage_fetch = {|_url, _ua, _max, _timeout|
            { kind: "http", status: 503, reason: "Service Unavailable", retry_after: null }
        }
        let outage = (
            openapi check-provider $mock_provider $cfg.settings
                --apply
                --max-attempts 2
                --base-backoff 0.01
                --today "2026-12-05"
                --fetch-fn $outage_fetch
                --sleep-fn $no_sleep
        )
        assert-eq $outage.status "outage" "persistent 503 is outage"
        assert-eq $outage.attempts 2 "outage exhausted attempts"

        # 3. Permanent HTTP 404 -> breaking on attempt 1 with no retry.
        let not_found_fetch = {|_url, _ua, _max, _timeout|
            { kind: "http", status: 404, reason: "Not Found", retry_after: null }
        }
        let not_found = (
            openapi check-provider $mock_provider $cfg.settings
                --max-attempts 3
                --today "2026-12-05"
                --fetch-fn $not_found_fetch
                --sleep-fn $no_sleep
        )
        assert-eq $not_found.status "breaking" "404 is breaking"
        assert-eq $not_found.attempts 1 "404 does not retry"

        # 4. Oversized payload -> breaking.
        let oversized_fetch = {|_url, _ua, max_bytes, _timeout|
            { kind: "permanent", error: $"response exceeded ($max_bytes) byte safety cap" }
        }
        let oversized = (
            openapi check-provider $mock_provider $cfg.settings
                --today "2026-12-05"
                --fetch-fn $oversized_fetch
                --sleep-fn $no_sleep
        )
        assert-eq $oversized.status "breaking" "oversized payload is breaking"

        # 5. Removed required path -> breaking naming the missing path.
        let removed_fetch = {|_url, _ua, _max, _timeout|
            { kind: "ok", status: 200, body: ($missing_path_doc | to json) }
        }
        let removed = (
            openapi check-provider $mock_provider $cfg.settings
                --apply
                --today "2026-12-05"
                --fetch-fn $removed_fetch
                --sleep-fn $no_sleep
        )
        assert-eq $removed.status "breaking" "removed required path is breaking"
        assert-true ($removed.details | any {|d| $d | str contains "/search" }) "details mention /search"

        # 6. Unresolved transitive $ref -> breaking naming NestedMeta.
        let broken_fetch = {|_url, _ua, _max, _timeout|
            { kind: "ok", status: 200, body: ($broken_ref_doc | to json) }
        }
        let broken = (
            openapi check-provider $mock_provider $cfg.settings
                --apply
                --today "2026-12-05"
                --fetch-fn $broken_fetch
                --sleep-fn $no_sleep
        )
        assert-eq $broken.status "breaking" "unresolved transitive $ref is breaking"
        assert-true ($broken.details | any {|d| $d | str contains "NestedMeta" }) "details mention NestedMeta"

        # 7. Additive drift updates vendored JSON when --apply is set.
        let additive_fetch = {|_url, _ua, _max, _timeout|
            { kind: "ok", status: 200, body: ($additive_doc | to json) }
        }
        let additive = (
            openapi check-provider $mock_provider $cfg.settings
                --apply
                --today "2026-12-05"
                --fetch-fn $additive_fetch
                --sleep-fn $no_sleep
        )
        assert-eq $additive.status "additive_drift" "additive drift detected"
        assert-eq (open --raw $spec_file | from json | get info.version) "1.1.0" "applied JSON updated on disk"

        # 8. YAML formatting replaces stale Upstream/Retrieved headers cleanly.
        let yaml_provider = ($mock_provider | upsert format "yaml" | upsert spec_path $yaml_file | upsert url "https://api.example.test/spec.yaml")
        let yaml_formatted = (openapi format-spec-for-write ("# Upstream: old\n# Retrieved: old\n" + ($additive_doc | to yaml)) $yaml_provider "2026-12-05")
        assert-true ($yaml_formatted | str starts-with "# Upstream: https://api.example.test/spec.yaml\n# Retrieved: 2026-12-05\n") "YAML header refreshed"

        # 9. Programmatic template rendering produces valid summary, PR, and issue bodies,
        #    and preserves literal `{{...}}` tokens inside substituted values without failing.
        let sample_report = {
            checked_at: "2026-12-05T12:00:00Z"
            counts: { unchanged: 1, additive_drift: 1, breaking: 1, outage: 0 }
            results: [
                { provider: "exa", status: "unchanged", attempts: 1, details: [] }
                { provider: "parallel", status: "additive_drift", attempts: 1, details: [ "spec content changed (info.version 1.0.0 -> 1.1.0)" ] }
                { provider: "mock", status: "breaking", attempts: 1, details: [ "required path removed: /search | extra {{upstream_token}} {{checked_at}}" ] }
            ]
        }
        let summary_md = (openapi render-summary-markdown $sample_report)
        assert-true ($summary_md | str contains "| `exa` | `unchanged` | 1 | up to date |") "summary table row rendered"
        assert-true ($summary_md | str contains 'required path removed: /search \| extra {{upstream_token}} {{checked_at}}') "pipe escaped and literal braces preserved verbatim"

        let pr_md = (openapi render-pr-markdown $sample_report $summary_md)
        assert-true ($pr_md | str contains "Refreshed pinned specs and regenerated Rust API clients for: parallel.") "PR template rendered"
        assert-true ($pr_md | str contains "## Verification") "PR template includes verification section"

        let issue_md = (openapi render-issue-markdown $summary_md $cfg.settings.issue_marker --run-url "https://github.example.test/run/1")
        assert-true ($issue_md | str starts-with $cfg.settings.issue_marker) "issue starts with dedup marker"
        assert-true ($issue_md | str contains "Workflow run: https://github.example.test/run/1") "issue includes run URL"

        # 10. Missing template placeholder in raw template still fails before substitution.
        let bad_tmpl = ($tmp_dir | path join "bad.md.tmpl")
        "Header {{known}} and {{missing_var}}" | save --force $bad_tmpl
        let failed_missing = (try {
            let _ = (openapi render-template $bad_tmpl { known: "ok" })
            false
        } catch {|err|
            ($err.msg | str contains "missing_var")
        })
        assert-true $failed_missing "raw template unresolved placeholder fails fast"
    } catch {|err|
        rm --recursive --force $tmp_dir
        error make $err
    }
    rm --recursive --force $tmp_dir
}

def main [] {
    let cfg = (openapi load-config)
    verify-vendored-specs $cfg
    test-retry-after
    test-curl-headers
    test-json-pointers
    test-checker-scenarios $cfg
    print "✔ upstream OpenAPI checker self-tests and vendored spec checks passed"
}
