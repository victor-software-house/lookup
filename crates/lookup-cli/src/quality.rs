//! Quality gate for extracted web content (`docs/design/lookup.md`).

/// Minimum character count required for output to pass the quality gate or
/// qualify as a partial fallback.
pub const MIN_CONTENT_CHARS: usize = 100;

/// Maximum byte length below which JavaScript-required phrases mark content as
/// low quality.
const JS_GATE_MAX_BYTES: usize = 1024;

/// Minimum line count required before the short-line ratio rule applies.
const SHORT_LINE_RULE_MIN_LINES: usize = 10;

/// Character threshold below which a line counts as short.
const SHORT_LINE_MAX_CHARS: usize = 40;

const JS_PHRASES: &[&str] = &[
    "enable javascript",
    "javascript is required",
    "requires javascript",
    "please turn on javascript",
    "javascript must be enabled",
    "browser does not support javascript",
    "javascript is disabled",
];

/// Returns `true` when `content` has more than [`MIN_CONTENT_CHARS`]
/// non-whitespace-trimmed characters.
#[must_use]
pub fn has_minimum_length(content: &str) -> bool {
    content.trim().chars().count() > MIN_CONTENT_CHARS
}

/// Returns `true` when `content` passes the quality gate: longer than 100
/// characters and not classified as low quality.
#[must_use]
pub fn passes_quality_gate(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.chars().count() > MIN_CONTENT_CHARS && !is_low_quality(trimmed)
}

/// Returns `true` when `content` triggers either low-quality rule:
///
/// 1. Under 1 KiB and containing a phrase asking to enable JavaScript.
/// 2. More than 10 lines with strictly more than 70% of lines shorter than 40
///    characters.
#[must_use]
pub fn is_low_quality(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.len() < JS_GATE_MAX_BYTES {
        let lower = trimmed.to_ascii_lowercase();
        if JS_PHRASES.iter().any(|phrase| lower.contains(phrase)) {
            return true;
        }
    }

    let mut total_lines: usize = 0;
    let mut short_lines: usize = 0;
    for line in trimmed.lines() {
        total_lines += 1;
        if line.trim().chars().count() < SHORT_LINE_MAX_CHARS {
            short_lines += 1;
        }
    }
    total_lines > SHORT_LINE_RULE_MIN_LINES && short_lines * 10 > total_lines * 7
}
