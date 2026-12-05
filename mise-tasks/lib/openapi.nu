# Shared OpenAPI provider config, validation, conversion, and template rendering helpers.
# Imported by mise-tasks/generate/{_default,check,check-upstream}.nu and
# mise-tasks/check/upstream-specs.nu.

export const DEFAULT_CONFIG_PATH = ".config/openapi-providers.toml"
export const DEFAULT_SUMMARY_TEMPLATE = ".config/openapi-templates/summary.md.tmpl"
export const DEFAULT_PR_TEMPLATE = ".config/openapi-templates/pr.md.tmpl"
export const DEFAULT_ISSUE_TEMPLATE = ".config/openapi-templates/issue.md.tmpl"

# Load and validate `.config/openapi-providers.toml`.
export def load-config [path: string = $DEFAULT_CONFIG_PATH]: nothing -> record {
    if not ($path | path exists) {
        error make { msg: $"OpenAPI provider config not found: ($path)" }
    }
    let doc = (open --raw $path | from toml)
    let settings = ($doc | get --optional settings)
    if $settings == null or (($settings | describe --detailed | get type) != "record") {
        error make { msg: $"($path): missing [settings] table" }
    }
    for key in ["user_agent", "max_response_bytes", "transient_http_codes", "drift_branch", "issue_title", "issue_marker"] {
        if $key not-in ($settings | columns) {
            error make { msg: $"($path): [settings] missing required key ($key)" }
        }
    }

    for key in ["user_agent", "drift_branch", "issue_title", "issue_marker"] {
        let val = ($settings | get $key)
        if ($val | describe) != "string" or ($val | str trim | is-empty) {
            error make { msg: $"($path): [settings].($key) must be a non-empty string" }
        }
    }
    if ($settings.max_response_bytes | describe) != "int" or $settings.max_response_bytes <= 0 {
        error make { msg: $"($path): [settings].max_response_bytes must be a positive integer" }
    }

    let providers = ($doc | get --optional providers | default [])
    if ($providers | is-empty) {
        error make { msg: $"($path): must declare at least one [[providers]] entry" }
    }

    mut seen_names = []
    for p in $providers {
        for key in ["name", "url", "format", "spec_path", "converted_path", "generated_path", "jq_path", "rustdoc_allows", "required_paths"] {
            if $key not-in ($p | columns) {
                error make { msg: $"($path): provider entry missing required key ($key)" }
            }
        }
        if $p.name in $seen_names {
            error make { msg: $"($path): duplicate provider name ($p.name)" }
        }
        if $p.format not-in ["yaml", "json"] {
            error make { msg: $"($path): provider ($p.name) has unsupported format ($p.format)" }
        }
        if ($p.required_paths | is-empty) {
            error make { msg: $"($path): provider ($p.name) must declare at least one required path" }
        }
        $seen_names = ($seen_names | append $p.name)
    }

    { settings: $settings, providers: $providers }
}

# Parse an HTTP `Retry-After` header (delta seconds or HTTP date), clamped to `[0, cap_seconds]`.
export def parse-retry-after [
    header_value: any
    cap_seconds: float = 30.0
    --now: any = null
]: nothing -> any {
    if $header_value == null or ($header_value | describe) != "string" {
        return null
    }
    let raw = ($header_value | str trim)
    if ($raw | is-empty) {
        return null
    }
    if ($raw =~ '^\d+$') {
        let secs = ($raw | into float)
        return ([ $secs, $cap_seconds ] | math min)
    }
    let parsed = try { $raw | into datetime } catch { null }
    if $parsed == null {
        return null
    }
    let ref_now = if $now != null { $now } else { date now }
    let delta_secs = ((($parsed - $ref_now) | into int) / 1_000_000_000.0)
    let clamped_low = ([ 0.0, $delta_secs ] | math max)
    [ $clamped_low, $cap_seconds ] | math min
}

# Parse the final HTTP status line and lowercased headers from `curl --dump-header` output.
export def parse-curl-headers [raw_headers: string]: nothing -> record {
    mut status = 0
    mut reason = ""
    mut headers = {}

    for raw_line in ($raw_headers | lines) {
        let line = ($raw_line | str trim --right --char "\r")
        if ($line | is-empty) {
            continue
        }
        let status_match = ($line | parse --regex '^HTTP/\S+\s+(?P<code>\d{3})(?:\s+(?P<reason>.*))?$')
        if not ($status_match | is-empty) {
            $status = ($status_match.0.code | into int)
            $reason = ($status_match.0.reason | str trim)
            $headers = {}
            continue
        }
        let colon = ($line | str index-of ":")
        if $colon > 0 {
            let key = ($line | str substring 0..<$colon | str trim | str lowercase)
            let value = ($line | str substring ($colon + 1).. | str trim)
            $headers = ($headers | upsert $key $value)
        }
    }

    { status: $status, reason: $reason, headers: $headers }
}

# Perform one bounded HTTP GET with `curl`.
export def fetch-http-once [
    url: string
    user_agent: string
    max_bytes: int
    timeout_secs: float
]: nothing -> record {
    let tmp_dir = (^mktemp -d | str trim)
    let headers_file = ($tmp_dir | path join "headers.txt")
    let body_file = ($tmp_dir | path join "body.bin")

    let result = try {
        let curl_args = [
            "--silent"
            "--show-error"
            "--location"
            "--max-time" ($timeout_secs | into string)
            "--max-filesize" ($max_bytes | into string)
            "--user-agent" $user_agent
            "--dump-header" $headers_file
            "--output" $body_file
            $url
        ]
        let res = (do { ^curl ...$curl_args } | complete)

        if $res.exit_code == 63 {
            { kind: "permanent", error: $"response exceeded ($max_bytes) byte safety cap" }
        } else if $res.exit_code != 0 {
            let detail = ($res.stderr | str trim)
            let msg = if ($detail | is-empty) { $"curl exit ($res.exit_code)" } else { $detail }
            { kind: "network", error: $msg }
        } else {
            let parsed = if ($headers_file | path exists) {
                parse-curl-headers (open --raw $headers_file)
            } else {
                { status: 0, reason: "", headers: {} }
            }

            if $parsed.status >= 200 and $parsed.status < 300 {
                let size = if ($body_file | path exists) {
                    (ls --full-paths $body_file | get 0.size | into int)
                } else {
                    0
                }
                if $size > $max_bytes {
                    { kind: "permanent", error: $"response exceeded ($max_bytes) byte safety cap" }
                } else {
                    let raw_val = (open --raw $body_file)
                    let body = if ($raw_val | describe) == "string" {
                        $raw_val
                    } else {
                        $raw_val | decode utf-8
                    }
                    { kind: "ok", status: $parsed.status, body: $body }
                }
            } else if $parsed.status == 0 {
                { kind: "network", error: "missing HTTP status line from upstream" }
            } else {
                {
                    kind: "http"
                    status: $parsed.status
                    reason: $parsed.reason
                    retry_after: ($parsed.headers | get --optional "retry-after")
                }
            }
        }
    } catch {|err|
        { kind: "permanent", error: $err.msg }
    }

    rm --recursive --force $tmp_dir
    $result
}

# Fetch `url` with bounded exponential backoff on transient failures and `Retry-After` support.
export def fetch-with-retry [
    url: string
    settings: record
    --max-attempts: int = 4
    --base-backoff: float = 2.0
    --max-backoff: float = 30.0
    --timeout: float = 25.0
    --fetch-fn: any = null
    --sleep-fn: any = null
]: nothing -> record {
    if $max_attempts < 1 {
        error make { msg: "max-attempts must be at least 1" }
    }
    mut last_error = "unknown fetch failure"
    let transient_codes = $settings.transient_http_codes

    for attempt in 1..=$max_attempts {
        let resp = if $fetch_fn != null {
            do $fetch_fn $url $settings.user_agent $settings.max_response_bytes $timeout
        } else {
            fetch-http-once $url $settings.user_agent $settings.max_response_bytes $timeout
        }

        if $resp.kind == "ok" {
            return { ok: true, body: $resp.body, attempts: $attempt }
        }

        if $resp.kind == "permanent" {
            return { ok: false, transient: false, attempts: $attempt, error: $resp.error }
        }

        if $resp.kind == "http" {
            let reason_suffix = if (($resp.reason | default "" | str trim) | is-empty) {
                ""
            } else {
                $" ($resp.reason | str trim)"
            }
            let status_msg = $"HTTP ($resp.status)($reason_suffix)"
            if $resp.status in $transient_codes {
                $last_error = $status_msg
                if $attempt < $max_attempts {
                    let retry_after = (parse-retry-after ($resp | get --optional retry_after) $max_backoff)
                    let backoff = [ ($base_backoff * (2 ** ($attempt - 1))), $max_backoff ] | math min
                    let delay = if $retry_after != null { $retry_after } else { $backoff }
                    if $sleep_fn != null {
                        do $sleep_fn $delay
                    } else {
                        sleep ($delay * 1000 | math round | into int | into duration --unit ms)
                    }
                    continue
                }
                return {
                    ok: false
                    transient: true
                    attempts: $attempt
                    error: $"transient upstream error after ($attempt) attempts: ($last_error)"
                }
            }
            return { ok: false, transient: false, attempts: $attempt, error: $status_msg }
        }

        $last_error = ($resp | get --optional error | default "network error")
        if $attempt < $max_attempts {
            let delay = [ ($base_backoff * (2 ** ($attempt - 1))), $max_backoff ] | math min
            if $sleep_fn != null {
                do $sleep_fn $delay
            } else {
                sleep ($delay * 1000 | math round | into int | into duration --unit ms)
            }
            continue
        }
        return {
            ok: false
            transient: true
            attempts: $attempt
            error: $"network outage after ($attempt) attempts: ($last_error)"
        }
    }

    { ok: false, transient: true, attempts: $max_attempts, error: $last_error }
}

# Parse YAML or JSON OpenAPI text into a Nushell record.
export def decode-spec-text [raw: string, fmt: string]: nothing -> record {
    let parsed = try {
        if $fmt == "json" {
            $raw | from json
        } else if $fmt == "yaml" {
            $raw | from yaml
        } else {
            return { ok: false, error: $"unsupported spec format: ($fmt)" }
        }
    } catch {|err|
        return { ok: false, error: $err.msg }
    }

    if ($parsed | describe --detailed | get type) != "record" {
        return { ok: false, error: "OpenAPI root document must be a JSON/YAML object" }
    }

    { ok: true, doc: $parsed }
}

# Decode RFC 6901 JSON Pointer escapes (`~1` before `~0`).
export def unescape-json-pointer [token: string]: nothing -> string {
    $token | str replace --all "~1" "/" | str replace --all "~0" "~"
}

# Resolve an internal `#/...` JSON Pointer against a parsed document record.
export def resolve-internal-pointer [doc: record, ref: string]: nothing -> record {
    if $ref == "#" {
        return { found: true, value: $doc }
    }
    if not ($ref | str starts-with "#/") {
        return { found: false, value: null }
    }

    mut current: any = $doc
    let tokens = ($ref | str substring 2.. | split row "/")
    for raw_token in $tokens {
        let token = (unescape-json-pointer $raw_token)
        let kind = ($current | describe --detailed | get type)
        if $kind == "record" {
            if $token in ($current | columns) {
                $current = ($current | get $token)
            } else {
                return { found: false, value: null }
            }
        } else if $kind == "list" {
            if ($token == "0") or ($token =~ '^[1-9]\d*$') {
                let idx = ($token | into int)
                if $idx >= 0 and $idx < ($current | length) {
                    $current = ($current | get $idx)
                } else {
                    return { found: false, value: null }
                }
            } else {
                return { found: false, value: null }
            }
        } else {
            return { found: false, value: null }
        }
    }

    { found: true, value: $current }
}

def collect-refs-raw [node: any]: nothing -> list<string> {
    let kind = ($node | describe --detailed | get type)
    if $kind == "record" {
        let cols = ($node | columns)
        let self_ref = if "$ref" in $cols {
            let value = ($node | get "$ref")
            if ($value | describe) == "string" { [ $value ] } else { [] }
        } else {
            []
        }
        let child_refs = ($node | values | each {|v| collect-refs-raw $v } | flatten)
        $self_ref | append $child_refs
    } else if $kind == "list" {
        $node | each {|item| collect-refs-raw $item } | flatten
    } else {
        []
    }
}

# Collect all `$ref` string values inside a parsed JSON/YAML value.
export def collect-refs [node: any]: nothing -> list<string> {
    collect-refs-raw $node | uniq
}

# Return breaking validation issues for an OpenAPI document.
export def validate-openapi-document [
    doc: record
    required_paths: list<string>
]: nothing -> list<string> {
    mut issues = []

    let openapi_ver = ($doc | get --optional openapi)
    if $openapi_ver == null or ($openapi_ver | describe) != "string" or ($openapi_ver | str trim | is-empty) {
        $issues = ($issues | append "missing or empty top-level `openapi` version string")
    }

    let paths = ($doc | get --optional paths)
    if $paths == null or (($paths | describe --detailed | get type) != "record") {
        $issues = ($issues | append "missing top-level `paths` object")
        return $issues
    }

    let path_keys = ($paths | columns)
    for req_path in $required_paths {
        if $req_path not-in $path_keys {
            $issues = ($issues | append $"required path removed: ($req_path)")
        }
    }

    mut seen = {}
    mut todo = []
    for req_path in $required_paths {
        if $req_path in $path_keys {
            let found = (collect-refs ($paths | get $req_path) | sort)
            for ref in $found {
                if ($ref | str starts-with "#") and ($ref not-in ($seen | columns)) {
                    $seen = ($seen | insert $ref true)
                    $todo = ($todo | append $ref)
                }
            }
        }
    }

    mut broken_refs = []
    while not ($todo | is-empty) {
        let ref = ($todo | last)
        $todo = ($todo | drop 1)
        let resolved = (resolve-internal-pointer $doc $ref)
        if not $resolved.found {
            $broken_refs = ($broken_refs | append $ref)
            continue
        }
        let nested = (collect-refs $resolved.value | sort)
        for child in $nested {
            if ($child | str starts-with "#") and ($child not-in ($seen | columns)) {
                $seen = ($seen | insert $child true)
                $todo = ($todo | append $child)
            }
        }
    }

    for ref in ($broken_refs | sort | uniq) {
        $issues = ($issues | append $"unresolved $ref: ($ref)")
    }

    $issues
}

# Run a provider's `to-3.0.jq` conversion against a parsed document record.
export def run-jq-conversion [doc: record, jq_path: string]: nothing -> record {
    let payload = ($doc | to json --raw)
    let res = ($payload | ^jq -f $jq_path | complete)
    if $res.exit_code != 0 {
        let detail = ($res.stderr | str trim)
        return { ok: false, error: $"($jq_path) failed: ($detail)" }
    }
    let converted = try {
        $res.stdout | from json
    } catch {|err|
        return { ok: false, error: $"($jq_path) emitted invalid JSON: ($err.msg)" }
    }
    if ($converted | describe --detailed | get type) != "record" {
        return { ok: false, error: $"($jq_path) did not emit a JSON object" }
    }
    { ok: true, doc: $converted }
}

# Convert one provider's vendored OpenAPI spec on disk to OpenAPI 3.0 JSON at `out_path`.
export def convert-spec-file [provider: record, out_path: string]: nothing -> nothing {
    let raw_json = if $provider.format == "yaml" {
        open --raw $provider.spec_path | from yaml | to json --raw
    } else {
        open --raw $provider.spec_path
    }
    let res = ($raw_json | ^jq --indent 2 -f $provider.jq_path | complete)
    if $res.exit_code != 0 {
        error make { msg: $"($provider.jq_path) failed on ($provider.spec_path): ($res.stderr | str trim)" }
    }
    let parent = ($out_path | path dirname)
    if not ($parent | is-empty) {
        mkdir $parent
    }
    $res.stdout | save --force $out_path
}

# Format fetched upstream bytes for committing to `provider.spec_path`.
export def format-spec-for-write [raw: string, provider: record, today: string]: nothing -> string {
    if $provider.format == "yaml" {
        mut body_lines = ($raw | lines)
        while (not ($body_lines | is-empty)) and (
            ($body_lines.0 | str starts-with "# Upstream:")
            or ($body_lines.0 | str starts-with "# Retrieved:")
        ) {
            $body_lines = ($body_lines | skip 1)
        }
        let header = $"# Upstream: ($provider.url)\n# Retrieved: ($today)\n"
        let body = (($body_lines | str join "\n" | str trim --right --char "\n") + "\n")
        $"($header)($body)"
    } else {
        let res = ($raw | ^jq --indent 2 . | complete)
        if $res.exit_code != 0 {
            error make { msg: $"jq failed to format JSON for ($provider.name): ($res.stderr | str trim)" }
        }
        $res.stdout
    }
}

# Fetch, validate, and classify one provider OpenAPI spec.
export def check-provider [
    provider: record
    settings: record
    --apply
    --max-attempts: int = 4
    --base-backoff: float = 2.0
    --max-backoff: float = 30.0
    --timeout: float = 25.0
    --today: any = null
    --fetch-fn: any = null
    --sleep-fn: any = null
]: nothing -> record {
    let fetch = (
        fetch-with-retry $provider.url $settings
            --max-attempts $max_attempts
            --base-backoff $base_backoff
            --max-backoff $max_backoff
            --timeout $timeout
            --fetch-fn $fetch_fn
            --sleep-fn $sleep_fn
    )

    if not $fetch.ok {
        return {
            provider: $provider.name
            url: $provider.url
            spec_path: $provider.spec_path
            status: (if $fetch.transient { "outage" } else { "breaking" })
            attempts: $fetch.attempts
            details: [ $fetch.error ]
        }
    }

    let decoded = (decode-spec-text $fetch.body $provider.format)
    if not $decoded.ok {
        return {
            provider: $provider.name
            url: $provider.url
            spec_path: $provider.spec_path
            status: "breaking"
            attempts: $fetch.attempts
            details: [ $"failed to parse upstream OpenAPI spec: ($decoded.error)" ]
        }
    }
    let upstream_doc = $decoded.doc

    let issues = (validate-openapi-document $upstream_doc $provider.required_paths)
    if not ($issues | is-empty) {
        return {
            provider: $provider.name
            url: $provider.url
            spec_path: $provider.spec_path
            status: "breaking"
            attempts: $fetch.attempts
            details: $issues
        }
    }

    let converted = (run-jq-conversion $upstream_doc $provider.jq_path)
    if not $converted.ok {
        return {
            provider: $provider.name
            url: $provider.url
            spec_path: $provider.spec_path
            status: "breaking"
            attempts: $fetch.attempts
            details: [ $converted.error ]
        }
    }

    let converted_issues = (validate-openapi-document $converted.doc $provider.required_paths)
    if not ($converted_issues | is-empty) {
        return {
            provider: $provider.name
            url: $provider.url
            spec_path: $provider.spec_path
            status: "breaking"
            attempts: $fetch.attempts
            details: ($converted_issues | each {|item| $"post-conversion: ($item)" })
        }
    }

    let vendored_decoded = (decode-spec-text (open --raw $provider.spec_path) $provider.format)
    if not $vendored_decoded.ok {
        error make { msg: $"failed to parse vendored spec ($provider.spec_path): ($vendored_decoded.error)" }
    }
    let vendored_doc = $vendored_decoded.doc

    if $upstream_doc == $vendored_doc {
        return {
            provider: $provider.name
            url: $provider.url
            spec_path: $provider.spec_path
            status: "unchanged"
            attempts: $fetch.attempts
            details: []
        }
    }

    let upstream_version = ($upstream_doc | get --optional info.version | default "unknown" | into string)
    let vendored_version = ($vendored_doc | get --optional info.version | default "unknown" | into string)
    let effective_today = if $today != null {
        $today
    } else {
        date now | date to-timezone utc | format date "%Y-%m-%d"
    }

    if $apply {
        let formatted = (format-spec-for-write $fetch.body $provider $effective_today)
        $formatted | save --force $provider.spec_path
    }

    {
        provider: $provider.name
        url: $provider.url
        spec_path: $provider.spec_path
        status: "additive_drift"
        attempts: $fetch.attempts
        applied: $apply
        vendored_version: $vendored_version
        upstream_version: $upstream_version
        details: [ ("spec content changed (info.version " + $vendored_version + " -> " + $upstream_version + ")") ]
    }
}

# Render a `{{placeholder}}` template file in a single pass with strict pre-substitution validation.
export def render-template [template_path: string, vars: record]: nothing -> string {
    if not ($template_path | path exists) {
        error make { msg: $"template file not found: ($template_path)" }
    }
    let raw = (open --raw $template_path)
    let var_keys = ($vars | columns)
    # Single-pass scan over `{{`-delimited chunks so multiple placeholders on one line
    # are all validated and literal `{{...}}` tokens inside substituted values are preserved verbatim.
    let chunks = ($raw | split row "{{")
    mut missing = []
    mut parts = []
    for item in ($chunks | enumerate) {
        if $item.index == 0 {
            $parts = ($parts | append $item.item)
        } else {
            let parsed = ($item.item | parse --regex '^(?P<name>[A-Za-z0-9_]+)\}\}(?P<rest>(?s).*)$')
            if ($parsed | is-empty) {
                $parts = ($parts | append ("{{" + $item.item))
            } else {
                let name = ($parsed | first | get name)
                let rest = ($parsed | first | get rest)
                if ($name in $var_keys) {
                    $parts = ($parts | append (($vars | get $name | into string) + $rest))
                } else {
                    $missing = ($missing | append $name)
                }
            }
        }
    }
    if not ($missing | is-empty) {
        let names = ($missing | uniq | str join ", ")
        error make { msg: $"unresolved template placeholders in ($template_path): ($names)" }
    }
    $parts | str join ""
}

def escape-md-cell [text: string]: nothing -> string {
    # Nushell's `to md` escapes `|` automatically; flatten line breaks so each row stays one line.
    $text
    | str replace --all "\r\n" " "
    | str replace --all "\n" " "
}

# Render the provider freshness summary Markdown using Nushell's native `to md` table renderer.
export def render-summary-markdown [
    report: record
    template_path: string = $DEFAULT_SUMMARY_TEMPLATE
]: nothing -> string {
    let table_md = (
        $report.results
        | each {|item|
            let details = if (($item.details | default []) | is-empty) {
                "up to date"
            } else {
                $item.details | str join "; "
            }
            {
                Provider: $"`($item.provider)`"
                Status: $"`($item.status)`"
                Attempts: ($item | get --optional attempts | default 1)
                Details: (escape-md-cell $details)
            }
        }
        | to md
    )
    render-template $template_path {
        checked_at: $report.checked_at
        table: $table_md
    }
}

# Render the additive drift pull request body from its Markdown template.
export def render-pr-markdown [
    report: record
    summary_md: string
    template_path: string = $DEFAULT_PR_TEMPLATE
]: nothing -> string {
    let changed = (
        $report.results
        | where status == "additive_drift"
        | get provider
        | str join ", "
    )
    render-template $template_path {
        changed_providers: $changed
        summary: ($summary_md | str trim --right)
    }
}

# Render the breaking drift issue body from its Markdown template.
export def render-issue-markdown [
    summary_md: string
    issue_marker: string
    --run-url: string = ""
    template_path: string = $DEFAULT_ISSUE_TEMPLATE
]: nothing -> string {
    let run_url_line = if ($run_url | is-empty) {
        ""
    } else {
        $"\n\nWorkflow run: ($run_url)"
    }
    render-template $template_path {
        issue_marker: $issue_marker
        summary: ($summary_md | str trim --right)
        run_url_line: $run_url_line
    }
}

# Append single-line key/value outputs to `$GITHUB_OUTPUT` when set.
export def write-github-outputs [report: record, settings: record]: nothing -> nothing {
    let output_path = ($env.GITHUB_OUTPUT? | default "")
    if ($output_path | is-empty) {
        return
    }
    let counts = $report.counts
    let changed = (
        $report.results
        | where status == "additive_drift"
        | get provider
        | str join ", "
    )
    let pairs = [
        [ "has_additive", (if $counts.additive_drift > 0 { "true" } else { "false" }) ]
        [ "has_breaking", (if $counts.breaking > 0 { "true" } else { "false" }) ]
        [ "has_outage", (if $counts.outage > 0 { "true" } else { "false" }) ]
        [ "changed_providers", $changed ]
        [ "drift_branch", $settings.drift_branch ]
        [ "commit_message", ("chore(openapi): refresh upstream specs for " + $changed) ]
        [ "pr_title", ("chore(openapi): refresh upstream specs (" + $changed + ")") ]
        [ "issue_title", $settings.issue_title ]
        [ "issue_marker", $settings.issue_marker ]
    ]
    let lines = ($pairs | each {|pair|
        let clean = ($pair.1 | into string | str replace --all "\r" "" | str replace --all "\n" " ")
        $"($pair.0)=($clean)"
    } | str join "\n")
    $"($lines)\n" | save --append $output_path
}
