use std::sync::Arc;

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;
use crate::domain::session::SessionSnapshot;

/// Caso de uso: consultar o estado da sessão. Um `execute()`, como no atlas-idp.
pub struct GetSessionStatusUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
}

impl<P: WhatsAppSessionPort> GetSessionStatusUseCase<P> {
    pub fn new(session: Arc<P>) -> Self {
        Self { session }
    }

    pub async fn execute(&self) -> Result<SessionSnapshot, AppError> {
        self.session.snapshot().await
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::domain::session::SessionState;

    struct FakeSession(SessionSnapshot);

    #[async_trait]
    impl WhatsAppSessionPort for FakeSession {
        async fn connect(&self) -> Result<(), AppError> {
            Ok(())
        }

        async fn snapshot(&self) -> Result<SessionSnapshot, AppError> {
            Ok(self.0.clone())
        }

        async fn send_text(&self, _chat: &str, _text: &str) -> Result<String, AppError> {
            Ok("ID1".into())
        }

        fn incoming(
            &self,
        ) -> tokio::sync::broadcast::Receiver<crate::domain::message::IncomingMessage> {
            tokio::sync::broadcast::channel(1).1
        }
    }

    #[tokio::test]
    async fn returns_the_snapshot_from_the_port() {
        let fake = FakeSession(SessionSnapshot {
            state: SessionState::AwaitingPairing,
            pairing_code: Some("qr-code".into()),
        });
        let use_case = GetSessionStatusUseCase::new(Arc::new(fake));
        let snapshot = use_case.execute().await.unwrap();
        assert_eq!(snapshot.state, SessionState::AwaitingPairing);
        assert_eq!(snapshot.pairing_code.as_deref(), Some("qr-code"));
    }
}
