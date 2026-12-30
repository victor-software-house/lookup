//! Bounded polling runner for Parallel `FindAll` (`POST
//! /v1beta/findall/ingest`, `POST /v1beta/findall/runs`, status polling, and
//! `/result`).

use std::time::{Duration, Instant};

use lookup_parallel_api::{
    ApiKey as ParallelKey, Client as ParallelClient,
    client::{
        FindallRunsV1GetV1betaFindallRunsFindallIdGetParams,
        FindallRunsV1V1betaFindallRunsPostParams,
        GetFindallResultV1betaFindallRunsFindallIdResultGetParams,
        IngestFindallRunV1betaFindallIngestPostParams,
    },
    types::{
        FindAllCandidate, FindAllCandidateMatchStatus, FindAllRun, FindAllRunGenerator,
        FindAllRunInput, FindAllRunResult, FindAllRunStatusStatus, IngestInput, MatchCondition,
    },
};
use serde_json::{Value, json};

use super::{
    ParallelFindAllRequest, ResearchCitation, ResearchError, ResearchMode, ResearchProvider,
    ResearchResult,
    runners::{collect_basis_citations, run_before_deadline, wait_next_poll},
};
use crate::{client::render::format_markdown_link, paid_fetch::build_paid_client};

/// Minimum allowed Parallel `FindAll` `match_limit`.
const MIN_FINDALL_MATCH_LIMIT: i64 = 5;

/// Maximum allowed Parallel `FindAll` `match_limit`.
const MAX_FINDALL_MATCH_LIMIT: i64 = 1000;

/// Submits and polls a Parallel `FindAll` run (`/v1beta/findall/runs`) until
/// completion or deadline, inferring `entity_type` and `match_conditions` via
/// `/v1beta/findall/ingest` when omitted.
///
/// # Errors
///
/// Returns [`ResearchError`] on invalid objective/limit, upstream HTTP or
/// terminal job failure, or polling timeout.
pub async fn run_parallel_findall(
    base_url: &str,
    key: &str,
    request: &ParallelFindAllRequest,
) -> Result<ResearchResult, ResearchError> {
    if request.objective.trim().is_empty() {
        return Err(ResearchError::InvalidInput(
            "Parallel FindAll objective must not be empty".to_owned(),
        ));
    }
    if !(MIN_FINDALL_MATCH_LIMIT..=MAX_FINDALL_MATCH_LIMIT).contains(&request.match_limit) {
        return Err(ResearchError::InvalidMatchLimit {
            limit: request.match_limit,
            min: MIN_FINDALL_MATCH_LIMIT,
            max: MAX_FINDALL_MATCH_LIMIT,
        });
    }
    let poll_interval = request.poll.validate()?;
    let http =
        build_paid_client(request.poll.timeout).map_err(|err| ResearchError::HttpClientInit {
            detail: err.to_string(),
        })?;
    let api_key = ParallelKey::new(key).map_err(|err| ResearchError::ProviderFailed {
        provider: "parallel",
        detail: err.to_string(),
    })?;
    let client = ParallelClient::new_with_client(base_url, http, api_key);
    let started = Instant::now();
    let deadline = started + request.poll.timeout;

    let (objective, entity_type, match_conditions) =
        resolve_findall_schema(&client, key, request, started, deadline).await?;
    let generator = parse_generator(&request.generator);

    let initial_run = run_before_deadline(
        "parallel",
        "findall-create",
        started,
        deadline,
        key,
        client
            .findall_runs_v1_v1beta_findall_runs_post(FindallRunsV1V1betaFindallRunsPostParams {
                parallel_beta: None,
                body: FindAllRunInput {
                    entity_type,
                    exclude_list: None,
                    generator,
                    match_conditions,
                    match_limit: request.match_limit,
                    memory_scope_key: None,
                    metadata: None,
                    objective,
                    webhook: None,
                },
            })
            .send(),
    )
    .await?
    .into_value();

    poll_findall_until_terminal(&client, key, initial_run, started, deadline, poll_interval).await
}

async fn poll_findall_until_terminal(
    client: &ParallelClient,
    key: &str,
    mut run: FindAllRun,
    started: Instant,
    deadline: Instant,
    poll_interval: Duration,
) -> Result<ResearchResult, ResearchError> {
    loop {
        match &run.status.status {
            FindAllRunStatusStatus::Completed => {
                let result = run_before_deadline(
                    "parallel",
                    &run.findall_id,
                    started,
                    deadline,
                    key,
                    client
                        .get_findall_result_v1beta_findall_runs_findall_id_result_get(
                            GetFindallResultV1betaFindallRunsFindallIdResultGetParams {
                                findall_id: run.findall_id.clone(),
                                parallel_beta: None,
                            },
                        )
                        .send(),
                )
                .await?
                .into_value();
                return Ok(decode_findall_result(result));
            }
            FindAllRunStatusStatus::Failed | FindAllRunStatusStatus::Cancelled => {
                let reason = run
                    .status
                    .termination_reason
                    .as_ref()
                    .map_or_else(String::new, |r| format!(" ({})", r.as_str()));
                return Err(ResearchError::ProviderFailed {
                    provider: "parallel",
                    detail: format!(
                        "FindAll run `{}` ended with status `{}`{reason}",
                        run.findall_id,
                        run.status.status.as_str()
                    ),
                });
            }
            FindAllRunStatusStatus::Queued
            | FindAllRunStatusStatus::ActionRequired
            | FindAllRunStatusStatus::Running
            | FindAllRunStatusStatus::Cancelling
            | FindAllRunStatusStatus::Unknown(_) => {
                wait_next_poll(
                    "parallel",
                    &run.findall_id,
                    started,
                    deadline,
                    poll_interval,
                )
                .await?;
                run = run_before_deadline(
                    "parallel",
                    &run.findall_id,
                    started,
                    deadline,
                    key,
                    client
                        .findall_runs_v1_get_v1beta_findall_runs_findall_id_get(
                            FindallRunsV1GetV1betaFindallRunsFindallIdGetParams {
                                findall_id: run.findall_id.clone(),
                                parallel_beta: None,
                            },
                        )
                        .send(),
                )
                .await?
                .into_value();
            }
        }
    }
}

async fn resolve_findall_schema(
    client: &ParallelClient,
    key: &str,
    request: &ParallelFindAllRequest,
    started: Instant,
    deadline: Instant,
) -> Result<(String, String, Vec<MatchCondition>), ResearchError> {
    let explicit_category = request
        .candidate_category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let explicit_conditions: Vec<MatchCondition> = request
        .match_conditions
        .iter()
        .map(|cond| MatchCondition {
            name: cond.name.clone(),
            description: cond.description.clone(),
        })
        .collect();

    if let Some(category) = explicit_category.as_ref()
        && !explicit_conditions.is_empty()
    {
        return Ok((
            request.objective.trim().to_owned(),
            category.clone(),
            explicit_conditions,
        ));
    }

    let ingested = run_before_deadline(
        "parallel",
        "findall-ingest",
        started,
        deadline,
        key,
        client
            .ingest_findall_run_v1beta_findall_ingest_post(
                IngestFindallRunV1betaFindallIngestPostParams {
                    parallel_beta: None,
                    body: IngestInput {
                        objective: request.objective.trim().to_owned(),
                    },
                },
            )
            .send(),
    )
    .await?
    .into_value();

    let resolved_category = explicit_category.unwrap_or(ingested.entity_type);
    let match_conditions = if explicit_conditions.is_empty() {
        ingested.match_conditions
    } else {
        explicit_conditions
    };
    Ok((ingested.objective, resolved_category, match_conditions))
}

fn parse_generator(raw: &str) -> FindAllRunGenerator {
    match raw.trim().to_ascii_lowercase().as_str() {
        "base" => FindAllRunGenerator::Base,
        "core" => FindAllRunGenerator::Core,
        "pro" => FindAllRunGenerator::Pro,
        "preview" => FindAllRunGenerator::Preview,
        other => FindAllRunGenerator::Unknown(other.to_owned()),
    }
}

fn format_matched_candidate(candidate: &FindAllCandidate) -> Option<String> {
    if !matches!(candidate.match_status, FindAllCandidateMatchStatus::Matched) {
        return None;
    }
    let link = format_markdown_link(&candidate.name, &candidate.url);
    let entry = candidate
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("- {link}"), |desc| format!("- {link}: {desc}"));
    Some(entry)
}

fn decode_findall_result(result: FindAllRunResult) -> ResearchResult {
    let mut lines = Vec::new();
    let mut structured_candidates = Vec::new();
    let mut citations: Vec<ResearchCitation> = Vec::new();

    for candidate in result.candidates {
        if let Some(line) = format_matched_candidate(&candidate) {
            lines.push(line);
            citations.extend(
                candidate
                    .basis
                    .into_iter()
                    .flat_map(collect_basis_citations),
            );
        }
        structured_candidates.push(json!({
            "candidate_id": candidate.candidate_id,
            "name": candidate.name,
            "url": candidate.url,
            "match_status": candidate.match_status.as_str(),
            "description": candidate.description,
            "output": candidate.output,
        }));
    }

    let content = if lines.is_empty() {
        "No matched candidates found.".to_owned()
    } else {
        lines.join("\n")
    };
    let structured = Some(Value::Array(structured_candidates));

    ResearchResult {
        provider: ResearchProvider::Parallel,
        mode: ResearchMode::FindAll,
        id: result.run.findall_id,
        status: result.run.status.status.as_str().to_owned(),
        content,
        model: Some(result.run.generator.as_str().to_owned()),
        structured,
        citations,
        cost_usd: None,
    }
}
