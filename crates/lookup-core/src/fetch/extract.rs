//! Single-parse HTML extraction using `yolowhtml` (`ProcessWorkspace`): main
//! content Markdown, anti-bot/paywall `Barrier` classification, same-origin
//! `<link rel="alternate">` Markdown discovery, and embedded SPA JSON
//! (`__NEXT_DATA__`, `__NUXT_DATA__`, and JSON-LD) fallback extraction.

use std::cell::RefCell;
use std::collections::HashSet;

use serde_json::Value;
use url::Url;
use yolowhtml::yolowhtml_dom::Html;
use yolowhtml::{Options as YoloOptions, ProcessWorkspace, process_with_workspace_then};

/// Minimum character length for a JSON prose fragment to be harvested from SPA
/// hydration payloads (`__NEXT_DATA__` / `__NUXT_DATA__`).
const MIN_SPA_FRAGMENT_CHARS: usize = 40;

/// Maximum recursive traversal depth when scanning SPA hydration JSON trees.
const MAX_JSON_DEPTH: usize = 12;

/// Maximum characters emitted by SPA JSON fallback extraction.
const MAX_SPA_OUTPUT_CHARS: usize = 32_000;

thread_local! {
    static WORKSPACE: RefCell<ProcessWorkspace> = RefCell::new(ProcessWorkspace::default());
}

/// Anti-bot, captcha, login-wall, or WAF barrier classified during HTML
/// extraction.
#[derive(Clone, Debug, PartialEq)]
pub struct BarrierInfo {
    /// Vendor identifier (for example `cloudflare`, `datadome`, or `generic`).
    pub vendor: String,
    /// Barrier category (`challenge`, `captcha`, `login_wall`, `interstitial`,
    /// or `block`).
    pub kind: String,
    /// Matching rule identifier from `yolowhtml`.
    pub rule_id: String,
    /// Confidence score in `[0.0, 1.0]`.
    pub confidence: f32,
}

/// Complete single-parse analysis of one HTML response.
#[derive(Clone, Debug)]
pub struct HtmlInspection {
    /// Main-content Markdown produced by `yolowhtml`, if non-empty.
    pub markdown: Option<String>,
    /// Extracted page title, if present.
    pub title: Option<String>,
    /// Anti-bot / paywall / WAF barrier signal, if detected.
    pub barrier: Option<BarrierInfo>,
    /// Same-origin `<head> <link rel="alternate">` Markdown URLs.
    pub alternate_markdown_links: Vec<Url>,
    /// Fallback Markdown extracted from embedded SPA JSON (`__NEXT_DATA__`,
    /// `__NUXT_DATA__`, or JSON-LD), if substantive prose was found.
    pub spa_markdown: Option<String>,
}

/// Parses `html` once through a thread-local `yolowhtml::ProcessWorkspace` to
/// extract main-content Markdown, barrier signals, `<link rel="alternate">`
/// Markdown URLs, and embedded SPA JSON fallback prose.
#[must_use]
pub fn inspect_html(html: &str, final_url: &Url, status: u16) -> HtmlInspection {
    let opts = YoloOptions {
        base_url: Some(final_url.clone()),
        only_main_content: true,
        status: Some(status),
        detect_barrier: true,
        ..YoloOptions::default()
    };
    let (doc, (alternate_markdown_links, script_payloads)) = WORKSPACE.with(|cell| {
        let mut ws = cell.borrow_mut();
        process_with_workspace_then(html, &opts, &mut ws, |dom, _doc| {
            let alternates = extract_alternate_links_from_dom(dom, final_url);
            let scripts = extract_spa_scripts_from_dom(dom);
            (alternates, scripts)
        })
    });

    let markdown = non_empty_trimmed(&doc.markdown);
    let title = doc.metadata.title.as_deref().and_then(non_empty_trimmed);
    let barrier = doc.barrier.map(|b| BarrierInfo {
        vendor: b.vendor.to_owned(),
        kind: b.kind.as_str().to_owned(),
        rule_id: b.rule_id.to_owned(),
        confidence: b.confidence,
    });
    let spa_markdown =
        extract_spa_markdown(title.as_deref(), &doc.metadata.json_ld, &script_payloads);

    HtmlInspection {
        markdown,
        title,
        barrier,
        alternate_markdown_links,
        spa_markdown,
    }
}

/// Extracts candidate Markdown URLs from `<head> <link rel="alternate">` tags
/// whose `type` mentions `markdown` or whose `href` path ends in `.md`.
#[must_use]
pub fn find_alternate_markdown_links(html: &str, base_url: &Url) -> Vec<Url> {
    let dom = Html::parse(html);
    extract_alternate_links_from_dom(&dom, base_url)
}

fn extract_alternate_links_from_dom(dom: &Html<'_>, base_url: &Url) -> Vec<Url> {
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for node in dom.root().descendants() {
        let Some(el) = node.as_element() else {
            continue;
        };
        if !el.name().eq_ignore_ascii_case("link") {
            continue;
        }
        let in_head = node
            .ancestors()
            .filter_map(|ancestor| ancestor.as_element())
            .any(|ancestor| ancestor.name().eq_ignore_ascii_case("head"));
        if !in_head {
            continue;
        }
        let Some(rel) = el.attr("rel") else {
            continue;
        };
        let is_alternate = rel
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("alternate"));
        if !is_alternate {
            continue;
        }
        let Some(href) = el.attr("href") else {
            continue;
        };
        let type_matches = el
            .attr("type")
            .is_some_and(|mime| mime.to_ascii_lowercase().contains("markdown"));
        let Ok(resolved) = base_url.join(href.trim()) else {
            continue;
        };
        let href_matches = resolved.path().to_ascii_lowercase().ends_with(".md");
        if (type_matches || href_matches)
            && matches!(resolved.scheme(), "http" | "https")
            && resolved.origin() == base_url.origin()
            && seen.insert(resolved.clone())
        {
            links.push(resolved);
        }
    }
    links
}

fn extract_spa_scripts_from_dom(dom: &Html<'_>) -> Vec<String> {
    let mut payloads = Vec::new();
    for node in dom.root().descendants() {
        let Some(el) = node.as_element() else {
            continue;
        };
        if !el.name().eq_ignore_ascii_case("script") {
            continue;
        }
        let Some(id) = el.attr("id") else {
            continue;
        };
        if id != "__NEXT_DATA__" && id != "__NUXT_DATA__" {
            continue;
        }
        let text = node.text();
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            payloads.push(trimmed.to_owned());
        }
    }
    payloads
}

fn extract_spa_markdown(
    title: Option<&str>,
    json_ld: &[Value],
    script_payloads: &[String],
) -> Option<String> {
    let mut sections = Vec::new();
    let mut seen = HashSet::new();
    let mut char_budget = MAX_SPA_OUTPUT_CHARS;

    if let Some(heading) = title {
        let line = format!("# {heading}");
        char_budget = char_budget.saturating_sub(line.chars().count());
        seen.insert(heading.to_owned());
        sections.push(line);
    }

    for ld in json_ld {
        collect_json_ld_prose(ld, &mut sections, &mut seen, &mut char_budget, 0);
    }
    for raw in script_payloads {
        if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
            let root = parsed.pointer("/props/pageProps").unwrap_or(&parsed);
            collect_spa_prose(root, &mut sections, &mut seen, &mut char_budget, 0);
        }
    }

    let min_sections = usize::from(title.is_some()) + 1;
    if sections.len() < min_sections {
        return None;
    }
    let mut joined = String::new();
    for (idx, section) in sections.iter().enumerate() {
        if idx > 0 {
            joined.push('\n');
            joined.push('\n');
        }
        joined.push_str(section);
    }
    non_empty_trimmed(&joined)
}

fn collect_json_ld_prose(
    value: &Value,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    budget: &mut usize,
    depth: usize,
) {
    if depth >= MAX_JSON_DEPTH || *budget == 0 {
        return;
    }
    match value {
        Value::Object(map) => {
            for key in ["headline", "name", "description", "articleBody", "text"] {
                if let Some(Value::String(raw)) = map.get(key) {
                    push_prose_fragment(raw, out, seen, budget);
                }
            }
            if let Some(graph) = map.get("@graph") {
                collect_json_ld_prose(graph, out, seen, budget, depth + 1);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_json_ld_prose(item, out, seen, budget, depth + 1);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn collect_spa_prose(
    value: &Value,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    budget: &mut usize,
    depth: usize,
) {
    if depth >= MAX_JSON_DEPTH || *budget == 0 {
        return;
    }
    match value {
        Value::String(raw) => {
            if looks_like_prose(raw) {
                push_prose_fragment(raw, out, seen, budget);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_spa_prose(item, out, seen, budget, depth + 1);
            }
        }
        Value::Object(map) => {
            for (key, child) in map {
                if is_noise_json_key(key) {
                    continue;
                }
                collect_spa_prose(child, out, seen, budget, depth + 1);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn is_noise_json_key(key: &str) -> bool {
    matches!(
        key,
        "buildId"
            | "assetPrefix"
            | "runtimeConfig"
            | "scriptLoader"
            | "__N_SSG"
            | "__N_SSP"
            | "locale"
            | "locales"
            | "defaultLocale"
            | "isFallback"
            | "gssp"
            | "gip"
            | "appGip"
            | "image"
            | "images"
            | "url"
            | "href"
            | "src"
            | "slug"
            | "id"
            | "uuid"
            | "token"
            | "csrf"
    )
}

fn looks_like_prose(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.chars().count() < MIN_SPA_FRAGMENT_CHARS {
        return false;
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with('/')
        || trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.starts_with("data:")
    {
        return false;
    }
    let words = trimmed.split_whitespace().count();
    words >= 6
}

fn push_prose_fragment(
    raw: &str,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    budget: &mut usize,
) {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > *budget || !seen.insert(trimmed.to_owned()) {
        return;
    }
    *budget = budget.saturating_sub(len);
    out.push(trimmed.to_owned());
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
