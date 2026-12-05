#!/usr/bin/env bash
set -euo pipefail

if ! command -v cargo-llvm-cov >/dev/null 2>&1; then
  printf '%s\n' \
    "cargo-llvm-cov is not on PATH; run with MISE_ENV=dev,coverage (or ci,coverage in CI)" >&2
  exit 1
fi

min_lines="${RUST_COVERAGE_MIN_LINES:-80}"
min_regions="${RUST_COVERAGE_MIN_REGIONS:-75}"
min_diff="${RUST_COVERAGE_MIN_DIFF:-85}"
run_doctests="${RUST_COVERAGE_DOCTESTS:-false}"
diff_base="${COVERAGE_DIFF_BASE:-}"

out_dir="target/llvm-cov"
mkdir -p "$out_dir"
lcov_file="$out_dir/lcov.info"
summary_file="$out_dir/summary.json"

toolchain=()
if [ "$run_doctests" = "true" ]; then
  toolchain=("+${RUST_NIGHTLY:?RUST_NIGHTLY must be set when RUST_COVERAGE_DOCTESTS=true}")
fi

cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov clean --workspace

if command -v cargo-nextest >/dev/null 2>&1; then
  cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov nextest --locked --workspace --all-features --no-report
else
  cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov test --locked --workspace --all-features --tests --no-report
fi

if [ "$run_doctests" = "true" ]; then
  cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov --locked --workspace --all-features --doctests --no-report
fi

cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov report --lcov --output-path "$lcov_file"
cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov report --json --summary-only --output-path "$summary_file"
cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov report --summary-only

read -r lines_pct lines_cov lines_tot < <(
  jq -r '.data[0].totals.lines | "\(.percent) \(.covered) \(.count)"' "$summary_file"
)
read -r regions_pct regions_cov regions_tot < <(
  jq -r '.data[0].totals.regions | "\(.percent) \(.covered) \(.count)"' "$summary_file"
)
read -r funcs_pct funcs_cov funcs_tot < <(
  jq -r '.data[0].totals.functions | "\(.percent) \(.covered) \(.count)"' "$summary_file"
)

diff_checked=false
diff_cov=0
diff_tot=0
diff_pct="100.00"
diff_uncovered=""

if [ -n "$diff_base" ] &&
  git rev-parse --verify --quiet "${diff_base}^{commit}" >/dev/null 2>&1; then
  diff_checked=true
  repo_root=$(pwd -P)
  diff_file="$out_dir/pr.diff"
  git diff --relative -U0 "$diff_base" HEAD -- '*.rs' >"$diff_file"
  diff_report=$(awk -v root="$repo_root/" '
    FNR == NR {
      if (substr($0, 1, 3) == "SF:") {
        sf = substr($0, 4)
        if (index(sf, root) == 1) {
          sf = substr(sf, length(root) + 1)
        }
      } else if (substr($0, 1, 3) == "DA:") {
        split(substr($0, 4), a, ",")
        key = sf ":" a[1]
        exec_line[key] = 1
        hits[key] = a[2] + 0
      }
      next
    }
    /^\+\+\+ b\// {
      cur = substr($0, 7)
      next
    }
    /^@@ / {
      if (match($0, /\+[0-9]+(,[0-9]+)?/)) {
        spec = substr($0, RSTART + 1, RLENGTH - 1)
        n = split(spec, p, ",")
        start = p[1] + 0
        count = (n == 2) ? (p[2] + 0) : 1
        for (i = 0; i < count; i++) {
          ln = start + i
          key = cur ":" ln
          if (key in exec_line) {
            tot++
            if (hits[key] > 0) {
              cov++
            } else if (uncov_n < 25) {
              uncov[uncov_n++] = key
            }
          }
        }
      }
    }
    END {
      pct = (tot > 0) ? (cov * 100.0 / tot) : 100.0
      printf "%d %d %.2f\n", cov + 0, tot + 0, pct
      for (i = 0; i < uncov_n; i++) {
        printf "UNCOV %s\n", uncov[i]
      }
    }
  ' "$lcov_file" "$diff_file")
  read -r diff_cov diff_tot diff_pct <<<"$(printf '%s\n' "$diff_report" | head -n 1)"
  diff_uncovered=$(printf '%s\n' "$diff_report" | sed -n 's/^UNCOV //p')
fi

summary_md=$(awk \
  -v lp="$lines_pct" -v lc="$lines_cov" -v lt="$lines_tot" -v lm="$min_lines" \
  -v rp="$regions_pct" -v rc="$regions_cov" -v rt="$regions_tot" -v rm="$min_regions" \
  -v fp="$funcs_pct" -v fc="$funcs_cov" -v ft="$funcs_tot" \
  -v dc="$diff_checked" -v dcov="$diff_cov" -v dtot="$diff_tot" \
  -v dpct="$diff_pct" -v dm="$min_diff" 'BEGIN {
    lfloor = (lm > 0 ? lm "%" : "off")
    rfloor = (rm > 0 ? rm "%" : "off")
    dfloor = (dm > 0 ? dm "%" : "off")
    print "### Rust Coverage Summary"
    print ""
    print "| Metric | Covered | Total | Coverage | Floor |"
    print "|:--|--:|--:|--:|--:|"
    printf "| Workspace lines | %d | %d | %.2f%% | %s |\n", lc, lt, lp, lfloor
    printf "| Workspace regions | %d | %d | %.2f%% | %s |\n", rc, rt, rp, rfloor
    printf "| Workspace functions | %d | %d | %.2f%% | info |\n", fc, ft, fp
    if (dc == "true") {
      if (dtot > 0) {
        printf "| PR changed lines | %d | %d | %.2f%% | %s |\n", dcov, dtot, dpct, dfloor
      } else {
        printf "| PR changed lines | 0 | 0 | n/a | %s |\n", dfloor
      }
    }
  }')

printf '\n%s\n' "$summary_md"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    printf '%s\n' "$summary_md"
    if [ -n "$diff_uncovered" ]; then
      printf '\n<details><summary>Uncovered changed lines (up to 25)</summary>\n\n'
      printf '~~~\n%s\n~~~\n</details>\n' "$diff_uncovered"
    fi
  } >>"$GITHUB_STEP_SUMMARY"
fi

failed=0

if [ "$min_lines" -gt 0 ] &&
  awk -v p="$lines_pct" -v m="$min_lines" 'BEGIN { exit !(p < m) }'; then
  printf 'coverage failure: workspace lines %.2f%% is below minimum %s%%\n' \
    "$lines_pct" "$min_lines" >&2
  failed=1
fi

if [ "$min_regions" -gt 0 ] &&
  awk -v p="$regions_pct" -v m="$min_regions" 'BEGIN { exit !(p < m) }'; then
  printf 'coverage failure: workspace regions %.2f%% is below minimum %s%%\n' \
    "$regions_pct" "$min_regions" >&2
  failed=1
fi

if [ "$diff_checked" = "true" ] && [ "$diff_tot" -gt 0 ] && [ "$min_diff" -gt 0 ] &&
  awk -v p="$diff_pct" -v m="$min_diff" 'BEGIN { exit !(p < m) }'; then
  printf 'coverage failure: PR changed lines %.2f%% (%d/%d) is below minimum %s%%\n' \
    "$diff_pct" "$diff_cov" "$diff_tot" "$min_diff" >&2
  if [ -n "$diff_uncovered" ]; then
    printf 'uncovered changed lines (up to 25):\n%s\n' "$diff_uncovered" >&2
  fi
  failed=1
fi

exit "$failed"
