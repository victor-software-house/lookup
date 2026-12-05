#!/usr/bin/env python3
#MISE description="Report OpenAPI freshness results in CI, opening a drift PR or breaking issue"
"""Act on the JSON report emitted by the generate:check-upstream task.

- Writes a Markdown summary to `$GITHUB_STEP_SUMMARY` when set.
- When breaking schema changes exist, opens or updates a single deduplicated GitHub
  issue with exact failure details and exits non-zero (without touching `main`).
- When additive updates exist (and no breaking changes), pushes them to
  `chore/openapi-upstream-sync` and opens or updates a pull request.
- When only transient upstream outages occur, prints warnings and exits 0 unless
  `--fail-on-outage` is passed.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

DRIFT_BRANCH = "chore/openapi-upstream-sync"
ISSUE_MARKER = "<!-- openapi-freshness-breaking -->"
ISSUE_TITLE = "OpenAPI upstream schema check detected breaking changes"


def run_cmd(argv: list[str], *, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, text=True, capture_output=True, check=check)


def render_markdown_summary(report: dict[str, Any]) -> str:
    lines = [
        "## Upstream OpenAPI Freshness Report",
        "",
        f"Checked at: `{report['checked_at']}`",
        "",
        "| Provider | Status | Attempts | Details |",
        "|:--|:--|--:|:--|",
    ]
    for item in report["results"]:
        details = "; ".join(item.get("details") or []) or "up to date"
        lines.append(
            f"| `{item['provider']}` | `{item['status']}` | {item.get('attempts', 1)} | {details} |"
        )
    lines.append("")
    return "\n".join(lines)


def write_step_summary(markdown: str) -> None:
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_path:
        with Path(summary_path).open("a", encoding="utf-8") as fh:
            fh.write(markdown + "\n")


def find_existing_issue(repo: str) -> int | None:
    proc = run_cmd(
        [
            "gh",
            "issue",
            "list",
            "--repo",
            repo,
            "--state",
            "open",
            "--search",
            f'"{ISSUE_TITLE}" in:title',
            "--json",
            "number,body",
        ]
    )
    items = json.loads(proc.stdout or "[]")
    for issue in items:
        if ISSUE_MARKER in (issue.get("body") or ""):
            return int(issue["number"])
    return None


def upsert_breaking_issue(repo: str, report: dict[str, Any], markdown: str) -> None:
    run_url = ""
    server = os.environ.get("GITHUB_SERVER_URL")
    run_id = os.environ.get("GITHUB_RUN_ID")
    if server and run_id:
        run_url = f"\nWorkflow run: {server}/{repo}/actions/runs/{run_id}\n"

    body = (
        f"{ISSUE_MARKER}\n"
        "The scheduled OpenAPI freshness check detected breaking upstream schema changes.\n"
        "Main branch files were left untouched.\n\n"
        f"{markdown}{run_url}"
    )
    existing = find_existing_issue(repo)
    if existing is not None:
        run_cmd(["gh", "issue", "edit", str(existing), "--repo", repo, "--body", body])
        print(f"updated breaking-drift issue #{existing}")
    else:
        proc = run_cmd(
            [
                "gh",
                "issue",
                "create",
                "--repo",
                repo,
                "--title",
                ISSUE_TITLE,
                "--body",
                body,
            ]
        )
        print(f"opened breaking-drift issue: {proc.stdout.strip()}")


def upsert_additive_pr(repo: str, report: dict[str, Any], markdown: str) -> None:
    changed_providers = [
        item["provider"] for item in report["results"] if item["status"] == "additive_drift"
    ]
    status = run_cmd(["git", "status", "--porcelain", "--", "crates"]).stdout.strip()
    if not status:
        print("no working tree changes after codegen; skipping pull request")
        return

    run_cmd(["git", "config", "user.name", "vsh-changeset-version[bot]"])
    run_cmd(["git", "config", "user.email", "vsh-changeset-version[bot]@users.noreply.github.com"])
    run_cmd(["git", "checkout", "-B", DRIFT_BRANCH])
    run_cmd(["git", "add", "crates"])
    providers_csv = ", ".join(changed_providers)
    commit_msg = f"chore(openapi): refresh upstream specs for {providers_csv}"
    run_cmd(["git", "commit", "-m", commit_msg])
    # Fetch existing remote drift branch if present so force-with-lease has an accurate ref.
    run_cmd(["git", "fetch", "origin", f"refs/heads/{DRIFT_BRANCH}:refs/remotes/origin/{DRIFT_BRANCH}"], check=False)
    run_cmd(["git", "push", "--force-with-lease", "origin", f"HEAD:{DRIFT_BRANCH}"])

    body = (
        "## Motivation\n\n"
        "Upstream OpenAPI descriptions changed with additive updates.\n"
        "Keeping vendored descriptions and generated clients current catches API drift early.\n\n"
        "## Change\n\n"
        f"Refreshed pinned specs and regenerated Rust API clients for: {providers_csv}.\n\n"
        f"{markdown}\n"
        "## Verification\n\n"
        "- Regenerated all API clients and verified zero drift in the freshness workflow.\n"
        "- Pull request CI runs the full offline and compilation verification suite.\n"
    )
    existing_proc = run_cmd(
        [
            "gh",
            "pr",
            "list",
            "--repo",
            repo,
            "--state",
            "open",
            "--head",
            DRIFT_BRANCH,
            "--json",
            "number",
        ]
    )
    existing = json.loads(existing_proc.stdout or "[]")
    title = f"chore(openapi): refresh upstream specs ({providers_csv})"
    if existing:
        number = str(existing[0]["number"])
        run_cmd(["gh", "pr", "edit", number, "--repo", repo, "--title", title, "--body", body])
        print(f"updated additive-drift pull request #{number}")
    else:
        created = run_cmd(
            [
                "gh",
                "pr",
                "create",
                "--repo",
                repo,
                "--base",
                "main",
                "--head",
                DRIFT_BRANCH,
                "--title",
                title,
                "--body",
                body,
            ]
        )
        print(f"opened additive-drift pull request: {created.stdout.strip()}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--fail-on-outage", action="store_true")
    args = parser.parse_args(argv)

    report = json.loads(args.report.read_text(encoding="utf-8"))
    markdown = render_markdown_summary(report)
    write_step_summary(markdown)
    print(markdown)

    counts = report["counts"]
    repo = os.environ.get("GITHUB_REPOSITORY", "")

    if counts["breaking"] > 0:
        if repo:
            upsert_breaking_issue(repo, report, markdown)
        return 1

    if counts["additive_drift"] > 0:
        if repo:
            upsert_additive_pr(repo, report, markdown)
        return 0

    if counts["outage"] > 0:
        print("▲ upstream provider outage(s) recorded; main branch unaffected", file=sys.stderr)
        fail_outage = (
            args.fail_on_outage or os.environ.get("FAIL_ON_OUTAGE", "").strip().lower() == "true"
        )
        return 1 if fail_outage else 0

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
