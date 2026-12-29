use std::sync::Arc;

use tokio::sync::broadcast;

use crate::application::ports::WhatsAppSessionPort;
use crate::domain::message::IncomingMessage;

/// Caso de uso: receber mensagens de texto. Um `execute()`, como no atlas-idp.
pub struct ReceiveMessagesUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
}

impl<P: WhatsAppSessionPort> ReceiveMessagesUseCase<P> {
    pub fn new(session: Arc<P>) -> Self {
        Self { session }
    }

    pub fn execute(&self) -> broadcast::Receiver<IncomingMessage> {
        self.session.incoming()
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::application::error::AppError;
    use crate::domain::message::Content;
    use crate::domain::session::SessionSnapshot;

    struct FakeSession(broadcast::Sender<IncomingMessage>);

    #[async_trait]
    impl WhatsAppSessionPort for FakeSession {
        async fn connect(&self) -> Result<(), AppError> {
            Ok(())
        }

        async fn snapshot(&self) -> Result<SessionSnapshot, AppError> {
            Ok(SessionSnapshot::disconnected())
        }

        fn incoming(&self) -> broadcast::Receiver<IncomingMessage> {
            self.0.subscribe()
        }

        async fn send_text(&self, _chat: &str, _text: &str) -> Result<String, AppError> {
            Ok("ID1".into())
        }
    }

    #[tokio::test]
    async fn delivers_messages_sent_after_subscribing() {
        let (tx, _) = broadcast::channel(8);
        let use_case = ReceiveMessagesUseCase::new(Arc::new(FakeSession(tx.clone())));
        let mut received = use_case.execute();

        let message = IncomingMessage {
            id: "ABC1".into(),
            chat: "5511999000002@s.whatsapp.net".into(),
            sender: "5511999000002@s.whatsapp.net".into(),
            sender_phone: None,
            sender_name: None,
            timestamp: 1_765_190_400,
            content: Content::Text("oi".into()),
        };
        tx.send(message.clone()).unwrap();

        assert_eq!(received.recv().await.unwrap(), message);
    }
}
