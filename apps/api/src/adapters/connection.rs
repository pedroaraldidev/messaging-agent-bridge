//! Espera a sessão do WhatsApp ficar conectada. Usado pelos modos que precisam dela pronta.

use std::time::Duration;

use tokio::time::Instant;

use crate::application::error::AppError;
use crate::application::use_cases::get_session_status::GetSessionStatusUseCase;
use crate::domain::session::SessionState;
use crate::infra::whatsapp::WhatsAppRustSession;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Espera a conexão. Falha se a sessão precisar de pareamento ou se o tempo acabar.
pub async fn wait_until_connected(
    status: &GetSessionStatusUseCase<WhatsAppRustSession>,
) -> Result<(), AppError> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        let snapshot = status.execute().await?;
        match snapshot.state {
            SessionState::Connected => return Ok(()),
            SessionState::AwaitingPairing => {
                return Err(AppError::Whatsapp(
                    "sessão sem pareamento: rode MODE=cli e escaneie o QR antes".into(),
                ));
            }
            SessionState::Disconnected => {}
        }
        if Instant::now() >= deadline {
            return Err(AppError::Whatsapp(
                "tempo esgotado esperando a conexão".into(),
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}
