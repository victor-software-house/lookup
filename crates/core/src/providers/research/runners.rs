//! Bounded polling runners for Exa `/agent/runs`, Perplexity
//! `/v1/async/sonar`, Parallel `/v1/tasks/runs`, and Parallel `/v1/responses`.

use std::{
    collections::BTreeMap,
    fmt,
    time::{Duration, Instant},
};

use lookup_exa_api::{
    ApiKey as ExaKey, Client as ExaClient,
    client::{CreateAgentRunParams, GetAgentRunParams},
    types::{
        AgentEffort, AgentRun, AgentRunStatus, CreateAgentRunRequest, JsonValue as ExaJsonValue,
    },
};
use lookup_parallel_api::{
    ApiKey as ParallelKey, Client as ParallelClient,
    client::{
        CreateResponseV1ResponsesPostParams, TasksRunsGetV1TasksRunsRunIdGetParams,
        TasksRunsPostV1TasksRunsPostParams, TasksRunsResultGetV1TasksRunsRunIdResultGetParams,
    },
    types::{
        FieldBasis, FindAllRunStatusStatus as TaskRunStatus, ResponseCreateRequest,
        ResponseCreateRequestInput, ResponseOutputItem, TaskRunInput, TaskRunInputInput,
        TaskRunResult, TaskRunResultOutput,
    },
};
use lookup_perplexity_api::{
    ApiKey as PerplexityKey, Client as PerplexityClient,
    client::{
        CreateAsyncChatCompletionsAsyncChatCompletionsPostParams,
        GetAsyncChatCompletionResponseAsyncChatCompletionsApiRequestGetParams,
    },
    types::{
        ApiChatCompletionsRequest, ApiChatCompletionsRequestModel, AsyncApiChatCompletionsRequest,
        AsyncApiChatCompletionsResponse, AsyncProcessingStatus, ChatMessageInput,
        ChatMessageInputContent, ChatMessageOutputContent, ChatMessageRole,
    },
};
use serde_json::Value;
use tokio::time::{sleep, timeout};

use super::{
    ExaAgentRunRequest, ParallelResponseRequest, ParallelTaskRunRequest,
    PerplexityAsyncSonarRequest, ResearchCitation, ResearchError, ResearchMode, ResearchProvider,
    ResearchResult,
};
use crate::{
    client::render::join_paragraphs,
    paid_fetch::{build_paid_client, redact_secret},
    providers::exa_search::validate_exa_output_schema,
};

fn timeout_error(provider: &'static str, run_id: &str, started: Instant) -> ResearchError {
    ResearchError::TimedOut {
        provider,
        run_id: run_id.to_owned(),
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

pub(super) async fn wait_next_poll(
    provider: &'static str,
    run_id: &str,
    started: Instant,
    deadline: Instant,
    poll_interval: Duration,
) -> Result<(), ResearchError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timeout_error(provider, run_id, started));
    }
    sleep(poll_interval.min(remaining)).await;
    if deadline.saturating_duration_since(Instant::now()).is_zero() {
        return Err(timeout_error(provider, run_id, started));
    }
    Ok(())
}

pub(super) async fn run_before_deadline<T, E, F>(
    provider: &'static str,
    run_id: &str,
    started: Instant,
    deadline: Instant,
    key: &str,
    fut: F,
) -> Result<T, ResearchError>
where
    E: fmt::Display,
    F: Future<Output = Result<T, E>>,
{
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timeout_error(provider, run_id, started));
    }
    timeout(remaining, fut)
        .await
        .map_err(|_elapsed| timeout_error(provider, run_id, started))?
        .map_err(|err| ResearchError::ProviderFailed {
            provider,
            detail: redact_secret(&err.to_string(), key),
        })
}

/// Executes and polls an Exa `/agent/runs` research job until completion or
/// deadline.
///
/// # Errors
///
/// Returns [`ResearchError`] on invalid query/schema, upstream HTTP or agent
/// failure, or polling timeout.
pub async fn run_exa_agent(
    base_url: &str,
    key: &str,
    request: &ExaAgentRunRequest,
) -> Result<ResearchResult, ResearchError> {
    let body = build_exa_agent_body(request)?;
    let poll_interval = request.poll.validate()?;
    let http =
        build_paid_client(request.poll.timeout).map_err(|err| ResearchError::HttpClientInit {
            detail: err.to_string(),
        })?;
    let api_key = ExaKey::new(key).map_err(|err| ResearchError::ProviderFailed {
        provider: "exa",
        detail: err.to_string(),
    })?;
    let client = ExaClient::new_with_client(base_url, http, api_key);
    let started = Instant::now();
    let deadline = started + request.poll.timeout;

    let mut run = run_before_deadline(
        "exa",
        "create",
        started,
        deadline,
        key,
        client
            .create_agent_run(CreateAgentRunParams {
                accept: None,
                exa_beta: None,
                body,
            })
            .send(),
    )
    .await?
    .into_value();

    loop {
        match &run.status {
            AgentRunStatus::Completed => return Ok(decode_exa_agent_run(run)),
            AgentRunStatus::Failed | AgentRunStatus::Cancelled => {
                let detail = run.error.map_or_else(
                    || format!("agent run ended with status `{}`", run.status.as_str()),
                    |err| format!("{}: {}", err.code.as_str(), err.message),
                );
                return Err(ResearchError::ProviderFailed {
                    provider: "exa",
                    detail,
                });
            }
            AgentRunStatus::Queued | AgentRunStatus::Running | AgentRunStatus::Unknown(_) => {}
        }
        wait_next_poll("exa", &run.id, started, deadline, poll_interval).await?;
        let run_id = run.id;
        run = run_before_deadline(
            "exa",
            &run_id,
            started,
            deadline,
            key,
            client
                .get_agent_run(GetAgentRunParams { id: run_id.clone() })
                .send(),
        )
        .await?
        .into_value();
    }
}

fn build_exa_agent_body(
    request: &ExaAgentRunRequest,
) -> Result<CreateAgentRunRequest, ResearchError> {
    if request.query.trim().is_empty() {
        return Err(ResearchError::InvalidInput(
            "Exa agent query must not be empty".to_owned(),
        ));
    }
    let output_schema = match request.output_schema.as_deref() {
        Some(raw) => {
            let _validated =
                validate_exa_output_schema(raw).map_err(ResearchError::InvalidInput)?;
            let parsed: BTreeMap<String, Option<ExaJsonValue>> = serde_json::from_str(raw)
                .map_err(|err| ResearchError::InvalidSchema {
                    detail: err.to_string(),
                })?;
            Some(parsed)
        }
        None => None,
    };
    Ok(CreateAgentRunRequest {
        browse: None,
        budget: None,
        data_sources: None,
        effort: request.effort.as_deref().map(parse_exa_effort),
        input: None,
        metadata: None,
        output_schema,
        previous_run_id: None,
        query: request.query.clone(),
        system_prompt: request.system_prompt.clone(),
        user_identifier: None,
    })
}

fn parse_exa_effort(raw: &str) -> AgentEffort {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => AgentEffort::Minimal,
        "low" => AgentEffort::Low,
        "medium" => AgentEffort::Medium,
        "high" => AgentEffort::High,
        "xhigh" => AgentEffort::Xhigh,
        "auto" => AgentEffort::Auto,
        "ultra" => AgentEffort::Ultra,
        other => AgentEffort::Unknown(other.to_owned()),
    }
}

fn decode_exa_agent_run(run: AgentRun) -> ResearchResult {
    let structured = run
        .output
        .structured
        .flatten()
        .and_then(|val| serde_json::to_value(val).ok());
    let citations = run
        .output
        .grounding
        .into_iter()
        .flat_map(|g| g.citations)
        .map(|cite| ResearchCitation {
            title: cite.title,
            url: cite.url,
        })
        .collect();
    ResearchResult {
        provider: ResearchProvider::Exa,
        mode: ResearchMode::Agent,
        id: run.id,
        status: run.status.as_str().to_owned(),
        content: run.output.text,
        model: None,
        structured,
        citations,
        cost_usd: Some(run.cost_dollars.total),
    }
}

/// Executes and polls a Perplexity `/v1/async/sonar` request until completion
/// or deadline.
///
/// # Errors
///
/// Returns [`ResearchError`] on blank prompt, upstream failure, or timeout.
pub async fn run_perplexity_async_sonar(
    base_url: &str,
    key: &str,
    request: &PerplexityAsyncSonarRequest,
) -> Result<ResearchResult, ResearchError> {
    if request.prompt.trim().is_empty() {
        return Err(ResearchError::InvalidInput(
            "Perplexity async sonar prompt must not be empty".to_owned(),
        ));
    }
    let poll_interval = request.poll.validate()?;
    let http =
        build_paid_client(request.poll.timeout).map_err(|err| ResearchError::HttpClientInit {
            detail: err.to_string(),
        })?;
    let api_key = PerplexityKey::new(key).map_err(|err| ResearchError::ProviderFailed {
        provider: "perplexity",
        detail: err.to_string(),
    })?;
    let client = PerplexityClient::new_with_client(base_url, http, api_key);
    let started = Instant::now();
    let deadline = started + request.poll.timeout;

    let mut job = run_before_deadline(
        "perplexity",
        "create",
        started,
        deadline,
        key,
        client
            .create_async_chat_completions_async_chat_completions_post(
                CreateAsyncChatCompletionsAsyncChatCompletionsPostParams {
                    body: build_sonar_request(request),
                },
            )
            .send(),
    )
    .await?
    .into_value();

    loop {
        match &job.status {
            AsyncProcessingStatus::Completed => return Ok(decode_sonar_completed(job)),
            AsyncProcessingStatus::Failed => {
                return Err(ResearchError::ProviderFailed {
                    provider: "perplexity",
                    detail: job
                        .error_message
                        .unwrap_or_else(|| "async sonar job failed".to_owned()),
                });
            }
            AsyncProcessingStatus::Created
            | AsyncProcessingStatus::InProgress
            | AsyncProcessingStatus::Unknown(_) => {}
        }
        wait_next_poll("perplexity", &job.id, started, deadline, poll_interval).await?;
        let job_id = job.id;
        job = run_before_deadline(
            "perplexity",
            &job_id,
            started,
            deadline,
            key,
            client
                .get_async_chat_completion_response_async_chat_completions_api_request_get(
                    GetAsyncChatCompletionResponseAsyncChatCompletionsApiRequestGetParams {
                        api_request: job_id.clone(),
                    },
                )
                .send(),
        )
        .await?
        .into_value();
    }
}

fn build_sonar_request(request: &PerplexityAsyncSonarRequest) -> AsyncApiChatCompletionsRequest {
    let mut messages = Vec::with_capacity(2);
    if let Some(system) = request
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        messages.push(ChatMessageInput {
            role: ChatMessageRole::System,
            content: Some(ChatMessageInputContent::Text(Box::new(system.to_owned()))),
        });
    }
    messages.push(ChatMessageInput {
        role: ChatMessageRole::User,
        content: Some(ChatMessageInputContent::Text(Box::new(
            request.prompt.clone(),
        ))),
    });
    let model = match request.model.trim() {
        "sonar" => ApiChatCompletionsRequestModel::Sonar,
        "sonar-pro" => ApiChatCompletionsRequestModel::SonarPro,
        "sonar-deep-research" => ApiChatCompletionsRequestModel::SonarDeepResearch,
        "sonar-reasoning-pro" => ApiChatCompletionsRequestModel::SonarReasoningPro,
        other => ApiChatCompletionsRequestModel::Unknown(other.to_owned()),
    };
    AsyncApiChatCompletionsRequest {
        idempotency_key: None,
        request: ApiChatCompletionsRequest {
            disable_search: None,
            enable_search_classifier: None,
            image_domain_filter: None,
            image_format_filter: None,
            language_preference: None,
            last_updated_after_filter: None,
            last_updated_before_filter: None,
            max_tokens: None,
            messages,
            model,
            reasoning_effort: None,
            response_format: None,
            return_images: None,
            return_related_questions: None,
            search_after_date_filter: None,
            search_before_date_filter: None,
            search_domain_filter: None,
            search_language_filter: None,
            search_mode: None,
            search_recency_filter: None,
            stop: None,
            stream: None,
            stream_mode: None,
            temperature: None,
            top_p: None,
            web_search_options: None,
        },
    }
}

fn decode_sonar_completed(job: AsyncApiChatCompletionsResponse) -> ResearchResult {
    let content = job
        .response
        .as_ref()
        .and_then(|resp| resp.choices.first())
        .and_then(|choice| choice.message.content.as_ref())
        .map_or_else(String::new, |c| match c {
            ChatMessageOutputContent::Text(s) => (**s).clone(),
            ChatMessageOutputContent::ChatMessageOutputContent1ItemList(list) => {
                serde_json::to_string_pretty(list).unwrap_or_default()
            }
            ChatMessageOutputContent::Unknown(raw) => {
                serde_json::to_string_pretty(raw).unwrap_or_default()
            }
        });
    let citations = job
        .response
        .as_ref()
        .and_then(|resp| resp.citations.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|url| ResearchCitation { title: None, url })
        .collect();
    let cost_usd = job
        .response
        .as_ref()
        .and_then(|resp| resp.usage.as_ref())
        .map(|usage| usage.cost.total_cost);
    ResearchResult {
        provider: ResearchProvider::Perplexity,
        mode: ResearchMode::AsyncSonar,
        id: job.id,
        status: job.status.as_str().to_owned(),
        content,
        model: Some(job.model),
        structured: None,
        citations,
        cost_usd,
    }
}

/// Submits and polls a Parallel `/v1/tasks/runs` job, fetching `/result` once
/// completed.
///
/// # Errors
///
/// Returns [`ResearchError`] on blank input, upstream failure, or timeout.
pub async fn run_parallel_task(
    base_url: &str,
    key: &str,
    request: &ParallelTaskRunRequest,
) -> Result<ResearchResult, ResearchError> {
    if request.input.trim().is_empty() {
        return Err(ResearchError::InvalidInput(
            "Parallel task input must not be empty".to_owned(),
        ));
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

    let mut run = run_before_deadline(
        "parallel",
        "create",
        started,
        deadline,
        key,
        client
            .tasks_runs_post_v1_tasks_runs_post(TasksRunsPostV1TasksRunsPostParams {
                parallel_beta: None,
                body: build_parallel_task_body(request),
            })
            .send(),
    )
    .await?
    .into_value();

    loop {
        match &run.status {
            TaskRunStatus::Completed => break,
            TaskRunStatus::Failed | TaskRunStatus::Cancelled | TaskRunStatus::Cancelling => {
                let detail = run.error.map_or_else(
                    || format!("task ended with status `{}`", run.status.as_str()),
                    |err| err.message,
                );
                return Err(ResearchError::ProviderFailed {
                    provider: "parallel",
                    detail,
                });
            }
            TaskRunStatus::Queued
            | TaskRunStatus::Running
            | TaskRunStatus::ActionRequired
            | TaskRunStatus::Unknown(_) => {}
        }
        wait_next_poll("parallel", &run.run_id, started, deadline, poll_interval).await?;
        let run_id = run.run_id;
        run = run_before_deadline(
            "parallel",
            &run_id,
            started,
            deadline,
            key,
            client
                .tasks_runs_get_v1_tasks_runs_run_id_get(TasksRunsGetV1TasksRunsRunIdGetParams {
                    run_id: run_id.clone(),
                })
                .send(),
        )
        .await?
        .into_value();
    }

    let final_run_id = run.run_id;
    let result = run_before_deadline(
        "parallel",
        &final_run_id,
        started,
        deadline,
        key,
        client
            .tasks_runs_result_get_v1_tasks_runs_run_id_result_get(
                TasksRunsResultGetV1TasksRunsRunIdResultGetParams {
                    parallel_beta: None,
                    run_id: final_run_id.clone(),
                    timeout: None,
                },
            )
            .send(),
    )
    .await?
    .into_value();
    Ok(decode_parallel_task_result(result))
}

fn build_parallel_task_body(request: &ParallelTaskRunRequest) -> TaskRunInput {
    TaskRunInput {
        advanced_settings: None,
        enable_events: None,
        input: TaskRunInputInput::Text(Box::new(request.input.clone())),
        mcp_servers: None,
        memory_scope_key: None,
        metadata: None,
        previous_interaction_id: None,
        processor: request.processor.clone(),
        source_policy: None,
        task_spec: None,
        webhook: None,
    }
}

fn decode_parallel_task_result(result: TaskRunResult) -> ResearchResult {
    let (content, structured, basis) = match result.output {
        TaskRunResultOutput::Text(out) => (out.content, None, out.basis),
        TaskRunResultOutput::Json(out) => {
            let value = serde_json::to_value(&out.content).unwrap_or(Value::Null);
            let rendered = serde_json::to_string_pretty(&value).unwrap_or_default();
            (rendered, Some(value), out.basis)
        }
        TaskRunResultOutput::Unknown(raw) => {
            let rendered = serde_json::to_string_pretty(&raw).unwrap_or_default();
            (rendered, Some(*raw), Vec::new())
        }
    };
    ResearchResult {
        provider: ResearchProvider::Parallel,
        mode: ResearchMode::Task,
        id: result.run.run_id,
        status: result.run.status.as_str().to_owned(),
        content,
        model: Some(result.run.processor),
        structured,
        citations: collect_basis_citations(basis),
        cost_usd: None,
    }
}

pub(super) fn collect_basis_citations(basis: Vec<FieldBasis>) -> Vec<ResearchCitation> {
    basis
        .into_iter()
        .flat_map(|field| field.citations.unwrap_or_default())
        .map(|cite| ResearchCitation {
            title: cite.title,
            url: cite.url,
        })
        .collect()
}

/// Executes a synchronous Parallel `POST /v1/responses` call.
///
/// # Errors
///
/// Returns [`ResearchError`] on blank input, invalid timeout, or upstream
/// failure.
pub async fn run_parallel_response(
    base_url: &str,
    key: &str,
    request: &ParallelResponseRequest,
) -> Result<ResearchResult, ResearchError> {
    if request.input.trim().is_empty() {
        return Err(ResearchError::InvalidInput(
            "Parallel response input must not be empty".to_owned(),
        ));
    }
    if request.timeout.is_zero() {
        return Err(ResearchError::InvalidInput(
            "Parallel response timeout must be greater than zero".to_owned(),
        ));
    }
    let http = build_paid_client(request.timeout).map_err(|err| ResearchError::HttpClientInit {
        detail: err.to_string(),
    })?;
    let api_key = ParallelKey::new(key).map_err(|err| ResearchError::ProviderFailed {
        provider: "parallel",
        detail: err.to_string(),
    })?;
    let client = ParallelClient::new_with_client(base_url, http, api_key);
    let response = client
        .create_response_v1_responses_post(CreateResponseV1ResponsesPostParams {
            body: ResponseCreateRequest {
                background: Some(false),
                data_sources: None,
                fetch_policy: None,
                input: ResponseCreateRequestInput::Text(Box::new(request.input.clone())),
                instructions: request.instructions.clone(),
                metadata: None,
                model: request.model.clone(),
                previous_response_id: None,
                reasoning: None,
                stream: Some(false),
                text: None,
                tools: None,
            },
        })
        .send()
        .await
        .map_err(|err| ResearchError::ProviderFailed {
            provider: "parallel",
            detail: redact_secret(&err.to_string(), key),
        })?
        .into_value();

    let mut texts = Vec::new();
    let mut citations = Vec::new();
    for item in response.output {
        if let ResponseOutputItem::Message(msg) = item {
            for block in msg.content {
                if !block.text.trim().is_empty() {
                    texts.push(block.text);
                }
                for ann in block.annotations {
                    citations.push(ResearchCitation {
                        title: (!ann.title.trim().is_empty()).then_some(ann.title),
                        url: ann.url,
                    });
                }
            }
        }
    }
    Ok(ResearchResult {
        provider: ResearchProvider::Parallel,
        mode: ResearchMode::Response,
        id: response.id,
        status: response
            .status
            .map_or_else(|| "completed".to_owned(), |s| s.as_str().to_owned()),
        content: join_paragraphs(&texts),
        model: Some(
            response
                .model
                .map_or_else(|| request.model.clone(), |m| m.as_str().to_owned()),
        ),
        structured: None,
        citations,
        cost_usd: None,
    })
}
