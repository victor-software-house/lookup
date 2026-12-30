//! Bounded async research SDK helpers on [`LookupClient`] for Exa
//! `/agent/runs`, Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`, and
//! Parallel `/v1/responses`.

use super::LookupClient;
use crate::{
    cache::PaidMode,
    providers::research::{
        ExaAgentRunRequest, ParallelFindAllRequest, ParallelResearchMode, ParallelResponseRequest,
        ParallelTaskRunRequest, PerplexityAsyncSonarRequest, ResearchError, ResearchProvider,
        ResearchRequest, ResearchResult, run_exa_agent, run_parallel_findall,
        run_parallel_response, run_parallel_task, run_perplexity_async_sonar,
    },
};

impl LookupClient {
    /// Submits and polls an Exa `/agent/runs` research run with bounded
    /// polling and secret redaction.
    ///
    /// # Errors
    ///
    /// Returns [`ResearchError`] when `--no-paid` is set, `EXA_API_KEY` is
    /// missing, inputs are invalid, or polling fails or times out.
    pub async fn exa_agent_run(
        &self,
        request: ExaAgentRunRequest,
        paid: PaidMode,
    ) -> Result<ResearchResult, ResearchError> {
        if paid == PaidMode::Disabled {
            return Err(ResearchError::PaidDisabled { provider: "exa" });
        }
        let keys = self.resolve_paid_keys(paid).await;
        let key =
            keys.exa
                .as_deref()
                .filter(|k| !k.is_empty())
                .ok_or(ResearchError::MissingApiKey {
                    provider: "exa",
                    env_var: "EXA_API_KEY",
                })?;
        run_exa_agent(&self.inner.settings.endpoints.search.exa, key, &request).await
    }

    /// Submits and polls a Perplexity `/v1/async/sonar` deep-research request.
    ///
    /// # Errors
    ///
    /// Returns [`ResearchError`] when `--no-paid` is set, `PERPLEXITY_API_KEY`
    /// is missing, inputs are invalid, or polling fails or times out.
    pub async fn perplexity_async_sonar(
        &self,
        request: PerplexityAsyncSonarRequest,
        paid: PaidMode,
    ) -> Result<ResearchResult, ResearchError> {
        if paid == PaidMode::Disabled {
            return Err(ResearchError::PaidDisabled {
                provider: "perplexity",
            });
        }
        let keys = self.resolve_paid_keys(paid).await;
        let key = keys.perplexity.as_deref().filter(|k| !k.is_empty()).ok_or(
            ResearchError::MissingApiKey {
                provider: "perplexity",
                env_var: "PERPLEXITY_API_KEY",
            },
        )?;
        run_perplexity_async_sonar(
            &self.inner.settings.endpoints.search.perplexity,
            key,
            &request,
        )
        .await
    }

    /// Submits and polls a Parallel `/v1/tasks/runs` job and fetches its
    /// `/result` payload on completion.
    ///
    /// # Errors
    ///
    /// Returns [`ResearchError`] when `--no-paid` is set, `PARALLEL_API_KEY`
    /// is missing, inputs are invalid, or polling fails or times out.
    pub async fn parallel_task_run(
        &self,
        request: ParallelTaskRunRequest,
        paid: PaidMode,
    ) -> Result<ResearchResult, ResearchError> {
        if paid == PaidMode::Disabled {
            return Err(ResearchError::PaidDisabled {
                provider: "parallel",
            });
        }
        let keys = self.resolve_paid_keys(paid).await;
        let key = keys.parallel.as_deref().filter(|k| !k.is_empty()).ok_or(
            ResearchError::MissingApiKey {
                provider: "parallel",
                env_var: "PARALLEL_API_KEY",
            },
        )?;
        run_parallel_task(
            &self.inner.settings.endpoints.search.parallel,
            key,
            &request,
        )
        .await
    }

    /// Executes a synchronous Parallel `POST /v1/responses` call.
    ///
    /// # Errors
    ///
    /// Returns [`ResearchError`] when `--no-paid` is set, `PARALLEL_API_KEY`
    /// is missing, inputs are invalid, or Parallel returns an error.
    pub async fn parallel_response(
        &self,
        request: ParallelResponseRequest,
        paid: PaidMode,
    ) -> Result<ResearchResult, ResearchError> {
        if paid == PaidMode::Disabled {
            return Err(ResearchError::PaidDisabled {
                provider: "parallel",
            });
        }
        let keys = self.resolve_paid_keys(paid).await;
        let key = keys.parallel.as_deref().filter(|k| !k.is_empty()).ok_or(
            ResearchError::MissingApiKey {
                provider: "parallel",
                env_var: "PARALLEL_API_KEY",
            },
        )?;
        run_parallel_response(
            &self.inner.settings.endpoints.search.parallel,
            key,
            &request,
        )
        .await
    }

    /// Submits and polls a Parallel `FindAll` run (`/v1beta/findall/runs`) and
    /// fetches its `/result` payload on completion.
    ///
    /// # Errors
    ///
    /// Returns [`ResearchError`] when `--no-paid` is set, `PARALLEL_API_KEY`
    /// is missing, inputs are invalid, or polling fails or times out.
    pub async fn parallel_findall_run(
        &self,
        request: ParallelFindAllRequest,
        paid: PaidMode,
    ) -> Result<ResearchResult, ResearchError> {
        if paid == PaidMode::Disabled {
            return Err(ResearchError::PaidDisabled {
                provider: "parallel",
            });
        }
        let keys = self.resolve_paid_keys(paid).await;
        let key = keys.parallel.as_deref().filter(|k| !k.is_empty()).ok_or(
            ResearchError::MissingApiKey {
                provider: "parallel",
                env_var: "PARALLEL_API_KEY",
            },
        )?;
        run_parallel_findall(
            &self.inner.settings.endpoints.search.parallel,
            key,
            &request,
        )
        .await
    }

    /// Executes a unified research workflow across Exa `/agent/runs`,
    /// Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`, or Parallel
    /// `/v1/responses`, validating provider-specific option compatibility.
    ///
    /// # Errors
    ///
    /// Returns [`ResearchError`] on incompatible provider flags, `--no-paid`,
    /// missing credentials, or upstream execution failure/timeout.
    pub async fn research(
        &self,
        request: ResearchRequest,
        paid: PaidMode,
    ) -> Result<ResearchResult, ResearchError> {
        validate_research_flags(&request)?;
        match request.provider {
            ResearchProvider::Exa => {
                let req = ExaAgentRunRequest::new(request.query)
                    .maybe_effort(request.effort)
                    .maybe_system_prompt(request.system_prompt)
                    .maybe_output_schema(request.output_schema)
                    .with_poll(request.poll);
                self.exa_agent_run(req, paid).await
            }
            ResearchProvider::Perplexity => {
                let mut req = PerplexityAsyncSonarRequest::new(request.query)
                    .maybe_system_prompt(request.system_prompt)
                    .with_poll(request.poll);
                if let Some(model) = request.model {
                    req.model = model;
                }
                self.perplexity_async_sonar(req, paid).await
            }
            ResearchProvider::Parallel => match request.mode.unwrap_or_default() {
                ParallelResearchMode::Task => {
                    let mut req =
                        ParallelTaskRunRequest::new(request.query).with_poll(request.poll);
                    if let Some(processor) = request.processor {
                        req.processor = processor;
                    }
                    self.parallel_task_run(req, paid).await
                }
                ParallelResearchMode::Response => {
                    let mut req = ParallelResponseRequest::new(request.query)
                        .maybe_instructions(request.system_prompt)
                        .with_timeout(request.poll.timeout);
                    if let Some(model) = request.model {
                        req.model = model;
                    }
                    self.parallel_response(req, paid).await
                }
                ParallelResearchMode::FindAll => {
                    let mut req = ParallelFindAllRequest::new(request.query)
                        .maybe_candidate_category(request.candidate_category)
                        .with_match_conditions(request.match_conditions)
                        .with_poll(request.poll);
                    if let Some(generator) = request.processor {
                        req.generator = generator;
                    }
                    if let Some(limit) = request.match_limit {
                        req.match_limit = limit;
                    }
                    self.parallel_findall_run(req, paid).await
                }
            },
        }
    }
}

fn has_findall_flags(request: &ResearchRequest) -> bool {
    request.candidate_category.is_some()
        || !request.match_conditions.is_empty()
        || request.match_limit.is_some()
}

fn validate_research_flags(request: &ResearchRequest) -> Result<(), ResearchError> {
    let findall_set = has_findall_flags(request);
    let rejected = match request.provider {
        ResearchProvider::Exa => find_first_rejection(&[
            (
                request.mode.is_some(),
                "`--mode` is only supported for `parallel`",
            ),
            (
                request.model.is_some(),
                "`--model` is not supported for `exa`",
            ),
            (
                request.processor.is_some(),
                "`--processor` is only supported for `parallel` task or findall mode",
            ),
            (
                findall_set,
                "`--entity-type`, `--match-condition`, and `--match-limit` are only supported for `parallel` findall mode",
            ),
        ]),
        ResearchProvider::Perplexity => find_first_rejection(&[
            (
                request.mode.is_some(),
                "`--mode` is only supported for `parallel`",
            ),
            (
                request.effort.is_some(),
                "`--effort` is only supported for `exa`",
            ),
            (
                request.processor.is_some(),
                "`--processor` is only supported for `parallel` task or findall mode",
            ),
            (
                request.output_schema.is_some(),
                "`--output-schema` is only supported for `exa`",
            ),
            (
                findall_set,
                "`--entity-type`, `--match-condition`, and `--match-limit` are only supported for `parallel` findall mode",
            ),
        ]),
        ResearchProvider::Parallel => {
            validate_parallel_flags(request.mode.unwrap_or_default(), request)
        }
    };
    rejected.map_or(Ok(()), |msg| {
        Err(ResearchError::InvalidInput(msg.to_owned()))
    })
}

fn validate_parallel_flags(
    mode: ParallelResearchMode,
    request: &ResearchRequest,
) -> Option<&'static str> {
    let findall_set = has_findall_flags(request);
    match mode {
        ParallelResearchMode::Task => find_first_rejection(&[
            (
                request.effort.is_some(),
                "`--effort` is only supported for `exa`",
            ),
            (
                request.model.is_some(),
                "`--model` is only supported for `perplexity` or `parallel` response mode",
            ),
            (
                request.system_prompt.is_some(),
                "`--system-prompt` is not supported for `parallel` task mode",
            ),
            (
                request.output_schema.is_some(),
                "`--output-schema` is only supported for `exa`",
            ),
            (
                findall_set,
                "`--entity-type`, `--match-condition`, and `--match-limit` are only supported for `parallel` findall mode",
            ),
        ]),
        ParallelResearchMode::Response => find_first_rejection(&[
            (
                request.effort.is_some(),
                "`--effort` is only supported for `exa`",
            ),
            (
                request.processor.is_some(),
                "`--processor` is only supported for `parallel` task or findall mode",
            ),
            (
                request.output_schema.is_some(),
                "`--output-schema` is only supported for `exa`",
            ),
            (
                findall_set,
                "`--entity-type`, `--match-condition`, and `--match-limit` are only supported for `parallel` findall mode",
            ),
        ]),
        ParallelResearchMode::FindAll => find_first_rejection(&[
            (
                request.effort.is_some(),
                "`--effort` is only supported for `exa`",
            ),
            (
                request.model.is_some(),
                "`--model` is only supported for `perplexity` or `parallel` response mode",
            ),
            (
                request.system_prompt.is_some(),
                "`--system-prompt` is not supported for `parallel` findall mode",
            ),
            (
                request.output_schema.is_some(),
                "`--output-schema` is only supported for `exa`",
            ),
        ]),
    }
}

fn find_first_rejection(checks: &[(bool, &'static str)]) -> Option<&'static str> {
    checks.iter().find_map(|&(bad, msg)| bad.then_some(msg))
}
