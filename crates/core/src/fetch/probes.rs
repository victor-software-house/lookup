//! Concurrent Markdown and `llms*.txt` discovery probes for steps 4, 5, and 7
//! of the free fetch pipeline, with deterministic priority ordering and
//! definitive-miss recording into [`HostCapabilityCache`].

use std::{
    collections::HashSet,
    mem,
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::Client;
use tokio::task::JoinSet;
use url::Url;

use super::{FetchOptions, FetchResult, record_fallback, result_from_probe_payload};
use crate::{
    http::{HttpError, HttpOutcome, HttpRequestOptions, MediaClass, get_text_with},
    quality::passes_quality_gate,
};

/// Per-probe timeout ceiling for concurrent `llms-full.txt` / `llms.txt` /
/// `llms.md` discovery when `probe_timeout` is shorter.
const LLMS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum parent directories walked upward for `llms*.txt` / `llms.md`.
const MAX_LLMS_PARENT_DIRS: usize = 3;

/// Shared request context passed into concurrent probe stages.
pub(super) struct ProbeContext<'a> {
    pub client: &'a Client,
    pub requested: &'a Url,
    pub deadline: Instant,
    pub options: &'a FetchOptions,
}

/// Derives the `.md` mirror URL for step 5: `/a/` becomes `/a/index.html.md`,
/// and `/a.html` becomes `/a.html.md`.
#[must_use]
pub fn derive_md_probe_url(final_url: &Url) -> Option<Url> {
    let path = final_url.path();
    if path.to_ascii_lowercase().ends_with(".md") {
        return None;
    }
    let next_path = if path.ends_with('/') {
        format!("{path}index.html.md")
    } else {
        format!("{path}.md")
    };
    let mut candidate = final_url.clone();
    candidate.set_path(&next_path);
    candidate.set_query(None);
    candidate.set_fragment(None);
    Some(candidate)
}

/// Builds the ordered `llms-full.txt` / `llms.txt` / `llms.md` candidate URLs
/// (at most 3 parent directories deepest-first, then the root set).
#[must_use]
pub fn derive_llms_probe_urls(final_url: &Url) -> Vec<Url> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();

    let mut dirs = parent_directories(final_url.path());
    dirs.truncate(MAX_LLMS_PARENT_DIRS);
    for dir in dirs {
        for file in ["llms-full.txt", "llms.txt", "llms.md"] {
            let candidate = url_with_path(final_url, &format!("{dir}{file}"));
            if seen.insert(candidate.clone()) {
                urls.push(candidate);
            }
        }
    }

    for root_path in [
        "/.well-known/llms.txt",
        "/llms-full.txt",
        "/llms.txt",
        "/llms.md",
    ] {
        let candidate = url_with_path(final_url, root_path);
        if seen.insert(candidate.clone()) {
            urls.push(candidate);
        }
    }
    urls
}

fn parent_directories(path: &str) -> Vec<String> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        return Vec::new();
    }
    let segments: Vec<&str> = trimmed
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Vec::new();
    }
    let dir_depth = if path.ends_with('/') {
        segments.len()
    } else {
        segments.len().saturating_sub(1)
    };
    let mut dirs = Vec::new();
    for depth in (1..=dir_depth).rev() {
        if let Some(prefix) = segments.get(..depth) {
            dirs.push(format!("/{}/", prefix.join("/")));
        }
    }
    dirs
}

fn url_with_path(base: &Url, path: &str) -> Url {
    let mut next = base.clone();
    next.set_path(path);
    next.set_query(None);
    next.set_fragment(None);
    next
}

enum ProbeSlot {
    Pending,
    Failed {
        candidate: Option<FetchResult>,
        definitive_miss: bool,
    },
    Passed(FetchResult),
}

struct ProbeReport {
    winner: Option<FetchResult>,
    tracked_definitive_miss: bool,
    all_definitive_misses: bool,
}

struct ProbeShared {
    client: Client,
    requested: Url,
    ttfb_timeout: Duration,
    max_body_bytes: usize,
}

struct SingleProbe {
    shared: Arc<ProbeShared>,
    candidate_url: Url,
    method_name: &'static str,
    probe_deadline: Instant,
}

pub(super) async fn race_markdown_probes(
    ctx: &ProbeContext<'_>,
    final_url: &Url,
    alternate_links: Vec<Url>,
    fallback: &mut Option<FetchResult>,
) -> Option<FetchResult> {
    let mut candidates: Vec<(Url, &'static str)> = alternate_links
        .into_iter()
        .map(|u| (u, "alternate-link"))
        .collect();
    let skip_md = ctx
        .options
        .host_cache
        .as_deref()
        .is_some_and(|cache| cache.skip_md_probe(final_url));
    let mut md_probe_index = None;
    if !skip_md && let Some(md_url) = derive_md_probe_url(final_url) {
        let duplicate = candidates.iter().any(|(existing, _)| existing == &md_url);
        if !duplicate {
            md_probe_index = Some(candidates.len());
            candidates.push((md_url, "md-probe"));
        }
    }
    if candidates.is_empty() {
        return None;
    }

    let left = ctx.deadline.checked_duration_since(Instant::now())?;
    let probe_timeout = ctx.options.probe_timeout;
    let probe_budget = if probe_timeout.is_zero() { left } else { left.min(probe_timeout) };
    if probe_budget.is_zero() {
        return None;
    }
    let probe_deadline = Instant::now() + probe_budget;

    let report =
        run_ordered_probes(ctx, candidates, probe_deadline, md_probe_index, fallback).await;
    if report.tracked_definitive_miss
        && let Some(cache) = ctx.options.host_cache.as_deref()
    {
        cache.record_no_md_probe(final_url);
    }
    report.winner
}

pub(super) async fn probe_llms_txt(
    ctx: &ProbeContext<'_>,
    final_url: &Url,
    fallback: &mut Option<FetchResult>,
) -> Option<FetchResult> {
    let skip = ctx
        .options
        .host_cache
        .as_deref()
        .is_some_and(|cache| cache.skip_llms_txt(final_url));
    let candidates: Vec<(Url, &'static str)> = (!skip)
        .then(|| {
            derive_llms_probe_urls(final_url)
                .into_iter()
                .map(|u| (u, "llms-txt"))
                .collect::<Vec<_>>()
        })
        .filter(|list| !list.is_empty())?;
    let left = ctx.deadline.checked_duration_since(Instant::now())?;
    let probe_timeout = ctx.options.probe_timeout;
    let cap = if probe_timeout.is_zero() {
        LLMS_PROBE_TIMEOUT
    } else {
        probe_timeout.max(LLMS_PROBE_TIMEOUT)
    };
    let probe_budget = Some(left.min(cap)).filter(|budget| !budget.is_zero())?;
    let probe_deadline = Instant::now() + probe_budget;

    let report = run_ordered_probes(ctx, candidates, probe_deadline, None, fallback).await;
    if report.winner.is_none()
        && report.all_definitive_misses
        && let Some(cache) = ctx.options.host_cache.as_deref()
    {
        cache.record_no_llms_txt(final_url);
    }
    report.winner
}

async fn execute_single_probe(spec: SingleProbe) -> (Option<FetchResult>, bool) {
    let req_opts = HttpRequestOptions::new("text/markdown, text/plain;q=0.9", spec.probe_deadline)
        .with_ttfb_timeout(spec.shared.ttfb_timeout)
        .with_max_body_bytes(spec.shared.max_body_bytes);
    match get_text_with(&spec.shared.client, &spec.candidate_url, &req_opts).await {
        Ok(HttpOutcome::Payload(payload))
            if matches!(
                payload.media_class,
                MediaClass::Markdown | MediaClass::PlainText
            ) =>
        {
            (
                Some(result_from_probe_payload(
                    &spec.shared.requested,
                    payload,
                    spec.method_name,
                    vec![],
                )),
                true,
            )
        }
        Ok(HttpOutcome::Payload(_)) | Err(HttpError::UnsupportedMedia { mime: _ }) => (None, true),
        Err(HttpError::Status { status, url: _ }) => {
            let is_definitive = matches!(status.as_u16(), 400 | 404 | 405 | 406 | 410);
            (None, is_definitive)
        }
        Ok(HttpOutcome::NotModified {
            final_url: _,
            validators: _,
        })
        | Err(HttpError::Timeout | HttpError::Transport(_)) => (None, false),
    }
}

async fn run_ordered_probes(
    ctx: &ProbeContext<'_>,
    candidates: Vec<(Url, &'static str)>,
    probe_deadline: Instant,
    tracked_negative_index: Option<usize>,
    fallback: &mut Option<FetchResult>,
) -> ProbeReport {
    let mut set = JoinSet::new();
    let mut slots: Vec<ProbeSlot> = (0..candidates.len()).map(|_| ProbeSlot::Pending).collect();
    let mut tracked_definitive_miss = false;
    let shared = Arc::new(ProbeShared {
        client: ctx.client.clone(),
        requested: ctx.requested.clone(),
        ttfb_timeout: ctx.options.ttfb_timeout,
        max_body_bytes: ctx.options.max_body_bytes,
    });

    for (index, (candidate_url, method_name)) in candidates.into_iter().enumerate() {
        let spec = SingleProbe {
            shared: Arc::clone(&shared),
            candidate_url,
            method_name,
            probe_deadline,
        };
        set.spawn(async move {
            let (outcome, definitive_miss) = execute_single_probe(spec).await;
            (index, outcome, definitive_miss)
        });
    }

    while let Some(joined) = set.join_next().await {
        let Ok((index, outcome, definitive_miss)) = joined else {
            continue;
        };
        if let Some(slot) = slots.get_mut(index) {
            *slot = match outcome {
                Some(result) if passes_quality_gate(&result.body) => ProbeSlot::Passed(result),
                other => {
                    if tracked_negative_index == Some(index) && definitive_miss {
                        tracked_definitive_miss = true;
                    }
                    ProbeSlot::Failed {
                        candidate: other,
                        definitive_miss,
                    }
                }
            };
        }
        if let Some(winner_index) = first_ready_winner(&slots) {
            set.abort_all();
            if let Some(slot) = slots.get_mut(winner_index)
                && let ProbeSlot::Passed(winner) = mem::replace(
                    slot,
                    ProbeSlot::Failed {
                        candidate: None,
                        definitive_miss: false,
                    },
                )
            {
                return ProbeReport {
                    winner: Some(winner),
                    tracked_definitive_miss,
                    all_definitive_misses: false,
                };
            }
        }
    }

    let mut winner = None;
    let mut all_definitive_misses = !slots.is_empty();
    for slot in slots {
        match slot {
            ProbeSlot::Passed(result) if winner.is_none() => {
                winner = Some(result);
                all_definitive_misses = false;
            }
            ProbeSlot::Failed {
                candidate,
                definitive_miss,
            } => {
                if !definitive_miss {
                    all_definitive_misses = false;
                }
                if let Some(candidate) = candidate {
                    record_fallback(fallback, candidate);
                }
            }
            ProbeSlot::Pending => {
                all_definitive_misses = false;
            }
            ProbeSlot::Passed(_) => {}
        }
    }
    ProbeReport {
        winner,
        tracked_definitive_miss,
        all_definitive_misses,
    }
}

fn first_ready_winner(slots: &[ProbeSlot]) -> Option<usize> {
    for (index, slot) in slots.iter().enumerate() {
        match slot {
            ProbeSlot::Pending => return None,
            ProbeSlot::Failed {
                candidate: _,
                definitive_miss: _,
            } => {}
            ProbeSlot::Passed(_) => return Some(index),
        }
    }
    None
}
