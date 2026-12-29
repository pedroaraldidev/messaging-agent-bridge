//! Confirmação de leitura: guarda as mensagens recebidas ainda não lidas e manda os tiques azuis
//! de uma conversa quando o bot responde nela ou quando um agente pede.

use std::sync::{Arc, Mutex};

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;
use crate::domain::chat::{is_private_chat, phone_digits};
use crate::domain::message::IncomingMessage;

/// Quantas mensagens pendentes ficam guardadas; as mais antigas saem primeiro.
const MAX_PENDING: usize = 2000;

/// Mensagem recebida que ainda não foi marcada como lida.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    id: String,
    /// Conversa como chegou (`…@lid`, `…@s.whatsapp.net` ou `…@g.us`).
    chat: String,
    /// Em grupo, quem mandou (vai no recibo).
    sender: Option<String>,
    /// Chaves pelas quais a conversa pode ser pedida (telefone e LID numa conversa privada).
    keys: Vec<String>,
}

/// Recibos a mandar para uma conversa (e um remetente, em grupo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadBatch {
    pub chat: String,
    pub sender: Option<String>,
    pub ids: Vec<String>,
}

/// Chave de uma conversa: privada pelos dígitos (o mesmo contato com `@lid` ou
/// `@s.whatsapp.net` e com ou sem aparelho), grupo pelo JID inteiro.
fn chat_key(chat: &str) -> String {
    if is_private_chat(chat) {
        format!("p:{}", phone_digits(chat))
    } else {
        format!("c:{chat}")
    }
}

/// Mensagens recebidas ainda não lidas, por conversa.
#[derive(Default)]
pub struct ReadTracker {
    pending: Mutex<Vec<Pending>>,
}

impl ReadTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Guarda uma mensagem recebida até ela ser marcada como lida.
    pub fn remember(&self, message: &IncomingMessage) {
        let private = is_private_chat(&message.chat);
        let mut keys = vec![chat_key(&message.chat)];
        if private && let Some(phone) = message.sender_phone.as_deref() {
            let key = format!("p:{phone}");
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        let entry = Pending {
            id: message.id.clone(),
            chat: message.chat.clone(),
            sender: (!private).then(|| message.sender.clone()),
            keys,
        };
        if let Ok(mut pending) = self.pending.lock() {
            if pending
                .iter()
                .any(|p| p.id == entry.id && p.chat == entry.chat)
            {
                return;
            }
            if pending.len() == MAX_PENDING {
                pending.remove(0);
            }
            pending.push(entry);
        }
    }

    /// Tira as mensagens pendentes da conversa `chat` (todas, ou só `ids`), agrupadas por recibo.
    pub fn take(&self, chat: &str, ids: Option<&[String]>) -> Vec<ReadBatch> {
        group(self.take_pending(chat, ids))
    }

    fn take_pending(&self, chat: &str, ids: Option<&[String]>) -> Vec<Pending> {
        let key = chat_key(chat);
        let Ok(mut pending) = self.pending.lock() else {
            return Vec::new();
        };
        let mut taken = Vec::new();
        pending.retain(|p| {
            let wanted = p.keys.contains(&key) && ids.is_none_or(|ids| ids.contains(&p.id));
            if wanted {
                taken.push(p.clone());
            }
            !wanted
        });
        taken
    }

    /// Devolve mensagens cujo recibo não foi enviado, para tentar de novo depois.
    fn restore(&self, entries: impl IntoIterator<Item = Pending>) {
        if let Ok(mut pending) = self.pending.lock() {
            for entry in entries {
                if !pending
                    .iter()
                    .any(|p| p.id == entry.id && p.chat == entry.chat)
                {
                    pending.push(entry);
                }
            }
        }
    }

    /// Quantas mensagens estão pendentes (para testes e logs).
    pub fn len(&self) -> usize {
        self.pending.lock().map(|p| p.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Junta as mensagens que vão no mesmo recibo: mesma conversa e mesmo remetente.
fn group(entries: Vec<Pending>) -> Vec<ReadBatch> {
    let mut batches: Vec<ReadBatch> = Vec::new();
    for entry in entries {
        match batches
            .iter_mut()
            .find(|b| b.chat == entry.chat && b.sender == entry.sender)
        {
            Some(batch) => batch.ids.push(entry.id),
            None => batches.push(ReadBatch {
                chat: entry.chat,
                sender: entry.sender,
                ids: vec![entry.id],
            }),
        }
    }
    batches
}

/// Caso de uso: marcar como lidas as mensagens de uma conversa.
pub struct MarkReadUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
    tracker: Arc<ReadTracker>,
}

impl<P: WhatsAppSessionPort> MarkReadUseCase<P> {
    pub fn new(session: Arc<P>, tracker: Arc<ReadTracker>) -> Self {
        Self { session, tracker }
    }

    pub fn tracker(&self) -> &Arc<ReadTracker> {
        &self.tracker
    }

    /// Marca como lidas as pendentes de `chat` (ou só `ids`). Ids pedidos que o bridge não viu
    /// chegar (por exemplo, antes de ele subir) vão num recibo para `chat` com `sender`.
    /// Devolve quantas mensagens foram marcadas.
    pub async fn execute(
        &self,
        chat: &str,
        ids: Option<&[String]>,
        sender: Option<&str>,
    ) -> Result<usize, AppError> {
        let taken = self.tracker.take_pending(chat, ids);
        let mut batches = group(taken.clone());
        if let Some(ids) = ids {
            let known: Vec<&String> = batches.iter().flat_map(|b| &b.ids).collect();
            let unknown: Vec<String> = ids
                .iter()
                .filter(|id| !id.trim().is_empty() && !known.contains(id))
                .cloned()
                .collect();
            if !unknown.is_empty() {
                batches.push(ReadBatch {
                    chat: chat.to_string(),
                    sender: sender.map(str::to_string),
                    ids: unknown,
                });
            }
        }
        let mut marked = 0;
        let mut failure = None;
        for batch in batches {
            match self
                .session
                .mark_read(&batch.chat, batch.sender.as_deref(), &batch.ids)
                .await
            {
                Ok(()) => marked += batch.ids.len(),
                Err(error) => {
                    // Só as que o bridge viu chegar voltam; ids avulsos o agente pede de novo.
                    self.tracker.restore(
                        taken
                            .iter()
                            .filter(|p| p.chat == batch.chat && p.sender == batch.sender)
                            .cloned(),
                    );
                    failure = Some(error);
                }
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(marked),
        }
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tokio::sync::broadcast;

    use super::*;
    use crate::domain::message::Content;
    use crate::domain::session::{SessionSnapshot, SessionState};

    type Call = (String, Option<String>, Vec<String>);

    #[derive(Default)]
    struct FakeSession {
        calls: Mutex<Vec<Call>>,
        fail: bool,
    }

    #[async_trait]
    impl WhatsAppSessionPort for FakeSession {
        async fn connect(&self) -> Result<(), AppError> {
            Ok(())
        }

        async fn snapshot(&self) -> Result<SessionSnapshot, AppError> {
            Ok(SessionSnapshot {
                state: SessionState::Connected,
                pairing_code: None,
            })
        }

        fn incoming(&self) -> broadcast::Receiver<IncomingMessage> {
            broadcast::channel(1).1
        }

        async fn send_text(&self, _chat: &str, _text: &str) -> Result<String, AppError> {
            Ok("ID1".into())
        }

        async fn mark_read(
            &self,
            chat: &str,
            sender: Option<&str>,
            ids: &[String],
        ) -> Result<(), AppError> {
            if self.fail {
                return Err(AppError::Whatsapp("falhou".into()));
            }
            self.calls.lock().unwrap().push((
                chat.to_string(),
                sender.map(str::to_string),
                ids.to_vec(),
            ));
            Ok(())
        }
    }

    fn message(id: &str, chat: &str, sender: &str, phone: Option<&str>) -> IncomingMessage {
        IncomingMessage {
            id: id.into(),
            chat: chat.into(),
            sender: sender.into(),
            sender_phone: phone.map(str::to_string),
            sender_name: None,
            timestamp: 0,
            content: Content::Text("oi".into()),
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn lid_chat_is_found_by_phone_and_by_lid() {
        let tracker = ReadTracker::new();
        tracker.remember(&message("A", "999@lid", "999@lid", Some("5511900")));
        tracker.remember(&message("B", "999@lid", "999@lid", Some("5511900")));
        let batches = tracker.take("5511900@s.whatsapp.net", None);
        assert_eq!(
            batches,
            vec![ReadBatch {
                chat: "999@lid".into(),
                sender: None,
                ids: ids(&["A", "B"]),
            }]
        );
        assert!(tracker.is_empty());

        tracker.remember(&message("C", "999@lid", "999@lid", Some("5511900")));
        assert_eq!(tracker.take("999:12@lid", None)[0].ids, ids(&["C"]));
    }

    #[test]
    fn phone_chat_is_found_with_or_without_device() {
        let tracker = ReadTracker::new();
        tracker.remember(&message(
            "A",
            "5511900@s.whatsapp.net",
            "5511900@s.whatsapp.net",
            Some("5511900"),
        ));
        assert!(tracker.take("5511901@s.whatsapp.net", None).is_empty());
        assert_eq!(tracker.take("5511900:3@s.whatsapp.net", None).len(), 1);
    }

    #[test]
    fn group_receipts_go_per_sender_and_only_for_that_group() {
        let tracker = ReadTracker::new();
        tracker.remember(&message("A", "123@g.us", "1@lid", None));
        tracker.remember(&message("B", "123@g.us", "2@lid", None));
        tracker.remember(&message("C", "123@g.us", "1@lid", None));
        tracker.remember(&message("D", "456@g.us", "1@lid", None));
        tracker.remember(&message("A", "123@g.us", "1@lid", None));
        let batches = tracker.take("123@g.us", None);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].sender.as_deref(), Some("1@lid"));
        assert_eq!(batches[0].ids, ids(&["A", "C"]));
        assert_eq!(batches[1].ids, ids(&["B"]));
        assert_eq!(tracker.len(), 1);
    }

    #[test]
    fn only_the_asked_ids_are_taken() {
        let tracker = ReadTracker::new();
        tracker.remember(&message("A", "9@lid", "9@lid", None));
        tracker.remember(&message("B", "9@lid", "9@lid", None));
        let batches = tracker.take("9@lid", Some(&ids(&["B"])));
        assert_eq!(batches[0].ids, ids(&["B"]));
        assert_eq!(tracker.len(), 1);
    }

    #[test]
    fn oldest_pending_is_dropped_when_full() {
        let tracker = ReadTracker::new();
        for n in 0..=MAX_PENDING {
            tracker.remember(&message(&n.to_string(), "9@lid", "9@lid", None));
        }
        assert_eq!(tracker.len(), MAX_PENDING);
        let batches = tracker.take("9@lid", Some(&ids(&["0"])));
        assert!(batches.is_empty());
    }

    #[tokio::test]
    async fn marks_pending_and_unknown_ids() {
        let session = Arc::new(FakeSession::default());
        let tracker = Arc::new(ReadTracker::new());
        tracker.remember(&message("A", "123@g.us", "1@lid", None));
        let use_case = MarkReadUseCase::new(Arc::clone(&session), Arc::clone(&tracker));
        let asked = ids(&["A", "X", " "]);
        let marked = use_case
            .execute("123@g.us", Some(&asked), Some("2@lid"))
            .await
            .unwrap();
        assert_eq!(marked, 2);
        let calls = session.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![
                ("123@g.us".into(), Some("1@lid".into()), ids(&["A"])),
                ("123@g.us".into(), Some("2@lid".into()), ids(&["X"])),
            ]
        );
        assert_eq!(use_case.execute("123@g.us", None, None).await.unwrap(), 0);
        assert!(use_case.tracker().is_empty());
    }

    #[tokio::test]
    async fn failed_receipts_stay_pending() {
        let session = Arc::new(FakeSession {
            fail: true,
            ..FakeSession::default()
        });
        let tracker = Arc::new(ReadTracker::new());
        tracker.remember(&message("A", "9@lid", "9@lid", Some("5511")));
        let use_case = MarkReadUseCase::new(session, Arc::clone(&tracker));
        assert!(
            use_case
                .execute("5511@s.whatsapp.net", None, None)
                .await
                .is_err()
        );
        assert_eq!(tracker.len(), 1);
        assert_eq!(
            tracker.take("5511@s.whatsapp.net", None)[0].ids,
            ids(&["A"])
        );
    }
}
