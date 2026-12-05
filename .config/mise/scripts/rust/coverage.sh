#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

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
generated_paths_json="${RUST_COVERAGE_GENERATED_PATHS:-[]}"

has_generated_header() {
  local file="$1"
  local count=0
  local line
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      "// @generated"*) return 0 ;;
      "//"*) ;;
      *) return 1 ;;
    esac
    count=$((count + 1))
    if [ "$count" -ge 12 ]; then
      return 1
    fi
  done <"$file"
  return 1
}

collect_generated_header_paths() {
  local file
  if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    return 0
  fi
  while IFS= read -r -d '' file; do
    if [ -f "$file" ] && has_generated_header "$file"; then
      printf '%s\0' "$file"
    fi
  done < <(if git grep -z --untracked -l '^// @generated' -- '*.rs' 2>/dev/null; then :; fi)
}

build_ignore_regex() {
  local root pwd_dir
  root=$(pwd -P)
  pwd_dir=$(pwd)
  collect_generated_header_paths | jq -Rrs \
    -f "$script_dir/coverage-ignore.jq" \
    --argjson globs "$generated_paths_json" \
    --arg root "$root" \
    --arg pwd "$pwd_dir"
}

below_floor() {
  jq -ne --argjson p "$1" --argjson m "$2" '$p < $m' >/dev/null
}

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
  cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov nextest \
    --locked --workspace --all-features --no-report
else
  cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov test \
    --locked --workspace --all-features --tests --no-report
fi

if [ "$run_doctests" = "true" ]; then
  cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov \
    --locked --workspace --all-features --doctests --no-report
fi

ignore_args=()
ignore_regex=$(build_ignore_regex)
if [ "${#ignore_regex}" -gt 65536 ]; then
  printf '%s\n' \
    "coverage ignore regex exceeds 64 KiB; list generated directories in generated_paths" >&2
  exit 1
fi
if [ -n "$ignore_regex" ]; then
  ignore_args=(--ignore-filename-regex "$ignore_regex")
fi

cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov report \
  ${ignore_args[@]+"${ignore_args[@]}"} --lcov --output-path "$lcov_file"
cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov report \
  ${ignore_args[@]+"${ignore_args[@]}"} --json --summary-only --output-path "$summary_file"
cargo ${toolchain[@]+"${toolchain[@]}"} llvm-cov report \
  ${ignore_args[@]+"${ignore_args[@]}"} --summary-only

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
  git diff --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ \
    --relative -U0 "$diff_base" HEAD -- '*.rs' >"$diff_file"
  diff_report=$(awk -v root="$repo_root/" -f "$script_dir/coverage-diff.awk" \
    "$lcov_file" "$diff_file")
  read -r diff_cov diff_tot diff_pct <<<"$(printf '%s\n' "$diff_report" | head -n 1)"
  diff_uncovered=$(printf '%s\n' "$diff_report" | sed -n 's/^UNCOV //p')
fi

summary_md=$(awk \
  -v lp="$lines_pct" -v lc="$lines_cov" -v lt="$lines_tot" -v lm="$min_lines" \
  -v rp="$regions_pct" -v rc="$regions_cov" -v rt="$regions_tot" -v rm="$min_regions" \
  -v fp="$funcs_pct" -v fc="$funcs_cov" -v ft="$funcs_tot" \
  -v dc="$diff_checked" -v dcov="$diff_cov" -v dtot="$diff_tot" \
  -v dpct="$diff_pct" -v dm="$min_diff" \
  -f "$script_dir/coverage-summary.awk" </dev/null)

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

if [ "$min_lines" -gt 0 ] && below_floor "$lines_pct" "$min_lines"; then
  printf 'coverage failure: workspace lines %.2f%% is below minimum %s%%\n' \
    "$lines_pct" "$min_lines" >&2
  failed=1
fi

if [ "$min_regions" -gt 0 ] && below_floor "$regions_pct" "$min_regions"; then
  printf 'coverage failure: workspace regions %.2f%% is below minimum %s%%\n' \
    "$regions_pct" "$min_regions" >&2
  failed=1
fi

if [ "$diff_checked" = "true" ] && [ "$diff_tot" -gt 0 ] && [ "$min_diff" -gt 0 ] &&
  below_floor "$diff_pct" "$min_diff"; then
  printf 'coverage failure: PR changed lines %.2f%% (%d/%d) is below minimum %s%%\n' \
    "$diff_pct" "$diff_cov" "$diff_tot" "$min_diff" >&2
  if [ -n "$diff_uncovered" ]; then
    printf 'uncovered changed lines (up to 25):\n%s\n' "$diff_uncovered" >&2
  fi
  failed=1
fi

exit "$failed"
