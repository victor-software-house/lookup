//! `lookup auth` subcommands (`set`, `status`, `delete`, `login`, `logout`).

use std::io::{self, Write as _};
use std::sync::Arc;

use anyhow::Result;
use ctl_core::prelude::*;
use lookup_core::config::Config;
use lookup_core::credentials::github::GitHubAuth;
use lookup_core::credentials::{ProviderKey, SecretBroker};

use super::{command_error, run_async};
use crate::output::{AuthStatusOutput, CommandOutput, StatusOutput};

/// Subcommands under `lookup auth`.
#[derive(Debug, Subcommand)]
pub enum AuthAction {
    /// Store a provider API key or GitHub PAT in the native OS keystore (reads
    /// the key from stdin so secrets never appear on the command line).
    Set {
        /// Provider name (`exa`, `perplexity`, `firecrawl`, `parallel`,
        /// `typesafe`, or `github`).
        provider: ProviderKey,
    },
    /// Show configured status and credential source for every provider and
    /// GitHub without revealing any secret values.
    Status {
        /// Optional GitHub hostname to inspect (defaults to `[github].host`).
        #[arg(long)]
        host: Option<String>,
    },
    /// Remove a stored provider API key or GitHub PAT from the native OS
    /// keystore.
    Delete {
        /// Provider name (`exa`, `perplexity`, `firecrawl`, `parallel`,
        /// `typesafe`, or `github`).
        provider: ProviderKey,
    },
    /// Authenticate interactively with an OAuth provider (for example GitHub
    /// App Device Flow).
    Login {
        /// OAuth provider to authenticate against.
        #[command(subcommand)]
        provider: AuthLoginProvider,
    },
    /// Remove a stored OAuth session from the native OS keystore.
    Logout {
        /// OAuth provider session to remove.
        #[command(subcommand)]
        provider: AuthLogoutProvider,
    },
}

/// Supported OAuth providers for `lookup auth login`.
#[derive(Debug, Subcommand)]
pub enum AuthLoginProvider {
    /// Sign in to GitHub via GitHub App OAuth Device Flow (`RFC 8628`).
    #[command(name = "github")]
    GitHub {
        /// GitHub hostname (defaults to `[github].host`, typically
        /// `github.com`).
        #[arg(long)]
        host: Option<String>,
        /// Override GitHub App `client_id` (overrides `LOOKUP_GITHUB_CLIENT_ID`
        /// and `[github].oauth_client_id`).
        #[arg(long)]
        client_id: Option<String>,
    },
}

/// Supported OAuth providers for `lookup auth logout`.
#[derive(Debug, Subcommand)]
pub enum AuthLogoutProvider {
    /// Remove the stored GitHub App OAuth session from the OS keystore.
    #[command(name = "github")]
    GitHub {
        /// GitHub hostname (defaults to `[github].host`, typically
        /// `github.com`).
        #[arg(long)]
        host: Option<String>,
    },
}

pub(super) fn run_auth(action: &AuthAction, config: &Config) -> Result<CommandOutput> {
    let broker = Arc::new(SecretBroker::new(&config.secrets));
    match action {
        AuthAction::Set { provider } => {
            let backend = run_async(async {
                broker
                    .set_secret_from_reader(*provider, io::stdin().lock())
                    .await
                    .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))
            })?;
            Ok(CommandOutput::Message(StatusOutput {
                status: format!("stored {} key in {backend}", provider.as_str()),
                path: None,
            }))
        }
        AuthAction::Status { host } => {
            let github_auth = GitHubAuth::new(config.github.clone(), Arc::clone(&broker))
                .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))?;
            let (providers, github) = run_async(async {
                let providers = broker.status().await;
                let github = github_auth.status(host.as_deref()).await;
                Ok((providers, github))
            })?;
            Ok(CommandOutput::AuthStatus(AuthStatusOutput {
                providers,
                github: Some(github),
            }))
        }
        AuthAction::Delete { provider } => {
            let deleted = run_async(async {
                broker
                    .delete_secret(*provider)
                    .await
                    .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))
            })?;
            let status = if deleted {
                format!("deleted {} key", provider.as_str())
            } else {
                format!("no stored {} key found", provider.as_str())
            };
            Ok(CommandOutput::Message(StatusOutput { status, path: None }))
        }
        AuthAction::Login {
            provider: AuthLoginProvider::GitHub { host, client_id },
        } => {
            let github_auth = GitHubAuth::new(config.github.clone(), Arc::clone(&broker))
                .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))?;
            let session = run_async(async {
                github_auth
                    .login_device_flow(host.as_deref(), client_id.as_deref(), |prompt| {
                        let mut err = io::stderr().lock();
                        let _ = writeln!(
                            err,
                            "Open {} and enter one-time code: {}",
                            prompt.verification_uri, prompt.user_code
                        );
                    })
                    .await
                    .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))
            })?;
            Ok(CommandOutput::Message(StatusOutput {
                status: format!("authenticated github ({}) via device flow", session.host),
                path: None,
            }))
        }
        AuthAction::Logout {
            provider: AuthLogoutProvider::GitHub { host },
        } => {
            let github_auth = GitHubAuth::new(config.github.clone(), Arc::clone(&broker))
                .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))?;
            let removed = run_async(async {
                github_auth
                    .logout(host.as_deref())
                    .await
                    .map_err(|err| command_error("auth_error".to_owned(), err.to_string()))
            })?;
            let target = host.as_deref().unwrap_or(config.github.host.as_str());
            let status = if removed {
                format!("removed github OAuth session for {target}")
            } else {
                format!("no stored github OAuth session found for {target}")
            };
            Ok(CommandOutput::Message(StatusOutput { status, path: None }))
        }
    }
}
