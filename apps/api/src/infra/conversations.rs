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
    /// Tamanho do arquivo em bytes. Só nas respostas ao painel (vem do disco na hora), nunca
    /// gravado; ausente quando o arquivo não existe mais.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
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
    /// Reação deste número à mensagem (👀, ⏳, ✅...). Só a última vale, como no WhatsApp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reaction: Option<String>,
}

/// Uma linha do arquivo: uma mensagem nova ou o resultado da entrega de uma já anotada.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    Message(Box<ConversationEntry>),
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
    /// Este número reagiu à mensagem `id` (emoji vazio: tirou a reação).
    Reaction {
        ts: i64,
        chat: String,
        id: String,
        emoji: String,
    },
}

impl Line {
    fn ts(&self) -> i64 {
        match self {
            Self::Message(entry) => entry.ts,
            Self::Delivery { ts, .. } | Self::Reaction { ts, .. } => *ts,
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
    /// Conversa de grupo (`...@g.us`): uma só para o grupo todo, com quem escreveu em cada
    /// mensagem. O nome do grupo vem da sessão do WhatsApp (`name`); `phone` fica vazio.
    pub group: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    pub last_ts: i64,
    pub last_author: Author,
    /// Num grupo, quem escreveu a última mensagem do cliente (nome ou telefone).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sender: Option<String>,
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
        // Num grupo, `phone` é de quem escreveu: a conversa particular dessa pessoa não é o grupo.
        if let (Some(phone), false) = (&entry.phone, is_group(&entry.chat)) {
            let pn = format!("{phone}@s.whatsapp.net");
            if pn != entry.chat {
                self.aliases.insert(pn, entry.chat.clone());
            }
        }
        self.entries.push(entry);
    }

    fn apply(&mut self, line: Line) {
        match line {
            Line::Message(entry) => self.add(*entry),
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
            Line::Reaction {
                chat, id, emoji, ..
            } => {
                if let Some(entry) = self
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|e| e.chat == chat && e.id.as_deref() == Some(&id))
                {
                    entry.reaction = Some(emoji).filter(|e| !e.is_empty());
                }
            }
        }
    }
}

pub struct ConversationLog {
    path: PathBuf,
    /// Pasta de mídia desta conexão (`media`, ao lado do registro): a única que o painel lê.
    media_dir: PathBuf,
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
            media_dir: path.with_file_name("media"),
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

    /// Anota uma mensagem enviada por este número (pelo bot, pelo painel ou pelo dono). A mídia
    /// enviada de fora da pasta de mídia ganha uma cópia lá, para o painel poder mostrá-la.
    pub fn outgoing(
        &self,
        chat: &str,
        id: Option<&str>,
        author: Author,
        text: Option<&str>,
        media: Option<MediaEntry>,
    ) {
        let media = media.map(|mut media| {
            if let Some(path) = &media.path {
                let kept = keep_sent_copy(&self.media_dir, id.unwrap_or("sem-id"), Path::new(path));
                media.path = Some(kept.to_string_lossy().into_owned());
            }
            media
        });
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
            reaction: None,
        };
        let line = Line::Message(Box::new(entry.clone()));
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
                size: None,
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
                let group = is_group(chat);
                // O nome e o telefone de quem escreveu só valem para a conversa particular.
                let customer = entries
                    .iter()
                    .rev()
                    .find(|e| e.author == Author::Customer)
                    .filter(|_| !group);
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
                    group,
                    name: customer.and_then(|e| e.name.clone()),
                    phone: customer.and_then(|e| e.phone.clone()),
                    last_ts: last.ts,
                    last_author: last.author,
                    last_sender: (group && last.author == Author::Customer)
                        .then(|| last.name.clone().or_else(|| last.phone.clone()))
                        .flatten(),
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

    /// Anota a reação deste número a uma mensagem do atendimento (vazio tira). Mensagem que não
    /// está no registro: nada a anotar.
    pub fn reaction(&self, chat: &str, id: &str, emoji: &str) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let chat = inner.canonical(chat);
        if !inner
            .entries
            .iter()
            .any(|e| e.chat == chat && e.id.as_deref() == Some(id))
        {
            return;
        }
        let line = Line::Reaction {
            ts: (self.now)(),
            chat,
            id: id.to_string(),
            emoji: emoji.to_string(),
        };
        inner.apply(line.clone());
        drop(inner);
        self.append(&line);
    }

    /// Quem mandou a mensagem `id` (JID), se ela é de um cliente no registro.
    pub fn sender_of(&self, chat: &str, id: &str) -> Option<String> {
        let inner = self.inner.lock().ok()?;
        let chat = inner.canonical(chat);
        inner
            .entries
            .iter()
            .rev()
            .find(|e| e.chat == chat && e.id.as_deref() == Some(id))
            .and_then(|e| e.sender.clone())
    }

    /// Caminho de um arquivo de mídia pedido pelo painel, só se ele estiver dentro da pasta de
    /// mídia desta conexão (nada de `..` nem de outros caminhos).
    pub fn media_file(&self, requested: &str) -> Option<PathBuf> {
        media_file_in(&self.media_dir, requested)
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
        drop(inner);
        // O tamanho de cada arquivo (e se ele ainda existe), para o painel.
        for media in list.iter_mut().filter_map(|e| e.media.as_mut()) {
            media.size = media
                .path
                .as_deref()
                .and_then(|p| self.media_file(p))
                .and_then(|p| fs::metadata(p).ok())
                .map(|m| m.len());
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
            reaction: None,
        };
        let line = Line::Message(Box::new(entry.clone()));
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

/// Conversa de grupo do WhatsApp.
pub fn is_group(chat: &str) -> bool {
    chat.ends_with("@g.us")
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
        size: None,
    }
}

/// Mídia de uma mensagem enviada pela API, para anotar.
pub fn sent_media(kind: &str, path: Option<&Path>) -> MediaEntry {
    MediaEntry {
        kind: kind.to_string(),
        path: path.map(|p| p.to_string_lossy().into_owned()),
        mime: None,
        file_name: path
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned()),
        size: None,
    }
}

/// `requested` resolvido (links e `..` incluídos), se for um arquivo dentro de `media_dir`.
pub fn media_file_in(media_dir: &Path, requested: &str) -> Option<PathBuf> {
    let root = fs::canonicalize(media_dir).ok()?;
    let candidate = Path::new(requested.trim());
    let candidate = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let file = fs::canonicalize(candidate).ok()?;
    (file.starts_with(&root) && file.is_file()).then_some(file)
}

/// Cópia de um arquivo enviado em `<media_dir>/sent/`, para o painel mostrar o que o bot mandou.
/// Já dentro da pasta de mídia, ou se a cópia falhar, fica o caminho original.
fn keep_sent_copy(media_dir: &Path, id: &str, path: &Path) -> PathBuf {
    if media_file_in(media_dir, &path.to_string_lossy()).is_some() {
        return path.to_path_buf();
    }
    let safe_id: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "bin".into());
    let dir = media_dir.join("sent");
    let target = dir.join(format!("{safe_id}.{ext}"));
    let copied = fs::create_dir_all(&dir).and_then(|_| {
        fs::hard_link(path, &target).or_else(|_| fs::copy(path, &target).map(|_| ()))
    });
    match copied {
        Ok(()) => target,
        Err(_) if target.is_file() => target,
        Err(e) => {
            tracing::warn!("não foi possível guardar a cópia da mídia enviada: {e}");
            path.to_path_buf()
        }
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
            reaction: None,
        };
        let text = preview(&entry);
        assert!(text.starts_with("linha a"));
        assert!(text.ends_with('…'));
        entry.text = None;
        entry.media = Some(sent_media("image", None));
        assert_eq!(preview(&entry), "[image]");
    }

    fn in_group(
        id: &str,
        group: &str,
        sender: &str,
        phone: &str,
        name: &str,
        ts: i64,
    ) -> IncomingMessage {
        IncomingMessage {
            id: id.into(),
            chat: group.into(),
            sender: sender.into(),
            sender_phone: Some(phone.into()),
            sender_name: Some(name.into()),
            timestamp: ts,
            content: Content::Text(format!("msg {id}")),
        }
    }

    #[test]
    fn a_group_is_one_conversation_that_never_swallows_private_chats() {
        let file = temp_file("group");
        let log = ConversationLog::open(file.clone(), now);
        let group = "120363000000000001@g.us";
        let t = now();
        // Pessoa com conversa particular (em @lid) que também escreve no grupo.
        log.incoming(&IncomingMessage {
            sender_phone: Some("5554999990001".into()),
            ..customer("p1", "111@lid", "oi", t - 50)
        });
        log.incoming(&in_group(
            "g1",
            group,
            "111@lid",
            "5554999990001",
            "Nicole",
            t - 40,
        ));
        log.incoming(&in_group(
            "g2",
            group,
            "222@lid",
            "5554999990002",
            "Pedro",
            t - 30,
        ));
        log.outgoing(
            group,
            Some("b1"),
            Author::Bot,
            Some("resposta no grupo"),
            None,
        );
        // Mensagens na forma com telefone continuam na conversa particular, não no grupo.
        log.outgoing(
            "5554999990002@s.whatsapp.net",
            Some("b2"),
            Author::Bot,
            Some("no privado"),
            None,
        );
        log.incoming(&IncomingMessage {
            chat: "5554999990001@s.whatsapp.net".into(),
            ..customer("p2", "5554999990001@s.whatsapp.net", "de novo", t - 10)
        });

        let reopened = ConversationLog::open(file, now);
        for log in [&log, &reopened] {
            let list = log.summaries();
            let g = list.iter().find(|s| s.chat == group).unwrap();
            assert!(g.group);
            assert_eq!(
                g.name, None,
                "o nome do grupo vem da sessão, não de quem escreveu"
            );
            assert_eq!(g.phone, None);
            assert_eq!(g.messages, 3);
            assert_eq!(g.last_sender, None, "a última foi do bot");
            let msgs = log.messages(group, 10);
            assert_eq!(msgs[0].name.as_deref(), Some("Nicole"));
            assert_eq!(msgs[1].phone.as_deref(), Some("5554999990002"));
            assert!(msgs.iter().all(|m| m.chat == group));
            assert_eq!(
                log.canonical("5554999990002@s.whatsapp.net"),
                "5554999990002@s.whatsapp.net"
            );
            let private = list.iter().find(|s| s.chat == "111@lid").unwrap();
            assert!(!private.group);
            assert_eq!(
                private.messages, 2,
                "a conversa particular junta @lid e o telefone"
            );
            assert!(
                list.iter()
                    .any(|s| s.chat == "5554999990002@s.whatsapp.net")
            );
        }

        // Pausar e reenviar no grupo.
        log.set_paused(group, true).unwrap();
        assert!(log.is_paused(group));
        assert!(!log.is_paused("111@lid"));
        let again = log.customer_message(group, None).unwrap();
        assert_eq!(again.chat, group);
        assert_eq!(again.sender, "222@lid");
        assert_eq!(
            log.summaries()
                .iter()
                .find(|s| s.chat == group)
                .unwrap()
                .status,
            ConversationStatus::Paused
        );
    }

    #[test]
    fn media_is_served_only_from_the_media_folder_and_sent_files_get_a_copy() {
        let file = temp_file("media");
        let log = ConversationLog::open(file.clone(), now);
        let media = file.with_file_name("media");
        fs::create_dir_all(&media).unwrap();
        fs::write(media.join("foto.jpg"), b"jpg").unwrap();
        let outside = file.with_file_name("segredo.txt");
        fs::write(&outside, b"nao").unwrap();

        assert!(
            log.media_file(&media.join("foto.jpg").to_string_lossy())
                .is_some()
        );
        assert!(
            log.media_file("foto.jpg").is_some(),
            "relativo à pasta de mídia"
        );
        assert!(log.media_file(&outside.to_string_lossy()).is_none());
        assert!(log.media_file("../segredo.txt").is_none());
        assert!(
            log.media_file(&media.join("..").join("segredo.txt").to_string_lossy())
                .is_none()
        );
        assert!(
            log.media_file(&media.to_string_lossy()).is_none(),
            "pasta não é arquivo"
        );
        assert!(log.media_file("nao-existe.jpg").is_none());

        // Envio de um arquivo de fora: o registro aponta para a cópia na pasta de mídia.
        let preview = file.with_file_name("previa.PNG");
        fs::write(&preview, b"png").unwrap();
        log.outgoing(
            "1@g.us",
            Some("3EB0/x"),
            Author::Bot,
            None,
            Some(sent_media("image", Some(&preview))),
        );
        let sent = log.messages("1@g.us", 5).pop().unwrap().media.unwrap();
        let kept = PathBuf::from(sent.path.as_deref().unwrap());
        assert!(kept.starts_with(&media));
        assert!(kept.to_string_lossy().ends_with("3EB0_x.png"));
        assert_eq!(sent.size, Some(3));
        assert_eq!(sent.file_name.as_deref(), Some("previa.PNG"));
        // Recebida já na pasta de mídia: fica onde está; arquivo apagado: sem tamanho.
        log.outgoing(
            "1@g.us",
            Some("b2"),
            Author::Bot,
            None,
            Some(sent_media("image", Some(&media.join("foto.jpg")))),
        );
        fs::remove_file(&kept).unwrap();
        let list = log.messages("1@g.us", 5);
        assert_eq!(list[0].media.as_ref().unwrap().size, None);
        assert_eq!(
            PathBuf::from(list[1].media.as_ref().unwrap().path.as_deref().unwrap()),
            media.join("foto.jpg")
        );
        // O tamanho não vai para o arquivo do registro.
        assert!(!fs::read_to_string(&file).unwrap().contains("\"size\""));
    }

    #[test]
    fn the_numbers_reaction_shows_on_the_message_and_survives_a_restart() {
        let file = temp_file("reaction");
        let log = ConversationLog::open(file.clone(), now);
        let t = now();
        log.incoming(&in_group(
            "g1",
            "1@g.us",
            "111@lid",
            "5554999990001",
            "Nicole",
            t - 10,
        ));
        log.incoming(&customer("p1", "222@lid", "oi", t - 5));
        assert_eq!(log.sender_of("1@g.us", "g1").as_deref(), Some("111@lid"));
        assert_eq!(log.sender_of("1@g.us", "nada"), None);
        log.reaction("1@g.us", "g1", "👀");
        log.reaction("1@g.us", "g1", "✅");
        log.reaction("222@lid", "p1", "⏳");
        log.reaction("222@lid", "p1", "");
        log.reaction("1@g.us", "desconhecida", "👀");
        let reopened = ConversationLog::open(file.clone(), now);
        for log in [&log, &reopened] {
            assert_eq!(log.messages("1@g.us", 5)[0].reaction.as_deref(), Some("✅"));
            assert_eq!(log.messages("222@lid", 5)[0].reaction, None);
            // Reação não é mensagem: a conversa não muda de estado nem de contagem.
            assert_eq!(
                log.summaries()
                    .iter()
                    .find(|s| s.chat == "1@g.us")
                    .unwrap()
                    .messages,
                1
            );
        }
        assert_eq!(
            fs::read_to_string(&file)
                .unwrap()
                .matches("\"reaction\"")
                .count(),
            4
        );
    }
}
