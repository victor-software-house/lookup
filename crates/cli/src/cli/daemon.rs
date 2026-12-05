//! `lookup daemon` subcommands (`serve`, `install`, `uninstall`).

use std::path::PathBuf;

use anyhow::Result;
use ctl_core::prelude::*;
use lookup_core::cache::resolve_cache_root;
use lookup_core::config::Config;
use lookup_core::daemon::{
    DaemonBind, default_socket_path, install_service, serve_daemon_with_config, uninstall_service,
};
use unixd::os::shutdown::Shutdown;

use super::{command_error, run_async};
use crate::output::{CommandOutput, StatusOutput};

/// Subcommands under `lookup daemon`.
#[derive(Debug, Subcommand)]
pub enum DaemonAction {
    /// Serve `lookup` RPC requests over a per-user Unix socket.
    Serve {
        /// Adopt a socket-activated listener from `launchd` or `systemd
        /// --user`.
        #[arg(long)]
        activated: bool,
        /// Explicit Unix socket path when running in managed mode.
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Install the user service unit (`launchd` or `systemd --user`).
    Install,
    /// Remove the user service unit.
    Uninstall,
}

pub(super) fn run_daemon(action: &DaemonAction, config: &Config) -> Result<CommandOutput> {
    match action {
        DaemonAction::Serve { activated, socket } => {
            let root = resolve_cache_root().ok_or_else(|| {
                command_error(
                    "cache_error".to_owned(),
                    "cannot determine per-user cache directory".to_owned(),
                )
            })?;
            let bind = if *activated {
                DaemonBind::Activated
            } else {
                DaemonBind::Managed(socket.clone().unwrap_or_else(default_socket_path))
            };
            let shutdown = Shutdown::new();
            run_async(async {
                serve_daemon_with_config(bind, &root, config, &shutdown)
                    .await
                    .map_err(|err| command_error("daemon_error".to_owned(), err.to_string()))
            })?;
            Ok(CommandOutput::Message(StatusOutput {
                status: "stopped".to_owned(),
                path: None,
            }))
        }
        DaemonAction::Install => {
            let socket = install_service()
                .map_err(|err| command_error("daemon_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::Message(StatusOutput {
                status: "installed".to_owned(),
                path: Some(socket.display().to_string()),
            }))
        }
        DaemonAction::Uninstall => {
            uninstall_service()
                .map_err(|err| command_error("daemon_error".to_owned(), err.to_string()))?;
            Ok(CommandOutput::Message(StatusOutput {
                status: "uninstalled".to_owned(),
                path: None,
            }))
        }
    }
}
