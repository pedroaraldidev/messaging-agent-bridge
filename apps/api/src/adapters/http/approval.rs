//! Aprovação de posts do Instagram pelo WhatsApp.
//!
//! Configuração em `instagram-approval.json`, ao lado do arquivo do token:
//! `{"approvers": ["5554...", "5554..."], "leadMinutes": 5}` (no privado de cada aprovador) ou
//! `{"chat": "<id>@g.us", "leadMinutes": 5}` (num grupo: lá, qualquer participante aprova). Sem o
//! arquivo (ou sem aprovadores nem grupo), a aprovação fica desligada e os posts saem no horário,
//! como antes.
//!
//! `leadMinutes` antes do horário, cada aprovador recebe a prévia (foto, carrossel ou vídeo) e os
//! botões Aprovar e Recusar. O primeiro clique decide. Recusa cancela o post e pede o motivo, que
//! fica gravado no post. O dono do número do bridge é sempre aprovador: ele responde na conversa
//! consigo mesmo.
//!
//! No grupo de aprovação, o bot também atende comandos (ver `HELP`): foto ou vídeo com "story",
//! "post" ou "reel" no começo da legenda vira post e a prévia vai na hora para aprovar; "fila" lista o
//! que está agendado. Depois de publicar, o bot avisa no grupo com o link (ou com o erro).

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use super::InstagramPosts;
use crate::application::error::AppError;
use crate::application::ports::{ApprovalPort, WhatsAppSessionPort};
use crate::application::use_cases::instagram_posts::NewPost;
use crate::application::use_cases::send_image::load_image;
use crate::application::use_cases::send_video::load_video;
use crate::domain::chat::phone_digits;
use crate::domain::instagram::{MediaItem, Post, PostKind, PostStatus, format_time};
use crate::domain::message::{Media, MediaKind, OutgoingButtons, ReplyEvent};
use crate::infra::whatsapp::{WhatsAppRustSession, unix_now};

const APPROVE: &str = "aprovar:";
const REJECT: &str = "recusar:";
/// Fuso das mensagens (horário de Brasília).
const LOCAL_OFFSET_SECS: i64 = -3 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalConfig {
    /// Telefones (só dígitos) de quem pode aprovar no privado.
    pub approvers: Vec<String>,
    /// Grupo de aprovação: os pedidos vão para lá, e qualquer participante decide.
    pub chat: Option<String>,
    pub lead_secs: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigFile {
    #[serde(default)]
    approvers: Vec<String>,
    chat: Option<String>,
    lead_minutes: Option<i64>,
}

impl ApprovalConfig {
    /// Lê o arquivo de configuração. `None` quando não existe, está ilegível ou não tem aprovador.
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let file: ConfigFile = match serde_json::from_str(&text) {
            Ok(file) => file,
            Err(e) => {
                tracing::warn!("{} ilegível: {e}", path.display());
                return None;
            }
        };
        let approvers: Vec<String> = file
            .approvers
            .iter()
            .map(|n| phone_digits(n))
            .filter(|n| !n.is_empty())
            .collect();
        let chat = file
            .chat
            .map(|c| c.trim().to_string())
            .filter(|c| c.ends_with("@g.us"));
        (!approvers.is_empty() || chat.is_some()).then(|| Self {
            approvers,
            chat,
            lead_secs: file.lead_minutes.unwrap_or(5).clamp(1, 24 * 60) * 60,
        })
    }

    /// Para onde vão os pedidos e os avisos: o grupo, ou o privado de cada aprovador.
    fn targets(&self) -> Vec<String> {
        match &self.chat {
            Some(chat) => vec![chat.clone()],
            None => self
                .approvers
                .iter()
                .map(|a| format!("{a}@s.whatsapp.net"))
                .collect(),
        }
    }

    fn allows(&self, phone: &str) -> bool {
        let phone = canonical(phone);
        self.approvers.iter().any(|a| canonical(a) == phone)
    }
}

/// Celular do Brasil com e sem o nono dígito vira a mesma chave (o WhatsApp usa as duas formas).
fn canonical(phone: &str) -> String {
    let digits = phone_digits(phone);
    if digits.len() == 13 && digits.starts_with("55") && digits.as_bytes()[4] == b'9' {
        format!("{}{}", &digits[..4], &digits[5..])
    } else {
        digits
    }
}

fn local_time(secs: i64) -> String {
    let iso = format_time(secs + LOCAL_OFFSET_SECS);
    // "2026-12-30T19:00:00Z" → "30/12 19:00"
    format!("{}/{} {}", &iso[8..10], &iso[5..7], &iso[11..16])
}

fn kind_label(kind: PostKind) -> &'static str {
    match kind {
        PostKind::Image => "Foto",
        PostKind::Carousel => "Carrossel",
        PostKind::Reel => "Reel",
        PostKind::Story => "Story",
    }
}

/// Manda a prévia e os botões pelo WhatsApp.
pub struct WhatsAppApproval {
    session: Arc<WhatsAppRustSession>,
    config: ApprovalConfig,
}

impl WhatsAppApproval {
    pub fn new(session: Arc<WhatsAppRustSession>, config: ApprovalConfig) -> Self {
        Self { session, config }
    }

    async fn preview(&self, chat: &str, post: &Post) -> Result<(), AppError> {
        let total = post.media.len();
        for (i, item) in post.media.iter().enumerate() {
            let caption = (i == 0 && total > 1).then(|| format!("{} imagens", total));
            match item.local_path() {
                Some(path) if item.video => {
                    let video = load_video(path, caption)
                        .await
                        .map_err(|e| AppError::Whatsapp(e.to_string()))?;
                    self.session.send_video(chat, video).await?;
                }
                Some(path) => {
                    let image = load_image(path, caption)
                        .await
                        .map_err(|e| AppError::Whatsapp(e.to_string()))?;
                    self.session.send_image(chat, image).await?;
                }
                None => {
                    self.session
                        .send_text(chat, &format!("Mídia: {}", item.url))
                        .await?;
                }
            }
        }
        Ok(())
    }

    fn question(post: &Post) -> OutgoingButtons {
        let mut caption: String = post.caption.chars().take(700).collect();
        if caption.len() < post.caption.len() {
            caption.push('…');
        }
        let caption = if caption.is_empty() {
            "(sem legenda)".to_string()
        } else {
            caption
        };
        let text = format!(
            "📣 *Posso publicar?*\n\n{} agendado para *{}*.\n\nLegenda:\n{}",
            kind_label(post.kind),
            local_time(post.scheduled_at),
            caption
        );
        let buttons = [
            (
                Some(format!("{APPROVE}{}", post.id)),
                "Aprovar ✅".to_string(),
            ),
            (
                Some(format!("{REJECT}{}", post.id)),
                "Recusar ❌".to_string(),
            ),
        ];
        OutgoingButtons::new(&text, Some("Aprovação de post · Instagram"), &buttons)
            .expect("mensagem de aprovação dentro dos limites")
    }
}

#[async_trait]
impl ApprovalPort for WhatsAppApproval {
    async fn request(&self, post: &Post) -> Result<(), AppError> {
        let mut sent = 0;
        let mut last_error = None;
        for chat in self.config.targets() {
            let result = async {
                self.preview(&chat, post).await?;
                self.session.send_buttons(&chat, Self::question(post)).await
            }
            .await;
            match result {
                Ok(_) => sent += 1,
                Err(e) => {
                    tracing::warn!("pedido de aprovação não foi para uma conversa: {e}");
                    last_error = Some(e);
                }
            }
        }
        match (sent, last_error) {
            (0, Some(e)) => Err(e),
            _ => Ok(()),
        }
    }
}

/// Ouve cliques e respostas e aplica as decisões nos posts.
pub async fn listen(
    session: Arc<WhatsAppRustSession>,
    posts: Arc<InstagramPosts>,
    config: ApprovalConfig,
) {
    let mut replies = session.replies();
    // Quem recusou e ainda vai mandar o motivo: chave da pessoa → (post, conversa).
    let mut awaiting: HashMap<String, (String, String)> = HashMap::new();
    let recent: Arc<Mutex<VecDeque<String>>> = Arc::default();
    let tracker = Tracker {
        session: Arc::clone(&session),
        posts: Arc::clone(&posts),
        recent: Arc::clone(&recent),
        following: Arc::default(),
    };
    let in_group = |chat: &str| config.chat.as_deref() == Some(chat);
    loop {
        let event = match replies.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        };
        let Some((key, by)) = approver(&config, &event) else {
            continue;
        };
        if let Some(media) = &event.media {
            if in_group(&event.chat) {
                on_media(&tracker, &event.chat, &by, media).await;
            }
            continue;
        }
        if let Some(id) = event.button_id.as_deref() {
            if let Some(post_id) = id.strip_prefix(APPROVE) {
                awaiting.remove(&key);
                let text = match posts.approve(post_id, &by, unix_now()) {
                    Ok(post) if post.scheduled_at > unix_now() => format!(
                        "✅ *Aprovado* por {by}. Publica em {}.",
                        local_time(post.scheduled_at)
                    ),
                    Ok(_) => format!("✅ *Aprovado* por {by}. Publicando agora."),
                    Err(e) => {
                        reply(&session, &recent, &event.chat, &format!("⚠️ {e}")).await;
                        continue;
                    }
                };
                broadcast(&session, &recent, &config, &text).await;
                tracker.follow(post_id, config.targets());
            } else if let Some(post_id) = id.strip_prefix(REJECT) {
                match posts.reject(post_id, &by, unix_now()) {
                    Ok(_) => {
                        awaiting.insert(key, (post_id.to_string(), event.chat.clone()));
                        broadcast(
                            &session,
                            &recent,
                            &config,
                            &format!("❌ *Recusado* por {by}. Não vou publicar."),
                        )
                        .await;
                        reply(
                            &session,
                            &recent,
                            &event.chat,
                            "Me conta o motivo, ou o que mudar, numa mensagem? ✍️",
                        )
                        .await;
                    }
                    Err(e) => reply(&session, &recent, &event.chat, &format!("⚠️ {e}")).await,
                }
            }
            continue;
        }
        let Some(text) = event.text.as_deref() else {
            continue;
        };
        // Nossas próprias mensagens também chegam na conversa do dono consigo mesmo.
        if recent
            .lock()
            .map(|r| r.iter().any(|t| t == text))
            .unwrap_or(false)
        {
            continue;
        }
        if let Some((post_id, chat)) = awaiting.get(&key).cloned()
            && chat == event.chat
        {
            awaiting.remove(&key);
            if posts.reject_reason(&post_id, text).is_ok() {
                reply(&session, &recent, &event.chat, "Anotado, obrigado! 🙏").await;
            }
            continue;
        }
        if in_group(&event.chat) {
            match text_command(text) {
                Some(TextCommand::Help) => reply(&session, &recent, &event.chat, HELP).await,
                Some(TextCommand::Queue) => {
                    let text = queue_text(&posts.list());
                    reply(&session, &recent, &event.chat, &text).await;
                }
                None => {}
            }
        }
    }
}

const HELP: &str = "🤖 *O que eu faço aqui*

📸 *Foto ou vídeo* com a legenda começando por:
• *story*: publica nos stories agora
• *story 18h*: agenda o story para as 18h
• *post* sua legenda: foto no feed (vídeo vira reel)
• *post 9:30* sua legenda: agenda o post
• *reel* sua legenda: reel (só vídeo)

Eu monto e mando a prévia na hora; alguém do grupo aprova. Quando sair, aviso com o link.

💬 *Texto*
• *fila*: o que está agendado
• *ajuda*: esta mensagem";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextCommand {
    Help,
    Queue,
}

/// Só a mensagem inteira vale como comando, para não pegar conversa normal do grupo.
fn text_command(text: &str) -> Option<TextCommand> {
    let word = text.trim().trim_start_matches(['/', '!']).to_lowercase();
    match word.as_str() {
        "ajuda" | "help" | "comandos" | "menu" => Some(TextCommand::Help),
        "fila" | "agenda" | "agendados" | "posts" => Some(TextCommand::Queue),
        _ => None,
    }
}

fn queue_text(posts: &[Post]) -> String {
    let mut queue: Vec<&Post> = posts
        .iter()
        .filter(|p| matches!(p.status, PostStatus::Scheduled | PostStatus::Publishing))
        .collect();
    if queue.is_empty() {
        return "📭 Nada na fila.".into();
    }
    queue.sort_by_key(|p| p.scheduled_at);
    let mut text = String::from("🗓️ *Na fila*\n");
    for post in queue {
        let state = match (&post.status, &post.approval) {
            (PostStatus::Publishing, _) => "publicando",
            (_, crate::domain::instagram::Approval::Approved { .. }) => "aprovado",
            _ => "esperando aprovação",
        };
        text.push_str(&format!(
            "\n• {} · {} · {state}",
            kind_label(post.kind),
            local_time(post.scheduled_at)
        ));
        let caption: String = post.caption.chars().take(40).collect();
        if !caption.is_empty() {
            let more = if caption.len() < post.caption.len() {
                "…"
            } else {
                ""
            };
            text.push_str(&format!("\n   _{caption}{more}_"));
        }
    }
    text
}

/// Comando numa legenda de foto ou vídeo do grupo.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MediaCommand {
    kind: PostKind,
    /// Hora local (hora, minuto) para publicar; `None`: agora.
    at: Option<(u32, u32)>,
    caption: String,
    /// Veio texto num story, que não tem legenda: ficou de fora.
    dropped_text: bool,
}

/// Lê a legenda: "story", "story 18h", "post 9:30 legenda", "reel legenda". `None` quando a
/// legenda não começa com um comando (é só conversa); `Err` quando o comando não serve para a
/// mídia.
fn parse_media_command(caption: &str, video: bool) -> Option<Result<MediaCommand, String>> {
    let (first, rest) = split_word(caption);
    let first = first.trim_start_matches(['/', '!', '#']).to_lowercase();
    let kind = match first.as_str() {
        "story" | "stories" | "storie" | "stori" => PostKind::Story,
        "post" | "postar" | "feed" if video => PostKind::Reel,
        "post" | "postar" | "feed" => PostKind::Image,
        "reel" | "reels" if video => PostKind::Reel,
        "reel" | "reels" => return Some(Err("reel precisa de um vídeo".into())),
        _ => return None,
    };
    let (word, after) = split_word(rest);
    let (time, after_time) = if matches!(word.to_lowercase().as_str(), "às" | "as" | "@") {
        split_word(after)
    } else {
        (word, after)
    };
    let (at, text) = match parse_time(time) {
        Some(at) => (Some(at), after_time),
        None => (None, rest),
    };
    let text = text.trim();
    let story = kind == PostKind::Story;
    Some(Ok(MediaCommand {
        kind,
        at,
        caption: if story {
            String::new()
        } else {
            text.to_string()
        },
        dropped_text: story && !text.is_empty(),
    }))
}

fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    match text.find(char::is_whitespace) {
        Some(i) => (&text[..i], text[i..].trim_start()),
        None => (text, ""),
    }
}

/// "18h", "18h30", "18:30", "9:05".
fn parse_time(word: &str) -> Option<(u32, u32)> {
    let word = word.to_lowercase();
    let (h, m) = word.split_once(':').or_else(|| word.split_once('h'))?;
    if h.is_empty() || h.len() > 2 || m.len() > 2 {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = if m.is_empty() { 0 } else { m.parse().ok()? };
    (h < 24 && m < 60).then_some((h, m))
}

/// Próxima vez que o relógio de Brasília marca `h:m` depois de `now` (hoje, ou amanhã se já
/// passou).
fn next_local(h: u32, m: u32, now: i64) -> i64 {
    let local_now = now + LOCAL_OFFSET_SECS;
    let midnight = local_now - local_now.rem_euclid(86_400);
    let at = midnight + i64::from(h) * 3600 + i64::from(m) * 60 - LOCAL_OFFSET_SECS;
    if at <= now { at + 86_400 } else { at }
}

fn is_jpeg(path: &Path) -> bool {
    let mut head = [0u8; 3];
    std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
        .is_ok()
        && head == [0xFF, 0xD8, 0xFF]
}

/// Foto ou vídeo no grupo: se a legenda for um comando, cria o post e pede a aprovação na hora.
async fn on_media(tracker: &Tracker, chat: &str, by: &str, media: &Media) {
    let video = match media.kind {
        MediaKind::Image => false,
        MediaKind::Video => true,
        _ => return,
    };
    let Some(command) = media
        .caption
        .as_deref()
        .and_then(|c| parse_media_command(c, video))
    else {
        return;
    };
    let say = |text: String| async move { tracker.say(chat, &text).await };
    let command = match command {
        Ok(command) => command,
        Err(e) => return say(format!("⚠️ Não deu: {e}.")).await,
    };
    let Some(path) = media.path.as_deref() else {
        return say("⚠️ Não consegui baixar a mídia. Manda de novo?".into()).await;
    };
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !video && !is_jpeg(&path) {
        return say("⚠️ A foto precisa ser JPEG (o Instagram só aceita JPEG).".into()).await;
    }
    let now = unix_now();
    let new = NewPost {
        kind: command.kind,
        media: vec![MediaItem {
            url: path.to_string_lossy().into_owned(),
            video,
        }],
        caption: command.caption,
        scheduled_at: command.at.map(|(h, m)| next_local(h, m, now)),
    };
    let posts = &tracker.posts;
    let post = match posts.create(new, now) {
        Ok(post) => post,
        Err(e) => return say(format!("⚠️ Não deu: {e}")).await,
    };
    tracing::info!(id = %post.id, by, "post do Instagram pedido no grupo");
    let mut text = format!(
        "📝 Montei o {} que {by} pediu. Confere a prévia e aprova aqui embaixo 👇",
        kind_label(post.kind).to_lowercase()
    );
    if command.dropped_text {
        text.push_str("\n_O texto ficou de fora: story não tem legenda._");
    }
    say(text).await;
    // A prévia com os botões sai já, mesmo para um post agendado mais tarde.
    if let Err(e) = posts.request_approval_now(&post.id, now).await {
        say(format!(
            "⚠️ Não consegui mandar a prévia agora ({e}). Tento de novo antes do horário."
        ))
        .await;
    }
}

/// Avisa no WhatsApp quando um post aprovado sai (ou falha).
#[derive(Clone)]
struct Tracker {
    session: Arc<WhatsAppRustSession>,
    posts: Arc<InstagramPosts>,
    recent: Arc<Mutex<VecDeque<String>>>,
    /// Posts já acompanhados, para não avisar duas vezes.
    following: Arc<Mutex<std::collections::HashSet<String>>>,
}

impl Tracker {
    async fn say(&self, chat: &str, text: &str) {
        reply(&self.session, &self.recent, chat, text).await;
    }

    fn follow(&self, id: &str, chats: Vec<String>) {
        let fresh = self
            .following
            .lock()
            .is_ok_and(|mut f| f.insert(id.to_string()));
        if !fresh {
            return;
        }
        let tracker = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let text = loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let Ok(post) = tracker.posts.get(&id) else {
                    break None;
                };
                let label = kind_label(post.kind);
                match post.status {
                    PostStatus::Published { permalink, .. } => {
                        let link = permalink.map(|l| format!("\n{l}")).unwrap_or_default();
                        break Some(format!("📢 {label} publicado!{link}"));
                    }
                    PostStatus::Failed { error } => {
                        break Some(format!("⚠️ {label} não saiu: {error}"));
                    }
                    PostStatus::Cancelled => break None,
                    // Parado muito depois do horário (sem aprovação, por exemplo): desiste.
                    _ if unix_now() > post.scheduled_at + 3600 => break None,
                    _ => {}
                }
            };
            if let Some(text) = text {
                for chat in &chats {
                    tracker.say(chat, &text).await;
                }
            }
            if let Ok(mut f) = tracker.following.lock() {
                f.remove(&id);
            }
        });
    }
}

/// Chave e nome de quem respondeu, se puder aprovar.
fn approver(config: &ApprovalConfig, event: &ReplyEvent) -> Option<(String, String)> {
    // No grupo de aprovação, qualquer participante decide; fora dele, ninguém.
    if let Some(group) = &config.chat {
        if event.chat != *group {
            return None;
        }
        if event.from_me {
            return Some(("eu".into(), "você".into()));
        }
        let phone = event.sender_phone.clone().unwrap_or_default();
        let name = event.sender_name.clone().unwrap_or_else(|| phone.clone());
        let key = if phone.is_empty() {
            name.clone()
        } else {
            canonical(&phone)
        };
        return Some((key, name));
    }
    if event.from_me {
        return Some(("eu".into(), "você".into()));
    }
    let phone = event.sender_phone.as_deref()?;
    config.allows(phone).then(|| {
        let name = event
            .sender_name
            .clone()
            .unwrap_or_else(|| phone.to_string());
        (canonical(phone), name)
    })
}

async fn reply(
    session: &WhatsAppRustSession,
    recent: &Mutex<VecDeque<String>>,
    chat: &str,
    text: &str,
) {
    if let Ok(mut r) = recent.lock() {
        r.push_back(text.to_string());
        if r.len() > 30 {
            r.pop_front();
        }
    }
    if let Err(e) = session.send_text(chat, text).await {
        tracing::warn!("resposta da aprovação não foi: {e}");
    }
}

async fn broadcast(
    session: &WhatsAppRustSession,
    recent: &Mutex<VecDeque<String>>,
    config: &ApprovalConfig,
    text: &str,
) {
    for chat in config.targets() {
        reply(session, recent, &chat, text).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reads_approvers_and_lead() {
        let dir = std::env::temp_dir().join(format!("approval-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("instagram-approval.json");
        std::fs::write(
            &file,
            r#"{"approvers":["+55 54 99637-2009",""],"leadMinutes":10}"#,
        )
        .unwrap();
        let config = ApprovalConfig::load(&file).unwrap();
        assert_eq!(config.approvers, vec!["5554996372009".to_string()]);
        assert_eq!(config.lead_secs, 600);
        assert!(config.allows("555496372009"));
        assert!(config.allows("5554996372009"));
        assert!(!config.allows("555400000000"));

        std::fs::write(&file, r#"{"approvers":[]}"#).unwrap();
        assert!(ApprovalConfig::load(&file).is_none());
        std::fs::write(&file, "quebrado").unwrap();
        assert!(ApprovalConfig::load(&file).is_none());
        assert!(ApprovalConfig::load(&dir.join("nao-existe.json")).is_none());
        std::fs::write(&file, r#"{"approvers":["5511"]}"#).unwrap();
        assert_eq!(ApprovalConfig::load(&file).unwrap().lead_secs, 300);
    }

    #[test]
    fn approvers_are_the_owner_or_listed_numbers() {
        let config = ApprovalConfig {
            approvers: vec!["555491600185".into()],
            chat: None,
            lead_secs: 300,
        };
        let event = |from_me, phone: Option<&str>| ReplyEvent {
            chat: "c".into(),
            from_me,
            sender_phone: phone.map(str::to_string),
            sender_name: Some("Nicole".into()),
            button_id: None,
            text: None,
            media: None,
        };
        assert_eq!(
            approver(&config, &event(true, None)),
            Some(("eu".into(), "você".into()))
        );
        assert_eq!(
            approver(&config, &event(false, Some("5554991600185"))),
            Some(("555491600185".into(), "Nicole".into()))
        );
        assert_eq!(
            approver(&config, &event(false, Some("5511999999999"))),
            None
        );
        assert_eq!(approver(&config, &event(false, None)), None);
    }

    #[test]
    fn in_a_group_anyone_there_decides_and_nobody_outside() {
        let dir = std::env::temp_dir().join(format!("approval-group-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("instagram-approval.json");
        std::fs::write(&file, r#"{"chat":" 120363000@g.us ","leadMinutes":5}"#).unwrap();
        let config = ApprovalConfig::load(&file).unwrap();
        assert_eq!(config.chat.as_deref(), Some("120363000@g.us"));
        assert_eq!(config.targets(), vec!["120363000@g.us".to_string()]);
        std::fs::write(&file, r#"{"chat":"5511999@s.whatsapp.net"}"#).unwrap();
        assert!(
            ApprovalConfig::load(&file).is_none(),
            "só grupo vale como chat"
        );

        let event = |chat: &str, from_me, phone: Option<&str>, name: Option<&str>| ReplyEvent {
            chat: chat.into(),
            from_me,
            sender_phone: phone.map(str::to_string),
            sender_name: name.map(str::to_string),
            button_id: None,
            text: None,
            media: None,
        };
        let g = "120363000@g.us";
        assert_eq!(
            approver(
                &config,
                &event(g, false, Some("5511988887777"), Some("Ana"))
            ),
            Some(("551188887777".into(), "Ana".into()))
        );
        assert_eq!(
            approver(&config, &event(g, true, None, None)),
            Some(("eu".into(), "você".into()))
        );
        assert_eq!(
            approver(&config, &event(g, false, None, Some("Bia"))),
            Some(("Bia".into(), "Bia".into()))
        );
        assert_eq!(
            approver(
                &config,
                &event("outro@g.us", false, Some("5511988887777"), None)
            ),
            None
        );
        assert_eq!(
            approver(&config, &event("5511.whatsapp.net", true, None, None)),
            None
        );

        let private = ApprovalConfig {
            approvers: vec!["5511".into()],
            chat: None,
            lead_secs: 300,
        };
        assert_eq!(private.targets(), vec!["5511@s.whatsapp.net".to_string()]);
    }

    #[test]
    fn question_has_kind_time_caption_and_buttons() {
        let post = Post {
            id: "ig1".into(),
            kind: PostKind::Reel,
            media: Vec::new(),
            caption: "a".repeat(800),
            scheduled_at: 1_799_182_800,
            created_at: 0,
            status: crate::domain::instagram::PostStatus::Scheduled,
            approval: Default::default(),
            approval_requested_at: None,
        };
        let q = WhatsAppApproval::question(&post);
        assert!(
            q.text.contains("Reel agendado para *05/01 18:00*"),
            "{}",
            q.text
        );
        assert!(q.text.ends_with('…'));
        assert_eq!(q.buttons[0].0, "aprovar:ig1");
        assert_eq!(q.buttons[1].0, "recusar:ig1");
        let empty = Post {
            caption: String::new(),
            ..post
        };
        assert!(
            WhatsAppApproval::question(&empty)
                .text
                .contains("(sem legenda)")
        );
        assert_eq!(kind_label(PostKind::Story), "Story");
        assert_eq!(canonical("5511912345678"), "551112345678");
    }

    #[test]
    fn captions_become_commands_and_chat_is_ignored() {
        let cmd = |c: &str, video| parse_media_command(c, video);
        let ok = |kind, at, caption: &str, dropped| {
            Some(Ok(MediaCommand {
                kind,
                at,
                caption: caption.into(),
                dropped_text: dropped,
            }))
        };
        assert_eq!(cmd("story", false), ok(PostKind::Story, None, "", false));
        assert_eq!(cmd(" Story ", true), ok(PostKind::Story, None, "", false));
        assert_eq!(
            cmd("story 18h", false),
            ok(PostKind::Story, Some((18, 0)), "", false)
        );
        assert_eq!(
            cmd("story às 9:05 bom dia", false),
            ok(PostKind::Story, Some((9, 5)), "", true)
        );
        assert_eq!(
            cmd("post Promo de hoje 🎉", false),
            ok(PostKind::Image, None, "Promo de hoje 🎉", false)
        );
        assert_eq!(
            cmd("post 18h30 Promo", true),
            ok(PostKind::Reel, Some((18, 30)), "Promo", false)
        );
        assert_eq!(
            cmd("/reel olha isso", true),
            ok(PostKind::Reel, None, "olha isso", false)
        );
        assert!(matches!(cmd("reel", false), Some(Err(_))));
        assert_eq!(cmd("olha que foto linda", false), None);
        assert_eq!(cmd("", false), None);
        assert_eq!(
            cmd("post hoje tem", false),
            ok(PostKind::Image, None, "hoje tem", false)
        );
        assert_eq!(parse_time("25h"), None);
        assert_eq!(parse_time("12:60"), None);
        assert_eq!(parse_time("7h"), Some((7, 0)));
    }

    #[test]
    fn times_are_brasilia_and_roll_to_tomorrow() {
        // 30/12/2026 15:00 em Brasília = 18:00 UTC.
        let now = 1_798_653_600;
        assert_eq!(local_time(now), "30/12 15:00");
        assert_eq!(local_time(next_local(18, 0, now)), "30/12 18:00");
        assert_eq!(local_time(next_local(9, 30, now)), "31/12 09:30");
        assert_eq!(next_local(15, 0, now), now + 86_400);
    }

    #[test]
    fn text_commands_only_when_the_whole_message_is_the_command() {
        assert_eq!(text_command(" Fila "), Some(TextCommand::Queue));
        assert_eq!(text_command("/ajuda"), Some(TextCommand::Help));
        assert_eq!(text_command("tem fila hoje?"), None);
        assert_eq!(queue_text(&[]), "📭 Nada na fila.");
    }
}
