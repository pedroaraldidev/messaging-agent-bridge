//! Registro do atendimento para o painel: as conversas que passam pelos bots, com o texto de cada
//! mensagem (do cliente, do bot, do dono pelo celular e de quem responde pelo painel) e o
//! resultado de cada entrega ao webhook. Fica só nesta máquina, em `conversations.jsonl` ao lado
//! da sessão, por 30 dias. As conversas pausadas ficam em `paused-chats.json`.
//!
//! O arquivo é lido uma vez ao abrir; depois a memória responde ao painel e cada novidade é
//! acrescentada ao fim do arquivo.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::application::ports::AttendancePort;
use crate::domain::attendance::Delivery;
use crate::domain::chat::phone_digits;
use crate::domain::message::{Content, IncomingMessage, Media, MediaKind};

/// Quanto tempo as mensagens ficam no registro.
const KEEP_SECS: i64 = 30 * 86_400;
/// Tamanho da prévia da última mensagem na lista de conversas.
const PREVIEW_CHARS: usize = 120;

/// Quem escreveu a mensagem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Author {
    /// O cliente, do outro lado da conversa.
    Customer,
    /// Um bot ou agente, pela API local.
    Bot,
    /// O dono do número, pelo celular.
    Owner,
    /// Alguém respondendo pelo painel.
    Operator,
}

/// Estado da entrega de uma mensagem do cliente ao bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivered,
    Failed,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaEntry {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
}

/// Uma mensagem do atendimento.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationEntry {
    pub ts: i64,
    pub chat: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub author: Author,
    /// Texto, legenda da mídia ou texto da mensagem com botões.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaEntry>,
    /// Do cliente: quem mandou (JID), o nome que ele mostra e o telefone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    /// Do cliente: como foi a entrega ao bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Uma linha do arquivo: uma mensagem nova ou o resultado da entrega de uma já anotada.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    Message(ConversationEntry),
    Delivery {
        ts: i64,
        chat: String,
        id: String,
        state: DeliveryState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempts: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

impl Line {
    fn ts(&self) -> i64 {
        match self {
            Self::Message(entry) => entry.ts,
            Self::Delivery { ts, .. } => *ts,
        }
    }
}

/// Situação da conversa para a lista do painel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationStatus {
    /// Pausada no painel: uma pessoa atende, o bot não recebe nem envia.
    Paused,
    /// A última mensagem do cliente não chegou ao bot.
    Failed,
    /// O cliente escreveu por último e o bot ainda não respondeu.
    Waiting,
    /// A última mensagem foi do bot ou de uma pessoa.
    Answered,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub chat: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    pub last_ts: i64,
    pub last_author: Author,
    pub preview: String,
    pub messages: usize,
    pub paused: bool,
    pub status: ConversationStatus,
}

#[derive(Default)]
struct Inner {
    entries: Vec<ConversationEntry>,
    paused: BTreeSet<String>,
    /// Outras formas do JID de uma conversa (`<telefone>@s.whatsapp.net` de um contato `@lid`)
    /// apontando para a forma em que ela foi anotada.
    aliases: HashMap<String, String>,
}

impl Inner {
    fn canonical(&self, chat: &str) -> String {
        self.aliases
            .get(chat)
            .cloned()
            .unwrap_or_else(|| chat.to_string())
    }

    fn knows(&self, chat: &str) -> bool {
        self.entries.iter().any(|e| e.chat == chat)
    }

    fn add(&mut self, entry: ConversationEntry) {
        if let Some(phone) = &entry.phone {
            let pn = format!("{phone}@s.whatsapp.net");
            if pn != entry.chat {
                self.aliases.insert(pn, entry.chat.clone());
            }
        }
        self.entries.push(entry);
    }

    fn apply(&mut self, line: Line) {
        match line {
            Line::Message(entry) => self.add(entry),
            Line::Delivery {
                chat,
                id,
                state,
                attempts,
                error,
                ..
            } => {
                if let Some(entry) = self.entries.iter_mut().rev().find(|e| {
                    e.author == Author::Customer && e.chat == chat && e.id.as_deref() == Some(&id)
                }) {
                    entry.delivery = Some(state);
                    entry.attempts = attempts;
                    entry.error = error;
                }
            }
        }
    }
}

pub struct ConversationLog {
    path: PathBuf,
    paused_path: PathBuf,
    inner: Mutex<Inner>,
    now: fn() -> i64,
}

impl ConversationLog {
    /// Abre o registro em `path` (as pausadas ficam em `paused-chats.json`, na mesma pasta) e já
    /// tira o que passou de 30 dias.
    pub fn open(path: PathBuf, now: fn() -> i64) -> Self {
        let paused_path = path.with_file_name("paused-chats.json");
        let mut inner = Inner {
            paused: fs::read_to_string(&paused_path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default(),
            ..Inner::default()
        };
        let cutoff = now() - KEEP_SECS;
        let text = fs::read_to_string(&path).unwrap_or_default();
        let mut total = 0;
        let mut kept = Vec::new();
        for raw in text.lines() {
            total += 1;
            if let Ok(line) = serde_json::from_str::<Line>(raw)
                && line.ts() >= cutoff
            {
                kept.push(raw);
                inner.apply(line);
            }
        }
        if kept.len() != total {
            let mut out = kept.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            if let Err(e) = fs::write(&path, out) {
                tracing::warn!("não foi possível limpar {}: {e}", path.display());
            }
        }
        Self {
            path,
            paused_path,
            inner: Mutex::new(inner),
            now,
        }
    }

    fn append(&self, line: &Line) {
        let Ok(text) = serde_json::to_string(line) else {
            return;
        };
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{text}"));
        if let Err(e) = appended {
            tracing::warn!("não foi possível gravar {}: {e}", self.path.display());
        }
    }

    /// Anota uma mensagem enviada por este número (pelo bot, pelo painel ou pelo dono).
    pub fn outgoing(
        &self,
        chat: &str,
        id: Option<&str>,
        author: Author,
        text: Option<&str>,
        media: Option<MediaEntry>,
    ) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let entry = ConversationEntry {
            ts: (self.now)(),
            chat: inner.canonical(chat),
            id: id.map(str::to_string),
            author,
            text: text.map(str::to_string).filter(|t| !t.trim().is_empty()),
            media,
            sender: None,
            name: None,
            phone: None,
            delivery: None,
            attempts: None,
            error: None,
        };
        let line = Line::Message(entry.clone());
        inner.add(entry);
        self.append(&line);
    }

    /// Anota o que o dono escreveu pelo celular, só em conversas que já estão no atendimento.
    pub fn owner_message(&self, chat: &str, id: &str, text: Option<&str>, media: Option<&str>) {
        let known = self.inner.lock().is_ok_and(|inner| {
            let chat = inner.canonical(chat);
            inner.knows(&chat) && !inner.entries.iter().any(|e| e.id.as_deref() == Some(id))
        });
        if known {
            let media = media.map(|kind| MediaEntry {
                kind: kind.to_string(),
                path: None,
                mime: None,
                file_name: None,
            });
            self.outgoing(chat, Some(id), Author::Owner, text, media);
        }
    }

    /// Mesma conversa na forma em que foi anotada.
    pub fn canonical(&self, chat: &str) -> String {
        self.inner
            .lock()
            .map_or_else(|_| chat.to_string(), |inner| inner.canonical(chat))
    }

    /// Pausa (`true`) ou devolve ao bot (`false`) uma conversa. Grava na hora.
    pub fn set_paused(&self, chat: &str, paused: bool) -> std::io::Result<()> {
        let Ok(mut inner) = self.inner.lock() else {
            return Err(std::io::Error::other("registro indisponível"));
        };
        let chat = inner.canonical(chat);
        if paused {
            inner.paused.insert(chat);
        } else {
            inner.paused.remove(&chat);
        }
        let json = serde_json::to_string_pretty(&inner.paused).map_err(std::io::Error::other)?;
        write_file(&self.paused_path, &json)
    }

    /// Conversas do atendimento, da mais recente para a mais antiga.
    pub fn summaries(&self) -> Vec<ConversationSummary> {
        let Ok(inner) = self.inner.lock() else {
            return Vec::new();
        };
        let mut by_chat: HashMap<&str, Vec<&ConversationEntry>> = HashMap::new();
        for entry in &inner.entries {
            by_chat.entry(&entry.chat).or_default().push(entry);
        }
        let mut list: Vec<ConversationSummary> = by_chat
            .into_iter()
            .filter_map(|(chat, entries)| {
                let last = *entries.last()?;
                let customer = entries.iter().rev().find(|e| e.author == Author::Customer);
                let paused = inner.paused.contains(chat);
                let status = if paused {
                    ConversationStatus::Paused
                } else if last.author != Author::Customer {
                    ConversationStatus::Answered
                } else if last.delivery == Some(DeliveryState::Failed) {
                    ConversationStatus::Failed
                } else {
                    ConversationStatus::Waiting
                };
                Some(ConversationSummary {
                    chat: chat.to_string(),
                    name: customer.and_then(|e| e.name.clone()),
                    phone: customer.and_then(|e| e.phone.clone()),
                    last_ts: last.ts,
                    last_author: last.author,
                    preview: preview(last),
                    messages: entries.len(),
                    paused,
                    status,
                })
            })
            .collect();
        list.sort_by_key(|s| std::cmp::Reverse(s.last_ts));
        list
    }

    /// As últimas `limit` mensagens da conversa, da mais antiga para a mais nova.
    pub fn messages(&self, chat: &str, limit: usize) -> Vec<ConversationEntry> {
        let Ok(inner) = self.inner.lock() else {
            return Vec::new();
        };
        let chat = inner.canonical(chat);
        let mut list: Vec<ConversationEntry> = inner
            .entries
            .iter()
            .filter(|e| e.chat == chat)
            .cloned()
            .collect();
        if list.len() > limit {
            list.drain(..list.len() - limit);
        }
        list
    }

    /// A mensagem do cliente `id` (ou a última dele, sem `id`), refeita para mandar de novo ao bot.
    pub fn customer_message(&self, chat: &str, id: Option<&str>) -> Option<IncomingMessage> {
        let inner = self.inner.lock().ok()?;
        let chat = inner.canonical(chat);
        let entry = inner.entries.iter().rev().find(|e| {
            e.author == Author::Customer
                && e.chat == chat
                && id.is_none_or(|id| e.id.as_deref() == Some(id))
        })?;
        Some(rebuild(entry))
    }
}

impl AttendancePort for ConversationLog {
    fn is_paused(&self, chat: &str) -> bool {
        self.inner
            .lock()
            .is_ok_and(|inner| inner.paused.contains(&inner.canonical(chat)))
    }

    fn incoming(&self, message: &IncomingMessage) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let (text, media) = match &message.content {
            Content::Text(text) => (Some(text.clone()), None),
            Content::Media(media) => (media.caption.clone(), Some(media_entry(media))),
        };
        let phone = message
            .sender_phone
            .clone()
            .or_else(|| Some(phone_digits(&message.sender)).filter(|d| !d.is_empty()));
        let entry = ConversationEntry {
            ts: message.timestamp,
            chat: inner.canonical(&message.chat),
            id: Some(message.id.clone()),
            author: Author::Customer,
            text,
            media,
            sender: Some(message.sender.clone()),
            name: message.sender_name.clone(),
            phone,
            delivery: Some(DeliveryState::Pending),
            attempts: None,
            error: None,
        };
        let line = Line::Message(entry.clone());
        inner.add(entry);
        drop(inner);
        self.append(&line);
    }

    fn delivery(&self, message: &IncomingMessage, outcome: Delivery) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let (state, attempts, error) = match outcome {
            Delivery::Delivered { attempts } => (DeliveryState::Delivered, Some(attempts), None),
            Delivery::Failed { attempts, error } => {
                (DeliveryState::Failed, Some(attempts), Some(error))
            }
            Delivery::Paused => (DeliveryState::Paused, None, None),
        };
        let line = Line::Delivery {
            ts: (self.now)(),
            chat: inner.canonical(&message.chat),
            id: message.id.clone(),
            state,
            attempts,
            error,
        };
        inner.apply(line.clone());
        drop(inner);
        self.append(&line);
    }
}

fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, text)
}

fn kind_name(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image",
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::Voice => "voice",
        MediaKind::Document => "document",
        MediaKind::Sticker => "sticker",
    }
}

fn kind_from(name: &str) -> MediaKind {
    match name {
        "video" => MediaKind::Video,
        "audio" => MediaKind::Audio,
        "voice" => MediaKind::Voice,
        "document" => MediaKind::Document,
        "sticker" => MediaKind::Sticker,
        _ => MediaKind::Image,
    }
}

fn media_entry(media: &Media) -> MediaEntry {
    MediaEntry {
        kind: kind_name(media.kind).to_string(),
        path: media
            .path
            .as_deref()
            .map(|p| p.to_string_lossy().into_owned()),
        mime: media.mime_type.clone(),
        file_name: media.file_name.clone(),
    }
}

/// Mídia de uma mensagem enviada pela API, para anotar.
pub fn sent_media(kind: &str, path: Option<&Path>) -> MediaEntry {
    MediaEntry {
        kind: kind.to_string(),
        path: path.map(|p| p.to_string_lossy().into_owned()),
        mime: None,
        file_name: None,
    }
}

fn rebuild(entry: &ConversationEntry) -> IncomingMessage {
    let content = match &entry.media {
        Some(media) => Content::Media(Media {
            kind: kind_from(&media.kind),
            mime_type: media.mime.clone(),
            caption: entry.text.clone(),
            file_name: media.file_name.clone(),
            path: media.path.as_ref().map(PathBuf::from),
        }),
        None => Content::Text(entry.text.clone().unwrap_or_default()),
    };
    IncomingMessage {
        id: entry.id.clone().unwrap_or_default(),
        chat: entry.chat.clone(),
        sender: entry.sender.clone().unwrap_or_else(|| entry.chat.clone()),
        sender_phone: entry.phone.clone(),
        sender_name: entry.name.clone(),
        timestamp: entry.ts,
        content,
    }
}

fn preview(entry: &ConversationEntry) -> String {
    let text = match (&entry.text, &entry.media) {
        (Some(text), _) => text.clone(),
        (None, Some(media)) => format!("[{}]", media.kind),
        (None, None) => String::new(),
    };
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > PREVIEW_CHARS {
        let cut: String = flat.chars().take(PREVIEW_CHARS).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 2_000_000_000;

    fn now() -> i64 {
        NOW
    }

    fn temp_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mab-conversations-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir.join("conversations.jsonl")
    }

    fn customer(id: &str, chat: &str, text: &str, ts: i64) -> IncomingMessage {
        IncomingMessage {
            id: id.into(),
            chat: chat.into(),
            sender: chat.into(),
            sender_phone: Some("5511999000002".into()),
            sender_name: Some("Ana".into()),
            timestamp: ts,
            content: Content::Text(text.into()),
        }
    }

    #[test]
    fn records_a_conversation_with_delivery_and_reply() {
        let path = temp_file("flow");
        let log = ConversationLog::open(path.clone(), now);
        let chat = "123@lid";
        let message = customer("A1", chat, "oi", NOW - 10);
        log.incoming(&message);
        assert_eq!(log.summaries()[0].status, ConversationStatus::Waiting);

        log.delivery(&message, Delivery::Delivered { attempts: 1 });
        // O bot responde usando o telefone: cai na mesma conversa.
        log.outgoing(
            "5511999000002@s.whatsapp.net",
            Some("B1"),
            Author::Bot,
            Some("olá!"),
            None,
        );

        let summary = &log.summaries()[0];
        assert_eq!(summary.chat, chat);
        assert_eq!(summary.name.as_deref(), Some("Ana"));
        assert_eq!(summary.status, ConversationStatus::Answered);
        assert_eq!(summary.preview, "olá!");
        assert_eq!(summary.messages, 2);

        // Reaberto do arquivo, fica igual.
        let reopened = ConversationLog::open(path, now);
        let messages = reopened.messages(chat, 50);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].delivery, Some(DeliveryState::Delivered));
        assert_eq!(messages[0].attempts, Some(1));
        assert_eq!(messages[1].author, Author::Bot);
    }

    #[test]
    fn failed_delivery_marks_the_conversation_and_can_be_rebuilt() {
        let log = ConversationLog::open(temp_file("fail"), now);
        let chat = "5511999000002@s.whatsapp.net";
        let message = customer("A1", chat, "preciso de ajuda", NOW);
        log.incoming(&message);
        log.delivery(
            &message,
            Delivery::Failed {
                attempts: 4,
                error: "HTTP 500".into(),
            },
        );
        assert_eq!(log.summaries()[0].status, ConversationStatus::Failed);
        let again = log.customer_message(chat, None).expect("deve achar");
        assert_eq!(again, message);
        assert!(log.customer_message(chat, Some("X")).is_none());
    }

    #[test]
    fn pause_survives_a_restart_and_follows_aliases() {
        let path = temp_file("pause");
        let log = ConversationLog::open(path.clone(), now);
        log.incoming(&customer("A1", "123@lid", "oi", NOW));
        log.set_paused("5511999000002@s.whatsapp.net", true)
            .unwrap();
        assert!(log.is_paused("123@lid"));
        assert_eq!(log.summaries()[0].status, ConversationStatus::Paused);

        let reopened = ConversationLog::open(path, now);
        assert!(reopened.is_paused("123@lid"));
        reopened.set_paused("123@lid", false).unwrap();
        assert!(!reopened.is_paused("123@lid"));
    }

    #[test]
    fn owner_messages_only_count_in_known_conversations() {
        let log = ConversationLog::open(temp_file("owner"), now);
        log.owner_message("999@lid", "O1", Some("oi"), None);
        assert!(log.summaries().is_empty());

        log.incoming(&customer("A1", "123@lid", "oi", NOW));
        log.owner_message("123@lid", "O2", Some("deixa comigo"), None);
        log.owner_message("123@lid", "O2", Some("deixa comigo"), None);
        let messages = log.messages("123@lid", 10);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].author, Author::Owner);
    }

    #[test]
    fn drops_messages_older_than_30_days() {
        let path = temp_file("prune");
        let log = ConversationLog::open(path.clone(), now);
        log.incoming(&customer("OLD", "123@lid", "antiga", NOW - KEEP_SECS - 1));
        log.incoming(&customer("NEW", "123@lid", "nova", NOW));
        let reopened = ConversationLog::open(path.clone(), now);
        let messages = reopened.messages("123@lid", 10);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].id.as_deref(), Some("NEW"));
        assert_eq!(fs::read_to_string(path).unwrap().lines().count(), 1);
    }

    #[test]
    fn preview_is_flat_and_short() {
        let mut entry = ConversationEntry {
            ts: 0,
            chat: "c".into(),
            id: None,
            author: Author::Bot,
            text: Some(format!("linha\n{}", "a".repeat(200))),
            media: None,
            sender: None,
            name: None,
            phone: None,
            delivery: None,
            attempts: None,
            error: None,
        };
        let text = preview(&entry);
        assert!(text.starts_with("linha a"));
        assert!(text.ends_with('…'));
        entry.text = None;
        entry.media = Some(sent_media("image", None));
        assert_eq!(preview(&entry), "[image]");
    }
}
