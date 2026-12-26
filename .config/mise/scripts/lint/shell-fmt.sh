#!/usr/bin/env bash
# With files as arguments, it picks the shell scripts out of those.
# It takes file paths only, so an argument that starts with - is an error.
# shfmt reads its indent and options from .editorconfig, so this script passes
# none.
# With none, it takes every tracked file.
#
# A shell script is a regular file that ends in .sh or .bash, or starts with a
# sh or bash shebang. A deleted file or a link is skipped.
#
# The generated paths in the command below are skipped too, as git globs.
# -d prints the change and exits non-zero instead of rewriting the file.
set -euo pipefail
ws='[[:space:]]'
shebang="^#!${ws}*(/usr/bin/env${ws}+(-S${ws}+)?|/(usr/)?(local/)?bin/)(ba)?sh(${ws}|\$)"
generated_globs=(
  'target/*'
  'CHANGELOG.md'
  'crates/api-auth/src/support.rs'
  'crates/exa-api/src/generated.rs'
  'crates/exa-api/src/generated/*'
  'crates/perplexity-api/src/generated.rs'
  'crates/perplexity-api/src/generated/*'
  'crates/firecrawl-api/src/generated.rs'
  'crates/firecrawl-api/src/generated/*'
  'crates/typesafe-api/src/generated.rs'
  'crates/typesafe-api/src/generated/*'
  'crates/parallel-api/src/generated.rs'
  'crates/parallel-api/src/generated/*'
  'tests/fixtures/*'
  'crates/*/tests/fixtures/*'
)
# Reads names that each end in a zero byte, and prints the shell scripts.
# Only the first 128 characters of a file with another extension are read.
scripts() {
  while IFS= read -r -d '' file; do
    if [ ! -f "$file" ] || [ -L "$file" ]; then continue; fi
    skip=0
    for glob in "${generated_globs[@]}"; do
      # shellcheck disable=SC2053
      if [[ ${file#./} == $glob ]]; then
        skip=1
        break
      fi
    done
    if [ "$skip" -eq 1 ]; then continue; fi
    case $file in
      *.sh | *.bash) printf '%s\0' "$file" ;;
      *)
        first=
        { IFS= read -r -n 128 first; } 2>/dev/null <"$file" || true
        if [[ $first =~ $shebang ]]; then printf '%s\0' "$file"; fi
        ;;
    esac
  done
}
files=()
if [ "$#" -gt 0 ]; then
  for arg in "$@"; do
    case $arg in
      -*)
        echo "format:shell takes file paths; set shfmt options in .editorconfig" >&2
        exit 2
        ;;
    esac
  done
  while IFS= read -r -d '' file; do
    files+=("$file")
  done < <(printf '%s\0' "$@" | scripts)
else
  list=$(mktemp)
  trap 'rm -f "$list"' EXIT
  git ls-files -z -- \
    ':(exclude,glob)target/**' \
    ':(exclude,glob)CHANGELOG.md' \
    ':(exclude,glob)crates/api-auth/src/support.rs' \
    ':(exclude,glob)crates/exa-api/src/generated.rs' \
    ':(exclude,glob)crates/exa-api/src/generated/**' \
    ':(exclude,glob)crates/perplexity-api/src/generated.rs' \
    ':(exclude,glob)crates/perplexity-api/src/generated/**' \
    ':(exclude,glob)crates/firecrawl-api/src/generated.rs' \
    ':(exclude,glob)crates/firecrawl-api/src/generated/**' \
    ':(exclude,glob)crates/typesafe-api/src/generated.rs' \
    ':(exclude,glob)crates/typesafe-api/src/generated/**' \
    ':(exclude,glob)crates/parallel-api/src/generated.rs' \
    ':(exclude,glob)crates/parallel-api/src/generated/**' \
    ':(exclude,glob)tests/fixtures/**' \
    ':(exclude,glob)crates/*/tests/fixtures/**' >"$list"
  while IFS= read -r -d '' file; do
    files+=("$file")
  done < <(scripts <"$list")
fi
if [ "${#files[@]}" -gt 0 ]; then
  shfmt -d "${files[@]}"
fi
