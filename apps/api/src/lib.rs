//! Biblioteca do app. `main.rs` só chama `run`; os testes em `tests/` importam daqui.

pub mod adapters;
pub mod application;
pub mod domain;
pub mod infra;

use application::error::AppError;
use infra::config::{Config, Mode};

/// Lê `MODE` e entra no modo escolhido (`http`, `worker` ou `cli`).
/// `messaging-agent-bridge connector` é o conector do Orca Messenger Relay (stdin/stdout).
pub async fn run() -> Result<(), AppError> {
    if std::env::args().nth(1).as_deref() == Some("connector") {
        return adapters::connector::bootstrap().await;
    }

    let config = Config::from_env()?;
    tracing::info!(mode = ?config.mode, "iniciando");

    match config.mode {
        Mode::Http => adapters::http::bootstrap(&config).await,
        Mode::Worker => adapters::worker::bootstrap(&config).await,
        Mode::Cli => adapters::cli::bootstrap(&config).await,
    }
}
