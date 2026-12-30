//! Mensagens enviadas pelo bridge, guardadas em `sent-messages.json` ao lado da sessão para
//! editar e apagar depois, mesmo que o bridge reinicie. Só o id, a conversa, a hora e o tipo:
//! o texto não é guardado.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::application::use_cases::edit_message::DELETE_WINDOW_SECS;
use crate::domain::message::{SentKind, SentMessage};

/// Mais registros que isso: os mais antigos saem.
const MAX_ENTRIES: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: String,
    chat: String,
    ts: i64,
    image: bool,
}

pub struct SentLog {
    path: PathBuf,
    records: Mutex<Vec<Record>>,
}

impl SentLog {
    /// Abre o arquivo, se existir. Arquivo ausente ou corrompido começa vazio.
    pub fn open(path: PathBuf) -> Self {
        let records = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            path,
            records: Mutex::new(records),
        }
    }

    /// Anota um envio e grava o arquivo, já sem o que passou da janela de apagar.
    pub fn record(&self, id: &str, chat: &str, ts: i64, kind: SentKind) {
        let Ok(mut records) = self.records.lock() else {
            return;
        };
        records.retain(|r| ts - r.ts <= DELETE_WINDOW_SECS);
        if records.len() >= MAX_ENTRIES {
            let extra = records.len() + 1 - MAX_ENTRIES;
            records.drain(..extra);
        }
        records.push(Record {
            id: id.to_string(),
            chat: chat.to_string(),
            ts,
            // Foto e vídeo: não dá para editar o texto, só apagar.
            image: matches!(
                kind,
                SentKind::Image | SentKind::Video | SentKind::Interactive
            ),
        });
        if let Err(e) = self.save(&records) {
            tracing::warn!("não foi possível gravar {}: {e}", self.path.display());
        }
    }

    fn save(&self, records: &[Record]) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string(records)?)?;
        fs::rename(&tmp, &self.path)
    }

    /// O bridge enviou uma mensagem com este id?
    pub fn contains(&self, id: &str) -> bool {
        self.records
            .lock()
            .map(|records| records.iter().any(|r| r.id == id))
            .unwrap_or(false)
    }

    /// A mensagem `id` enviada para uma das conversas `chats`.
    pub fn find(&self, chats: &[String], id: &str) -> Option<SentMessage> {
        let records = self.records.lock().ok()?;
        records
            .iter()
            .rev()
            .find(|r| r.id == id && chats.contains(&r.chat))
            .map(|r| SentMessage {
                id: r.id.clone(),
                chat: r.chat.clone(),
                timestamp: r.ts,
                kind: if r.image {
                    SentKind::Image
                } else {
                    SentKind::Text
                },
                from_me: true,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sent-log-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("sent-messages.json")
    }

    #[test]
    fn records_survive_a_restart_and_match_by_chat_and_id() {
        let path = temp_path("restart");
        let log = SentLog::open(path.clone());
        log.record("A", "999@lid", 100, SentKind::Text);
        log.record("B", "5511@s.whatsapp.net", 200, SentKind::Image);

        let reopened = SentLog::open(path);
        let found = reopened.find(&["999@lid".into()], "A").unwrap();
        assert_eq!(found.chat, "999@lid");
        assert_eq!(found.timestamp, 100);
        assert_eq!(found.kind, SentKind::Text);
        assert!(found.from_me);
        assert_eq!(
            reopened
                .find(&["5511@s.whatsapp.net".into()], "B")
                .unwrap()
                .kind,
            SentKind::Image
        );
        assert!(reopened.find(&["outro@lid".into()], "A").is_none());
    }

    #[test]
    fn old_records_are_dropped_and_corrupt_files_start_empty() {
        let path = temp_path("old");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "não é json").unwrap();
        let log = SentLog::open(path);
        assert!(log.find(&["9@lid".into()], "A").is_none());
        log.record("A", "9@lid", 0, SentKind::Text);
        log.record("B", "9@lid", DELETE_WINDOW_SECS + 1, SentKind::Text);
        assert!(log.find(&["9@lid".into()], "A").is_none());
        assert!(log.find(&["9@lid".into()], "B").is_some());
    }
}
