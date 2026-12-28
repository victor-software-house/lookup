//! Perplexity Context API (`POST /v1/context`) adapter supporting Markdown
//! extraction, query-focused highlights, freshness `max_age_seconds`, and
//! inline `criteria` (`noul`) evaluation.

use std::collections::BTreeMap;

use lookup_perplexity_api::client::ContextParams;
use lookup_perplexity_api::types::{
    ContextCriteriaOutcomes, ContextCriteriaQuestion, ContextCriteriaQuestionType,
    ContextHighlights, ContextRequest, ContextRequestFormatsItem, ContextStatusType,
};
use lookup_perplexity_api::{ApiKey as PerplexityKey, Client as PerplexityClient};
use reqwest::Client;
use url::Url;

use super::redact_secret;
use crate::cache::CallTelemetry;
use crate::decisions::{DecisionAnswer, DecisionQuestion, parse_decision_specs};
use crate::fetch::{FetchOptions, FetchResult};

pub(super) async fn fetch_via_perplexity(
    http: &Client,
    base_url: &str,
    key: &str,
    url: &Url,
    options: &FetchOptions,
) -> Result<FetchResult, String> {
    let api_key = PerplexityKey::new(key).map_err(|err| err.to_string())?;
    let client = PerplexityClient::new_with_client(base_url, http.clone(), api_key);
    let highlights_cfg = match options
        .highlights_query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        Some(raw_query) => {
            if options.highlights_max_tokens == Some(0) {
                return Err("highlights_max_tokens must be at least 1".to_owned());
            }
            Some(ContextHighlights {
                query: raw_query.to_owned(),
                max_tokens_per_url: options.highlights_max_tokens,
                subqueries: None,
            })
        }
        None => None,
    };
    let criteria = build_context_criteria(&options.context_criteria)?;
    let formats = highlights_cfg.as_ref().map(|_| {
        vec![
            ContextRequestFormatsItem::Markdown,
            ContextRequestFormatsItem::Highlights,
        ]
    });
    let response = client
        .context(ContextParams {
            body: ContextRequest {
                urls: vec![url.to_string()],
                formats,
                highlights: highlights_cfg,
                criteria,
                max_age_seconds: options.perplexity_max_age_seconds,
                ..ContextRequest::default()
            },
        })
        .send()
        .await
        .map_err(|err| redact_secret(&err.to_string(), key))?
        .into_value();
    let cost_usd = Some(response.usage.cost.total_cost);
    let first = response
        .results
        .into_iter()
        .next()
        .ok_or_else(|| "Perplexity Context returned no results".to_owned())?;
    if !matches!(first.status.type_, ContextStatusType::Ok) {
        let msg = first
            .status
            .message
            .unwrap_or_else(|| first.status.type_.as_str().to_owned());
        return Err(format!("Perplexity Context status: {msg}"));
    }
    let body = first
        .markdown
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "Perplexity Context returned an empty body".to_owned())?;
    let highlights = first.highlights.filter(|text| !text.trim().is_empty());
    let decisions = first
        .criteria
        .unwrap_or_default()
        .into_iter()
        .map(|(name, ans)| (name, DecisionAnswer::noul(ans.noul, options.calibration)))
        .collect();
    Ok(FetchResult {
        url: url.to_string(),
        final_url: first.url,
        mime: "text/markdown".to_owned(),
        method: "perplexity-context".to_owned(),
        truncated: false,
        notes: Vec::new(),
        body,
        highlights,
        decisions,
        etag: None,
        last_modified: None,
        telemetry: CallTelemetry::from_upstream_cost(cost_usd),
    })
}

fn build_context_criteria(
    raw: &[String],
) -> Result<Option<BTreeMap<String, ContextCriteriaQuestion>>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed = parse_decision_specs(raw)?;
    let mut out = BTreeMap::new();
    for (name, question) in parsed {
        let DecisionQuestion::Noul {
            instructions,
            criteria,
        } = question
        else {
            return Err(format!(
                "Perplexity Context `--context-criteria` `{name}` supports only `noul` yes/no questions"
            ));
        };
        let prompt = instructions.ok_or_else(|| {
            format!(
                "Perplexity Context `--context-criteria` `{name}` requires non-empty `instructions`"
            )
        })?;
        let outcomes = criteria.map(|c| ContextCriteriaOutcomes {
            true_: c.true_criteria,
            false_: c.false_criteria,
        });
        out.insert(
            name,
            ContextCriteriaQuestion {
                type_: ContextCriteriaQuestionType::Noul,
                instructions: prompt,
                criteria: outcomes,
            },
        );
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::build_context_criteria;

    #[test]
    fn context_criteria_rejects_non_noul_questions() {
        let err = build_context_criteria(&["tier=choice:a,b|Pick tier".to_owned()]).unwrap_err();
        assert!(err.contains("supports only `noul`"));
    }
}
