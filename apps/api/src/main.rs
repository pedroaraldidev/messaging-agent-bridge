//! Ponto de entrada. Só inicia o log e chama `run`; a composição fica na biblioteca.

use messaging_agent_bridge::{application::error::AppError, run};

#[tokio::main]
async fn main() -> Result<(), AppError> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    run().await
}
