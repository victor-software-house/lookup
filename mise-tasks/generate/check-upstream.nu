#!/usr/bin/env nu
#MISE description="Check pinned upstream OpenAPI specs with outage-resilient retry and drift classification"
#USAGE flag "--apply" help="Write validated additive upstream spec updates to the vendored files"
#USAGE flag "--report <path>" help="Write machine-readable JSON report to this path"
#USAGE flag "--summary-out <path>" help="Write rendered Markdown freshness summary to this path"
#USAGE flag "--pr-body-out <path>" help="Write rendered Markdown pull request body to this path"
#USAGE flag "--issue-body-out <path>" help="Write rendered Markdown breaking issue body to this path"
#USAGE flag "--provider <names>" help="Limit check to one or more comma-separated provider names"
#USAGE flag "--max-attempts <n>" default="4" help="Maximum fetch attempts per provider"
#USAGE flag "--base-backoff <secs>" default="2.0" help="Initial exponential backoff delay in seconds"
#USAGE flag "--max-backoff <secs>" default="30.0" help="Maximum backoff or Retry-After cap in seconds"
#USAGE flag "--timeout <secs>" default="25.0" help="Per-request HTTP timeout in seconds"
#USAGE flag "--fail-on-breaking" help="Exit non-zero immediately when breaking drift is detected"

use mise-tasks/lib/openapi.nu

def write-file [path: string, content: string]: nothing -> nothing {
    let parent = ($path | path dirname)
    if not ($parent | is-empty) {
        mkdir $parent
    }
    $content | save --force $path
}

def main [
    --apply
    --report: string
    --summary-out: string
    --pr-body-out: string
    --issue-body-out: string
    --provider: string
    --max-attempts: int = 4
    --base-backoff: float = 2.0
    --max-backoff: float = 30.0
    --timeout: float = 25.0
    --fail-on-breaking
] {
    let cfg = (openapi load-config)
    let all_providers = $cfg.providers
    let selected = if $provider == null or ($provider | str trim | is-empty) {
        $all_providers
    } else {
        let wanted = ($provider | split row "," | each {|s| $s | str trim } | where {|s| not ($s | is-empty) } | uniq)
        let known = ($all_providers | get name)
        let unknown = ($wanted | where {|name| $name not-in $known } | sort)
        if not ($unknown | is-empty) {
            print --stderr $"unknown provider\(s\): ($unknown | str join ', ')"
            exit 2
        }
        $all_providers | where {|p| $p.name in $wanted }
    }

    let today = (date now | date to-timezone utc | format date "%Y-%m-%d")
    mut results = []
    for spec in $selected {
        let entry = (
            openapi check-provider $spec $cfg.settings
                --apply=$apply
                --max-attempts $max_attempts
                --base-backoff $base_backoff
                --max-backoff $max_backoff
                --timeout $timeout
                --today $today
        )
        $results = ($results | append $entry)
    }

    let counts = {
        unchanged: ($results | where status == "unchanged" | length)
        additive_drift: ($results | where status == "additive_drift" | length)
        breaking: ($results | where status == "breaking" | length)
        outage: ($results | where status == "outage" | length)
    }
    let summary_report = {
        checked_at: (date now | date to-timezone utc | format date "%Y-%m-%dT%H:%M:%SZ")
        counts: $counts
        results: $results
    }

    if $report != null {
        write-file $report (($summary_report | to json --indent 2) + "\n")
    }

    let summary_md = (openapi render-summary-markdown $summary_report)
    if $summary_out != null {
        write-file $summary_out $summary_md
    }

    let step_summary = ($env.GITHUB_STEP_SUMMARY? | default "")
    if not ($step_summary | is-empty) {
        $"($summary_md)\n" | save --append $step_summary
    }

    if $pr_body_out != null and $counts.additive_drift > 0 {
        let pr_md = (openapi render-pr-markdown $summary_report $summary_md)
        write-file $pr_body_out $pr_md
    }

    if $issue_body_out != null and $counts.breaking > 0 {
        let server = ($env.GITHUB_SERVER_URL? | default "")
        let repo = ($env.GITHUB_REPOSITORY? | default "")
        let run_id = ($env.GITHUB_RUN_ID? | default "")
        let run_url = if (not ($server | is-empty)) and (not ($repo | is-empty)) and (not ($run_id | is-empty)) {
            $"($server)/($repo)/actions/runs/($run_id)"
        } else {
            ""
        }
        let issue_md = (
            openapi render-issue-markdown $summary_md $cfg.settings.issue_marker --run-url $run_url
        )
        write-file $issue_body_out $issue_md
    }

    openapi write-github-outputs $summary_report $cfg.settings

    for entry in $results {
        let marker = match $entry.status {
            "unchanged" => "✔"
            "additive_drift" => "→"
            "outage" => "▲"
            "breaking" => "✘"
            _ => "?"
        }
        let detail = if ($entry.details | is-empty) {
            ""
        } else {
            " (" + ($entry.details | str join "; ") + ")"
        }
        print $"($marker) ($entry.provider): ($entry.status)($detail)"
    }

    if $fail_on_breaking and $counts.breaking > 0 {
        exit 1
    }
}
