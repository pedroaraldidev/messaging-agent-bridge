use std::sync::Arc;

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;

/// Caso de uso: enviar uma mensagem de texto. Só envia com a sessão conectada.
pub struct SendTextUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
}

impl<P: WhatsAppSessionPort> SendTextUseCase<P> {
    pub fn new(session: Arc<P>) -> Self {
        Self { session }
    }

    pub async fn execute(&self, chat: &str, text: &str) -> Result<String, AppError> {
        if text.trim().is_empty() {
            return Err(AppError::Whatsapp("mensagem vazia".into()));
        }
        let snapshot = self.session.snapshot().await?;
        if !snapshot.state.can_send() {
            return Err(AppError::Whatsapp(
                "sessão não conectada: não dá para enviar".into(),
            ));
        }
        self.session.send_text(chat, text).await
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tokio::sync::broadcast;

    use super::*;
    use crate::domain::message::IncomingMessage;
    use crate::domain::session::{SessionSnapshot, SessionState};

    struct FakeSession {
        state: SessionState,
    }

    #[async_trait]
    impl WhatsAppSessionPort for FakeSession {
        async fn connect(&self) -> Result<(), AppError> {
            Ok(())
        }

        async fn snapshot(&self) -> Result<SessionSnapshot, AppError> {
            Ok(SessionSnapshot {
                state: self.state,
                pairing_code: None,
            })
        }

        fn incoming(&self) -> broadcast::Receiver<IncomingMessage> {
            broadcast::channel(1).1
        }

        async fn send_text(&self, _chat: &str, _text: &str) -> Result<String, AppError> {
            Ok("ID1".into())
        }
    }

    #[tokio::test]
    async fn sends_when_connected() {
        let use_case = SendTextUseCase::new(Arc::new(FakeSession {
            state: SessionState::Connected,
        }));
        assert!(use_case.execute("5511@lid", "oi").await.is_ok());
    }

    #[tokio::test]
    async fn refuses_when_not_connected() {
        let use_case = SendTextUseCase::new(Arc::new(FakeSession {
            state: SessionState::Disconnected,
        }));
        assert!(use_case.execute("5511@lid", "oi").await.is_err());
    }

    #[tokio::test]
    async fn refuses_empty_text() {
        let use_case = SendTextUseCase::new(Arc::new(FakeSession {
            state: SessionState::Connected,
        }));
        assert!(use_case.execute("5511@lid", "   ").await.is_err());
    }
}
