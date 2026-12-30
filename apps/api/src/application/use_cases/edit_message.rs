//! Editar e apagar para todos as mensagens enviadas por este número, dentro das janelas do
//! WhatsApp.

use std::fmt;
use std::sync::Arc;

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;
use crate::domain::message::{SentKind, SentMessage};

/// O WhatsApp só aceita editar uma mensagem até 15 minutos depois do envio.
pub const EDIT_WINDOW_SECS: i64 = 15 * 60;
/// Apagar para todos vale até cerca de 2 dias e meio depois do envio.
pub const DELETE_WINDOW_SECS: i64 = 60 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageActionError {
    /// Pedido incompleto (chat, id ou texto vazio).
    Invalid(&'static str),
    NotConnected,
    /// O id é de uma mensagem recebida, não enviada por este número.
    NotOwn,
    /// Só mensagens de texto podem ser editadas.
    NotText,
    /// Passou da janela do WhatsApp.
    TooOld {
        action: &'static str,
        limit: &'static str,
        age_secs: i64,
    },
    Whatsapp(String),
}

impl fmt::Display for MessageActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(what) => write!(f, "{what}"),
            Self::NotConnected => write!(f, "sessão não conectada"),
            Self::NotOwn => write!(
                f,
                "essa mensagem foi recebida: só dá para mexer nas enviadas por este número"
            ),
            Self::NotText => write!(f, "só mensagens de texto podem ser editadas"),
            Self::TooOld {
                action,
                limit,
                age_secs,
            } => write!(
                f,
                "fora da janela do WhatsApp: só dá para {action} até {limit} depois do envio, e esta mensagem foi enviada há {}",
                describe_age(*age_secs)
            ),
            Self::Whatsapp(message) => write!(f, "{message}"),
        }
    }
}

fn describe_age(secs: i64) -> String {
    let minutes = secs / 60;
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes < 48 * 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        format!("{} dias", minutes / (24 * 60))
    }
}

impl From<AppError> for MessageActionError {
    fn from(error: AppError) -> Self {
        Self::Whatsapp(error.to_string())
    }
}

/// Resultado de uma edição ou exclusão.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDone {
    /// Id da mensagem editada ou apagada.
    pub id: String,
    /// Conversa para onde o aviso foi (a do envio original, quando conhecida).
    pub chat: String,
    /// Id do aviso de edição ou exclusão que o WhatsApp recebeu.
    pub action_id: String,
    /// `false` quando o bridge não achou a mensagem e não pôde conferir a janela; o WhatsApp
    /// ignora o pedido se ela já tiver passado.
    pub window_checked: bool,
}

pub struct MessageActionsUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
}

impl<P: WhatsAppSessionPort> MessageActionsUseCase<P> {
    pub fn new(session: Arc<P>) -> Self {
        Self { session }
    }

    /// Edita o texto da mensagem `id`. `now` em segundos Unix.
    pub async fn edit(
        &self,
        chat: &str,
        id: &str,
        text: &str,
        now: i64,
    ) -> Result<ActionDone, MessageActionError> {
        if text.trim().is_empty() {
            return Err(MessageActionError::Invalid("texto vazio"));
        }
        let (target, window_checked) = self
            .target(chat, id, now, EDIT_WINDOW_SECS, "editar", "15 min", true)
            .await?;
        let action_id = self.session.edit_text(&target, id, text).await?;
        Ok(ActionDone {
            id: id.to_string(),
            chat: target,
            action_id,
            window_checked,
        })
    }

    /// Apaga para todos a mensagem `id`. `now` em segundos Unix.
    pub async fn delete(
        &self,
        chat: &str,
        id: &str,
        now: i64,
    ) -> Result<ActionDone, MessageActionError> {
        let (target, window_checked) = self
            .target(
                chat,
                id,
                now,
                DELETE_WINDOW_SECS,
                "apagar para todos",
                "2 dias e 12 h",
                false,
            )
            .await?;
        let action_id = self.session.revoke(&target, id).await?;
        Ok(ActionDone {
            id: id.to_string(),
            chat: target,
            action_id,
            window_checked,
        })
    }

    /// Confere o pedido e devolve a conversa para onde mandar o aviso e se a janela foi conferida.
    #[allow(clippy::too_many_arguments)]
    async fn target(
        &self,
        chat: &str,
        id: &str,
        now: i64,
        window: i64,
        action: &'static str,
        limit: &'static str,
        text_only: bool,
    ) -> Result<(String, bool), MessageActionError> {
        let chat = chat.trim();
        let id = id.trim();
        if chat.is_empty() {
            return Err(MessageActionError::Invalid("chat vazio"));
        }
        if id.is_empty() {
            return Err(MessageActionError::Invalid("id vazio"));
        }
        if !self.session.snapshot().await?.state.can_send() {
            return Err(MessageActionError::NotConnected);
        }
        let Some(found) = self.session.find_sent(chat, id).await? else {
            return Ok((chat.to_string(), false));
        };
        check(&found, now, window, action, limit, text_only)?;
        Ok((found.chat, true))
    }
}

fn check(
    found: &SentMessage,
    now: i64,
    window: i64,
    action: &'static str,
    limit: &'static str,
    text_only: bool,
) -> Result<(), MessageActionError> {
    if !found.from_me {
        return Err(MessageActionError::NotOwn);
    }
    if text_only
        && matches!(
            found.kind,
            SentKind::Image | SentKind::Video | SentKind::Interactive
        )
    {
        return Err(MessageActionError::NotText);
    }
    let age_secs = now - found.timestamp;
    if age_secs > window {
        return Err(MessageActionError::TooOld {
            action,
            limit,
            age_secs,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use tokio::sync::broadcast;

    use super::*;
    use crate::domain::message::IncomingMessage;
    use crate::domain::session::{SessionSnapshot, SessionState};

    struct FakeSession {
        state: SessionState,
        found: Option<SentMessage>,
        calls: Mutex<Vec<String>>,
    }

    fn session(found: Option<SentMessage>) -> Arc<FakeSession> {
        Arc::new(FakeSession {
            state: SessionState::Connected,
            found,
            calls: Mutex::new(Vec::new()),
        })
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

        async fn find_sent(&self, _chat: &str, _id: &str) -> Result<Option<SentMessage>, AppError> {
            Ok(self.found.clone())
        }

        async fn edit_text(&self, chat: &str, id: &str, text: &str) -> Result<String, AppError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("edit {chat} {id} {text}"));
            Ok("EDIT".into())
        }

        async fn revoke(&self, chat: &str, id: &str) -> Result<String, AppError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("revoke {chat} {id}"));
            Ok("REVOKE".into())
        }
    }

    fn sent(kind: SentKind, timestamp: i64, from_me: bool) -> Option<SentMessage> {
        Some(SentMessage {
            id: "M1".into(),
            chat: "999@lid".into(),
            timestamp,
            kind,
            from_me,
        })
    }

    #[tokio::test]
    async fn edits_inside_the_window_using_the_original_chat() {
        let fake = session(sent(SentKind::Text, 1000, true));
        let actions = MessageActionsUseCase::new(Arc::clone(&fake));
        let done = actions
            .edit(
                "5511900@s.whatsapp.net",
                "M1",
                "novo",
                1000 + EDIT_WINDOW_SECS,
            )
            .await
            .unwrap();
        assert_eq!(done.chat, "999@lid");
        assert_eq!(done.action_id, "EDIT");
        assert!(done.window_checked);
        assert_eq!(fake.calls.lock().unwrap()[0], "edit 999@lid M1 novo");
    }

    #[tokio::test]
    async fn refuses_edit_after_15_minutes_with_a_clear_error() {
        let actions = MessageActionsUseCase::new(session(sent(SentKind::Unknown, 0, true)));
        let error = actions
            .edit("999@lid", "M1", "novo", EDIT_WINDOW_SECS + 60)
            .await
            .unwrap_err();
        assert!(matches!(error, MessageActionError::TooOld { .. }));
        let text = error.to_string();
        assert!(text.contains("15 min"), "{text}");
        assert!(text.contains("16 min"), "{text}");
    }

    #[tokio::test]
    async fn refuses_images_received_messages_and_bad_requests() {
        let image = MessageActionsUseCase::new(session(sent(SentKind::Image, 0, true)));
        assert_eq!(
            image.edit("999@lid", "M1", "x", 10).await.unwrap_err(),
            MessageActionError::NotText
        );
        assert!(image.delete("999@lid", "M1", 10).await.is_ok());

        let received = MessageActionsUseCase::new(session(sent(SentKind::Text, 0, false)));
        assert_eq!(
            received.delete("999@lid", "M1", 10).await.unwrap_err(),
            MessageActionError::NotOwn
        );

        let any = MessageActionsUseCase::new(session(None));
        assert_eq!(
            any.edit("999@lid", "M1", "  ", 10).await.unwrap_err(),
            MessageActionError::Invalid("texto vazio")
        );
        assert_eq!(
            any.delete(" ", "M1", 10).await.unwrap_err(),
            MessageActionError::Invalid("chat vazio")
        );
        assert_eq!(
            any.delete("999@lid", "", 10).await.unwrap_err(),
            MessageActionError::Invalid("id vazio")
        );
    }

    #[tokio::test]
    async fn unknown_ids_are_tried_on_the_given_chat_without_window_check() {
        let fake = session(None);
        let actions = MessageActionsUseCase::new(Arc::clone(&fake));
        let done = actions
            .delete("5511900@s.whatsapp.net", "OLD", 0)
            .await
            .unwrap();
        assert!(!done.window_checked);
        assert_eq!(done.chat, "5511900@s.whatsapp.net");
        assert_eq!(
            fake.calls.lock().unwrap()[0],
            "revoke 5511900@s.whatsapp.net OLD"
        );
    }

    #[tokio::test]
    async fn delete_window_is_two_and_a_half_days_and_needs_a_connection() {
        let old = MessageActionsUseCase::new(session(sent(SentKind::Text, 0, true)));
        let error = old
            .delete("999@lid", "M1", DELETE_WINDOW_SECS + 1)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("2 dias"), "{error}");

        let offline = MessageActionsUseCase::new(Arc::new(FakeSession {
            state: SessionState::Disconnected,
            found: None,
            calls: Mutex::new(Vec::new()),
        }));
        assert_eq!(
            offline.delete("999@lid", "M1", 0).await.unwrap_err(),
            MessageActionError::NotConnected
        );
    }

    #[test]
    fn ages_are_described_in_minutes_hours_or_days() {
        assert_eq!(describe_age(16 * 60), "16 min");
        assert_eq!(describe_age(3 * 3600 + 120), "3 h 2 min");
        assert_eq!(describe_age(4 * 86400), "4 dias");
    }
}
