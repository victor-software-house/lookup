//! Bounded async research SDK helpers on [`LookupClient`] for Exa
//! `/agent/runs`, Perplexity `/v1/async/sonar`, Parallel `/v1/tasks/runs`, and
//! Parallel `/v1/responses`.

use super::LookupClient;
use crate::{
    cache::PaidMode,
    providers::research::{
        ExaAgentRunRequest, ExaAgentRunResult, ParallelResponseRequest, ParallelResponseResult,
        ParallelTaskRunRequest, ParallelTaskRunResult, PerplexityAsyncSonarRequest,
        PerplexityAsyncSonarResult, ResearchError, run_exa_agent, run_parallel_response,
        run_parallel_task, run_perplexity_async_sonar,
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
    ) -> Result<ExaAgentRunResult, ResearchError> {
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
    ) -> Result<PerplexityAsyncSonarResult, ResearchError> {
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
    ) -> Result<ParallelTaskRunResult, ResearchError> {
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
    ) -> Result<ParallelResponseResult, ResearchError> {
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
}
