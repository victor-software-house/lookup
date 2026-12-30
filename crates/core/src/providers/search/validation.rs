//! Flag validation, query-expansion checks, and Exa mode routing for
//! `lookup search`.

use super::{MAX_EXA_ADDITIONAL_QUERIES, SearchError, SearchQuery};
use crate::{
    config::{ExaSearchMode, SearchProvider},
    providers::exa_search::{validate_decisions, validate_exa_output_schema},
};

/// Validates and trims `additionalQueries` entries (1 to 10 non-empty strings
/// when set).
pub(crate) fn validate_additional_queries(raw: &[String]) -> Result<Vec<String>, SearchError> {
    if raw.len() > MAX_EXA_ADDITIONAL_QUERIES {
        return Err(SearchError::TooManyAdditionalQueries {
            max: MAX_EXA_ADDITIONAL_QUERIES,
            got: raw.len(),
        });
    }
    let mut trimmed = Vec::with_capacity(raw.len());
    for entry in raw {
        let cleaned = entry.trim();
        if cleaned.is_empty() {
            return Err(SearchError::UnsupportedFlag(
                "Exa `--additional-query` entries must not be empty".to_owned(),
            ));
        }
        trimmed.push(cleaned.to_owned());
    }
    Ok(trimmed)
}

/// Resolves the effective Exa search mode and optional routing note for
/// `request`.
///
/// Explicit `--type` overrides are always respected (after validation). When
/// `--type` is omitted, requests carrying `additional_queries` or multi-claim
/// inline Decisions (`>= 2` questions) route to `ExaSearchMode::Deep` so
/// evidence is gathered across iterative deep passes rather than truncated by
/// a single `lite` highlight pass.
#[must_use]
pub(crate) fn resolved_exa_search_mode(request: &SearchQuery) -> (ExaSearchMode, Option<String>) {
    request.explicit_exa_mode.map_or_else(
        || {
            if !request.additional_queries.is_empty() && !request.exa_mode.is_deep() {
                (
                    ExaSearchMode::Deep,
                    Some("routed Exa search to type=deep for additionalQueries".to_owned()),
                )
            } else if request.decisions.len() >= 2 && !request.exa_mode.is_deep() {
                (
                    ExaSearchMode::Deep,
                    Some(format!(
                        "routed Exa search to type=deep for multi-claim decisions ({} questions)",
                        request.decisions.len()
                    )),
                )
            } else {
                (request.exa_mode, None)
            }
        },
        |explicit| (explicit, None),
    )
}

fn validate_non_exa_flags(
    provider_name: &'static str,
    request: &SearchQuery,
) -> Result<(), SearchError> {
    if request.synthesize {
        return Err(SearchError::ProviderUnsupportedSynthesis {
            provider: provider_name,
        });
    }
    let unsupported = [
        (request.explicit_exa_mode.is_some(), "--type"),
        (request.exa_category.is_some(), "--exa-category"),
        (request.exa_output_schema.is_some(), "--output-schema"),
        (!request.decisions.is_empty(), "--decision"),
        (
            provider_name != "parallel" && !request.additional_queries.is_empty(),
            "--additional-query",
        ),
    ]
    .into_iter()
    .find_map(|(present, flag)| present.then_some(flag))
    .or_else(|| request.exa_filters.first_exclusive_flag());

    unsupported.map_or(Ok(()), |flag| {
        Err(SearchError::ProviderUnsupportedFlag {
            provider: provider_name,
            flag,
        })
    })
}

pub(crate) fn validate_provider_flags(
    provider: SearchProvider,
    request: &SearchQuery,
) -> Result<(), SearchError> {
    let name = provider.as_str();
    let unsupported = (provider != SearchProvider::Firecrawl)
        .then(|| request.firecrawl.first_exclusive_flag())
        .flatten()
        .or_else(|| {
            (provider != SearchProvider::Perplexity)
                .then(|| request.perplexity.first_exclusive_flag())
                .flatten()
        })
        .or_else(|| {
            (provider != SearchProvider::Parallel
                && request
                    .parallel_location
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()))
            .then_some("--location")
        })
        .or_else(|| {
            (matches!(
                provider,
                SearchProvider::Parallel | SearchProvider::Firecrawl | SearchProvider::DuckDuckGo
            ) && request.until.is_some())
            .then_some("--until")
        });
    if let Some(flag) = unsupported {
        return Err(SearchError::ProviderUnsupportedFlag {
            provider: name,
            flag,
        });
    }
    match provider {
        SearchProvider::Exa => {
            validate_additional_queries(&request.additional_queries)?;
            if !request.additional_queries.is_empty()
                && let Some(explicit) = request.explicit_exa_mode
                && !explicit.is_deep()
            {
                return Err(SearchError::AdditionalQueryRequiresDeep { mode: explicit });
            }
            let (effective_mode, _) = resolved_exa_search_mode(request);
            let wants_synth = request.synthesize || request.exa_output_schema.is_some();
            if wants_synth && !effective_mode.supports_synthesis() {
                return Err(SearchError::SynthesisUnsupportedMode {
                    mode: effective_mode,
                });
            }
            if let Some(raw_schema) = &request.exa_output_schema {
                validate_exa_output_schema(raw_schema).map_err(SearchError::UnsupportedFlag)?;
            }
            validate_decisions(&request.decisions).map_err(SearchError::UnsupportedFlag)
        }
        SearchProvider::Perplexity | SearchProvider::Parallel | SearchProvider::Firecrawl => {
            validate_non_exa_flags(name, request)
        }
        SearchProvider::DuckDuckGo => {
            validate_non_exa_flags(name, request)?;
            for (present, flag) in [
                (!request.include_domains.is_empty(), "--include-domain"),
                (!request.exclude_domains.is_empty(), "--exclude-domain"),
                (request.since.is_some(), "--since"),
            ] {
                if present {
                    return Err(SearchError::ProviderUnsupportedFlag {
                        provider: name,
                        flag,
                    });
                }
            }
            Ok(())
        }
    }
}
