//! Biblioteca do app. `main.rs` só chama `run`; os testes em `tests/` importam daqui.

pub mod adapters;
pub mod application;
pub mod domain;
pub mod infra;

use application::error::AppError;
use infra::config::{Config, Mode};

/// Lê `MODE` e entra no modo escolhido (`http`, `worker` ou `cli`).
pub async fn run() -> Result<(), AppError> {
    let config = Config::from_env()?;
    tracing::info!(mode = ?config.mode, "iniciando");

    match config.mode {
        Mode::Http => adapters::http::bootstrap(&config).await,
        Mode::Worker => adapters::worker::bootstrap(&config).await,
        Mode::Cli => adapters::cli::bootstrap(&config).await,
    }
}
