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

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::Deserialize;

use super::InstagramPosts;
use crate::application::error::AppError;
use crate::application::ports::{ApprovalPort, WhatsAppSessionPort};
use crate::application::use_cases::send_image::load_image;
use crate::application::use_cases::send_video::load_video;
use crate::domain::chat::phone_digits;
use crate::domain::instagram::{Post, PostKind, format_time};
use crate::domain::message::{OutgoingButtons, ReplyEvent};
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
    loop {
        let event = match replies.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        };
        let Some((key, by)) = approver(&config, &event) else {
            continue;
        };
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
        }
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
}
