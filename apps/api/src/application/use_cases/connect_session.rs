use std::sync::Arc;

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;

/// Caso de uso: iniciar a conexão com o WhatsApp.
pub struct ConnectSessionUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
}

impl<P: WhatsAppSessionPort> ConnectSessionUseCase<P> {
    pub fn new(session: Arc<P>) -> Self {
        Self { session }
    }

    pub async fn execute(&self) -> Result<(), AppError> {
        self.session.connect().await
    }
}
