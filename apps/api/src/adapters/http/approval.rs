//! Aprovação de posts do Instagram pelo WhatsApp, e os grupos de projeto.
//!
//! Configuração geral em `instagram-approval.json`, ao lado do arquivo do token:
//! `{"approvers": ["5554...", "5554..."], "leadMinutes": 5}` (no privado de cada aprovador) ou
//! `{"chat": "<id>@g.us", "leadMinutes": 5}` (num grupo: lá, qualquer participante aprova). Cada
//! conta pode ter os próprios grupos (`groups` em `instagram-accounts.json`); aí os pedidos dela
//! vão para eles. Sem grupo nem aprovador, a conta publica no horário, sem pedir.
//!
//! `leadMinutes` antes do horário (ou na hora, quando o post pede `approval: "now"`), o grupo
//! recebe a prévia (foto, carrossel ou vídeo) e os botões Aprovar, Ajustar e Recusar. O primeiro
//! clique decide. Ajustar e Recusar cancelam o post e pedem o motivo, que fica gravado; o bot do
//! grupo fica sabendo (o bridge conta a ele numa mensagem) e pode refazer. O dono do número do
//! bridge é sempre aprovador: ele responde na conversa consigo mesmo.
//!
//! Nos grupos, o bridge também atende comandos (ver `HELP`): foto ou vídeo com "story", "post"
//! ou "reel" no começo da legenda vira post e a prévia vai na hora; "fila" lista o que está
//! agendado. O resto da conversa vai ao bot do grupo, que cria temas, textos e mídias. Depois de
//! publicar, o bridge avisa no grupo com o link (ou com o erro).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use super::instagram::{IgAccount, InstagramHub};
use crate::application::error::AppError;
use crate::application::ports::{ApprovalPort, WhatsAppSessionPort};
use crate::application::use_cases::instagram_posts::NewPost;
use crate::application::use_cases::send_image::load_image;
use crate::application::use_cases::send_video::load_video;
use crate::domain::chat::phone_digits;
use crate::domain::instagram::{Approval, MediaItem, Post, PostKind, PostStatus, format_time};
use crate::domain::message::{
    Content, IncomingMessage, Media, MediaKind, OutgoingButtons, ReplyEvent,
};
use crate::infra::conversations::{Author, ConversationLog, sent_media};
use crate::infra::instagram::accounts::AccountConfig;
use crate::infra::whatsapp::{WhatsAppRustSession, unix_now};

const APPROVE: &str = "aprovar:";
const ADJUST: &str = "ajustar:";
const REJECT: &str = "recusar:";
/// Escolha da conta para uma mídia pedida num grupo com várias: `conta:<pedido>:<conta>`.
const PICK: &str = "conta:";
/// Fuso das mensagens (horário de Brasília).
const LOCAL_OFFSET_SECS: i64 = -3 * 3600;
pub const DEFAULT_LEAD_SECS: i64 = 5 * 60;
/// Legenda da capa do reel na prévia.
const COVER_CAPTION: &str = "Capa do reel";
/// Quanto tempo uma mídia espera a escolha da conta.
const PICK_TTL_SECS: i64 = 30 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalConfig {
    /// Telefones (só dígitos) de quem pode aprovar no privado.
    pub approvers: Vec<String>,
    /// Grupo de aprovação geral: os pedidos vão para lá, e qualquer participante decide.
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

    fn allows(&self, phone: &str) -> bool {
        let phone = canonical(phone);
        self.approvers.iter().any(|a| canonical(a) == phone)
    }
}

/// Para onde vão os pedidos de uma conta: os grupos dela; senão o grupo geral, ou o privado de
/// cada aprovador. Vazio: a conta não pede aprovação.
pub fn targets_for(account: &AccountConfig, global: Option<&ApprovalConfig>) -> Vec<String> {
    if !account.groups.is_empty() {
        return account.groups.clone();
    }
    match global {
        Some(ApprovalConfig {
            chat: Some(chat), ..
        }) => vec![chat.clone()],
        Some(config) => config
            .approvers
            .iter()
            .map(|a| format!("{a}@s.whatsapp.net"))
            .collect(),
        None => Vec::new(),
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

/// Id de botão com a conta: `aprovar:loja/ig123`.
fn button_id(action: &str, account: &str, post: &str) -> String {
    format!("{action}{account}/{post}")
}

/// `(conta, post)` de um botão; botões antigos não têm a conta.
fn split_target(rest: &str) -> (Option<&str>, &str) {
    match rest.split_once('/') {
        Some((account, post)) => (Some(account), post),
        None => (None, rest),
    }
}

/// Manda a prévia e os botões pelo WhatsApp, para os grupos (ou aprovadores) de uma conta.
pub struct WhatsAppApproval {
    session: Arc<WhatsAppRustSession>,
    /// Registro do atendimento: as prévias e a pergunta aparecem na conversa (grupo) no painel.
    log: Option<Arc<ConversationLog>>,
    account: String,
    /// Nome da conta nas mensagens; `None` quando só há uma.
    label: Option<String>,
    targets: Vec<String>,
}

impl WhatsAppApproval {
    pub fn new(
        session: Arc<WhatsAppRustSession>,
        account: &AccountConfig,
        show_label: bool,
        targets: Vec<String>,
    ) -> Self {
        Self {
            session,
            log: None,
            account: account.id.clone(),
            label: show_label.then(|| account.label().to_string()),
            targets,
        }
    }

    /// Anota no atendimento o que a aprovação mandou.
    pub fn with_log(mut self, log: Option<Arc<ConversationLog>>) -> Self {
        self.log = log;
        self
    }

    fn note(&self, chat: &str, id: &str, text: Option<&str>, media: Option<(&str, &Path)>) {
        if let Some(log) = &self.log {
            let media = media.map(|(kind, path)| sent_media(kind, Some(path)));
            log.outgoing(chat, Some(id), Author::Bot, text, media);
        }
    }

    async fn preview(&self, chat: &str, post: &Post) -> Result<(), AppError> {
        let total = post.media.len();
        for (i, item) in post.media.iter().enumerate() {
            let caption = (i == 0 && total > 1).then(|| format!("{} imagens", total));
            match item.local_path() {
                Some(path) if item.video => {
                    let video = load_video(path, caption.clone())
                        .await
                        .map_err(|e| AppError::Whatsapp(e.to_string()))?;
                    let id = self.session.send_video(chat, video).await?;
                    self.note(chat, &id, caption.as_deref(), Some(("video", path)));
                }
                Some(path) => {
                    let image = load_image(path, caption.clone())
                        .await
                        .map_err(|e| AppError::Whatsapp(e.to_string()))?;
                    let id = self.session.send_image(chat, image).await?;
                    self.note(chat, &id, caption.as_deref(), Some(("image", path)));
                }
                None => {
                    self.session
                        .send_text(chat, &format!("Mídia: {}", item.url))
                        .await?;
                }
            }
        }
        if let Some(cover) = post
            .cover
            .as_deref()
            .filter(|_| post.kind == PostKind::Reel)
        {
            // A capa é só um extra da prévia: se não abrir, a pergunta vai mesmo assim.
            let path = Path::new(cover);
            let caption = Some(COVER_CAPTION.to_string());
            match load_image(path, caption).await {
                Ok(image) => {
                    let id = self.session.send_image(chat, image).await?;
                    self.note(chat, &id, Some(COVER_CAPTION), Some(("image", path)));
                }
                Err(e) => tracing::warn!(id = %post.id, "capa fora da prévia: {e}"),
            }
        }
        Ok(())
    }

    fn question(post: &Post, account: &str, label: Option<&str>) -> OutgoingButtons {
        let mut caption: String = post.caption.chars().take(700).collect();
        if caption.len() < post.caption.len() {
            caption.push('…');
        }
        let caption = if caption.is_empty() {
            "(sem legenda)".to_string()
        } else {
            caption
        };
        let title = match label {
            Some(label) => format!("📣 *Posso publicar no {label}?*"),
            None => "📣 *Posso publicar?*".to_string(),
        };
        let text = format!(
            "{title}\n\n{} agendado para *{}*{}.\n\nLegenda:\n{}",
            kind_label(post.kind),
            local_time(post.scheduled_at),
            if post.kind == PostKind::Reel && post.cover.is_some() {
                ", com a capa acima"
            } else {
                ""
            },
            caption
        );
        let buttons = [
            (
                Some(button_id(APPROVE, account, &post.id)),
                "Aprovar ✅".to_string(),
            ),
            (
                Some(button_id(ADJUST, account, &post.id)),
                "Ajustar ✏️".to_string(),
            ),
            (
                Some(button_id(REJECT, account, &post.id)),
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
        let question = Self::question(post, &self.account, self.label.as_deref());
        for chat in &self.targets {
            let result = async {
                self.preview(chat, post).await?;
                let id = self.session.send_buttons(chat, question.clone()).await?;
                self.note(chat, &id, Some(&question.text), None);
                Ok::<_, AppError>(id)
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

/// Mídia pedida num grupo com várias contas, esperando a escolha.
struct PendingMedia {
    chat: String,
    by: String,
    media: Media,
    created: i64,
}

/// Estado do ouvinte.
struct Desk {
    session: Arc<WhatsAppRustSession>,
    hub: Arc<InstagramHub>,
    global: Option<ApprovalConfig>,
    /// Nossas mensagens recentes: voltam na conversa do dono consigo mesmo e não são resposta.
    recent: Arc<Mutex<VecDeque<String>>>,
    /// Posts já acompanhados até sair, para não avisar duas vezes.
    following: Arc<Mutex<HashSet<String>>>,
}

/// Quem recusou ou pediu ajuste e ainda vai mandar o motivo.
struct Awaiting {
    account: String,
    post: String,
    chat: String,
    adjust: bool,
}

/// Ouve cliques, respostas e mídias dos grupos e aplica as decisões nos posts.
pub async fn listen(
    session: Arc<WhatsAppRustSession>,
    hub: Arc<InstagramHub>,
    global: Option<ApprovalConfig>,
) {
    let mut replies = session.replies();
    let desk = Arc::new(Desk {
        session,
        hub,
        global,
        recent: Arc::default(),
        following: Arc::default(),
    });
    let mut awaiting: HashMap<String, Awaiting> = HashMap::new();
    let mut pending: HashMap<String, PendingMedia> = HashMap::new();
    let mut seq: u64 = 0;
    loop {
        let event = match replies.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        };
        let groups = desk.group_chats();
        let Some((key, by)) = approver(&groups, desk.global.as_ref(), &event) else {
            continue;
        };
        let in_group = groups.contains(&event.chat);
        if let Some(media) = &event.media {
            if in_group {
                pending.retain(|_, p| unix_now() - p.created < PICK_TTL_SECS);
                seq += 1;
                let id = format!("{:x}{seq}", unix_now());
                desk.on_media(&event.chat, &by, media, &id, &mut pending)
                    .await;
            }
            continue;
        }
        if let Some(id) = event.button_id.as_deref() {
            if let Some(rest) = id.strip_prefix(PICK) {
                if let Some((pid, account)) = rest.split_once(':')
                    && let Some(media) = pending.remove(pid)
                {
                    match desk.hub.get(account) {
                        Some(account) => {
                            desk.create(account, &media.chat, &media.by, &media.media)
                                .await
                        }
                        None => desk.say(&event.chat, "⚠️ Conta desconhecida.").await,
                    }
                }
                continue;
            }
            let action = [APPROVE, ADJUST, REJECT]
                .into_iter()
                .find_map(|a| id.strip_prefix(a).map(|rest| (a, rest)));
            let Some((action, rest)) = action else {
                continue;
            };
            let (account_id, post_id) = split_target(rest);
            let account = match account_id {
                Some(id) => desk.hub.get(id).cloned(),
                None => desk.hub.with_post(post_id).cloned(),
            };
            let Some(account) = account else {
                desk.say(&event.chat, "⚠️ Não achei esse post.").await;
                continue;
            };
            awaiting.remove(&key);
            match action {
                APPROVE => desk.approve(&account, post_id, &by, &event.chat).await,
                _ => {
                    let adjust = action == ADJUST;
                    if desk.turn_down(&account, post_id, &by, &event, adjust).await {
                        awaiting.insert(
                            key,
                            Awaiting {
                                account: account.config.id.clone(),
                                post: post_id.to_string(),
                                chat: event.chat.clone(),
                                adjust,
                            },
                        );
                    }
                }
            }
            continue;
        }
        let Some(text) = event.text.as_deref() else {
            continue;
        };
        if desk.is_ours(text) {
            continue;
        }
        if let Some(wait) = awaiting.get(&key)
            && wait.chat == event.chat
        {
            let wait = awaiting.remove(&key).expect("acabou de ver");
            if let Some(account) = desk.hub.get(&wait.account) {
                let reason = if wait.adjust {
                    format!("ajuste: {}", text.trim())
                } else {
                    text.trim().to_string()
                };
                if account.posts.reject_reason(&wait.post, &reason).is_ok() && !wait.adjust {
                    desk.say(&event.chat, "Anotado, obrigado! 🙏").await;
                }
            }
            continue;
        }
        if in_group {
            match text_command(text) {
                Some(TextCommand::Help) => {
                    let has_bot = desk
                        .accounts_of(&event.chat)
                        .iter()
                        .any(|a| a.config.bot_url.is_some());
                    desk.say(&event.chat, &help_text(has_bot)).await;
                }
                Some(TextCommand::Queue) => {
                    let text = desk.queue(&event.chat);
                    desk.say(&event.chat, &text).await;
                }
                None => {}
            }
        }
    }
}

impl Desk {
    /// Grupos que o bridge atende: os das contas e o grupo geral de aprovação.
    fn group_chats(&self) -> Vec<String> {
        let mut chats: Vec<String> = self
            .hub
            .accounts
            .iter()
            .flat_map(|a| a.config.groups.iter().cloned())
            .collect();
        if let Some(chat) = self.global.as_ref().and_then(|g| g.chat.clone()) {
            chats.push(chat);
        }
        chats
    }

    /// Contas de um grupo. O grupo geral, sem conta própria, é da principal.
    fn accounts_of(&self, chat: &str) -> Vec<Arc<IgAccount>> {
        let accounts = self.hub.for_group(chat);
        if accounts.is_empty()
            && self
                .global
                .as_ref()
                .is_some_and(|g| g.chat.as_deref() == Some(chat))
        {
            return vec![Arc::clone(self.hub.main())];
        }
        accounts
    }

    fn targets(&self, account: &IgAccount) -> Vec<String> {
        targets_for(&account.config, self.global.as_ref())
    }

    fn label(&self, account: &IgAccount) -> String {
        if self.hub.single() {
            String::new()
        } else {
            format!(" ({})", account.config.label())
        }
    }

    fn is_ours(&self, text: &str) -> bool {
        self.recent
            .lock()
            .map(|r| r.iter().any(|t| t == text))
            .unwrap_or(false)
    }

    async fn say(&self, chat: &str, text: &str) {
        reply(&self.session, &self.recent, chat, text).await;
    }

    async fn broadcast(&self, account: &IgAccount, text: &str) {
        for chat in self.targets(account) {
            self.say(&chat, text).await;
        }
    }

    async fn approve(&self, account: &Arc<IgAccount>, post_id: &str, by: &str, chat: &str) {
        let label = self.label(account);
        let text = match account.posts.approve(post_id, by, unix_now()) {
            Ok(post) if post.scheduled_at > unix_now() => format!(
                "✅ *Aprovado* por {by}{label}. Publica em {}.",
                local_time(post.scheduled_at)
            ),
            Ok(_) => format!("✅ *Aprovado* por {by}{label}. Publicando agora."),
            Err(e) => return self.say(chat, &format!("⚠️ {e}")).await,
        };
        self.broadcast(account, &text).await;
        self.follow(Arc::clone(account), post_id, self.targets(account));
    }

    /// Recusa (ou devolve para ajuste) e pede o motivo. `true` quando deu certo.
    async fn turn_down(
        &self,
        account: &Arc<IgAccount>,
        post_id: &str,
        by: &str,
        event: &ReplyEvent,
        adjust: bool,
    ) -> bool {
        let post = match account.posts.reject(post_id, by, unix_now()) {
            Ok(post) => post,
            Err(e) => {
                self.say(&event.chat, &format!("⚠️ {e}")).await;
                return false;
            }
        };
        let label = self.label(account);
        let has_bot = account.config.bot_url.is_some();
        if adjust {
            self.broadcast(
                account,
                &format!("✏️ *Ajuste* pedido por {by}{label}. Esse não sai."),
            )
            .await;
            let ask = if has_bot {
                "Me diz numa mensagem o que mudar, que eu refaço e mando de novo para aprovar ✍️"
            } else {
                "Me diz numa mensagem o que mudar ✍️ Para refazer, mande a mídia nova com story, post ou reel na legenda."
            };
            self.say(&event.chat, ask).await;
        } else {
            self.broadcast(
                account,
                &format!("❌ *Recusado* por {by}{label}. Não vou publicar."),
            )
            .await;
            self.say(
                &event.chat,
                "Me conta o motivo, ou o que mudar, numa mensagem? ✍️",
            )
            .await;
        }
        // O bot do grupo fica sabendo, para refazer (ajuste) ou aprender (recusa).
        if has_bot && account.config.groups.contains(&event.chat) {
            self.tell_bot(account, &post, event, by, adjust);
        }
        true
    }

    /// Conta ao bot do grupo, numa mensagem que entra como se fosse do grupo, o que aconteceu
    /// com o post e onde está a mídia, para ele refazer.
    fn tell_bot(
        &self,
        account: &IgAccount,
        post: &Post,
        event: &ReplyEvent,
        by: &str,
        adjust: bool,
    ) {
        let now = unix_now();
        let media: Vec<&str> = post.media.iter().map(|m| m.url.as_str()).collect();
        let what = if adjust { "pediu ajuste" } else { "recusou" };
        let next = if adjust {
            format!(
                "A próxima mensagem de {by} aqui diz o que mudar. Refaça e mande de novo para aprovar: POST /instagram/{}/posts com \"approval\": \"now\".",
                account.config.id
            )
        } else {
            "Não publique. A próxima mensagem pode trazer o motivo.".to_string()
        };
        let text = format!(
            "[bridge] {by} {what} no {} {} da conta {} ({}). {next}\nMídia: {}\nLegenda: {}\nHorário: {}",
            kind_label(post.kind).to_lowercase(),
            post.id,
            account.config.id,
            account.config.label(),
            media.join(", "),
            if post.caption.is_empty() {
                "(sem legenda)"
            } else {
                &post.caption
            },
            local_time(post.scheduled_at),
        );
        let phone = event
            .sender_phone
            .clone()
            .or_else(|| self.session.own_phone());
        self.session.inject(IncomingMessage {
            id: format!("bridge-{}-{now}", post.id),
            chat: event.chat.clone(),
            sender: phone
                .as_deref()
                .map(|p| format!("{p}@s.whatsapp.net"))
                .unwrap_or_else(|| event.chat.clone()),
            sender_phone: phone,
            sender_name: Some(by.to_string()),
            timestamp: now,
            content: Content::Text(text),
        });
    }

    /// Foto ou vídeo num grupo: se a legenda for um comando, cria o post e pede a aprovação na
    /// hora. Com várias contas no grupo, a legenda pode dizer qual (`story loja`); senão, pergunta.
    async fn on_media(
        &self,
        chat: &str,
        by: &str,
        media: &Media,
        pending_id: &str,
        pending: &mut HashMap<String, PendingMedia>,
    ) {
        let accounts = self.accounts_of(chat);
        if accounts.is_empty() || !matches!(media.kind, MediaKind::Image | MediaKind::Video) {
            return;
        }
        let caption = media.caption.clone().unwrap_or_default();
        let configs: Vec<&AccountConfig> = accounts.iter().map(|a| &a.config).collect();
        let (named, caption) = pick_account(&caption, &configs);
        let named = named.map(|i| Arc::clone(&accounts[i]));
        let video = media.kind == MediaKind::Video;
        match parse_media_command(&caption, video) {
            None => return,
            Some(Err(e)) => return self.say(chat, &format!("⚠️ Não deu: {e}.")).await,
            Some(Ok(_)) => {}
        }
        let media = Media {
            caption: Some(caption),
            ..media.clone()
        };
        let account = match (named, accounts.len()) {
            (Some(account), _) => account,
            (None, 1) => Arc::clone(&accounts[0]),
            (None, _) => {
                pending.insert(
                    pending_id.to_string(),
                    PendingMedia {
                        chat: chat.to_string(),
                        by: by.to_string(),
                        media,
                        created: unix_now(),
                    },
                );
                return self.ask_account(chat, pending_id, &accounts).await;
            }
        };
        self.create(&account, chat, by, &media).await;
    }

    async fn ask_account(&self, chat: &str, pending_id: &str, accounts: &[Arc<IgAccount>]) {
        if accounts.len() > 3 {
            let names: Vec<&str> = accounts.iter().map(|a| a.config.id.as_str()).collect();
            let text = format!(
                "Em qual conta? Mande de novo com o nome na legenda, por exemplo: *story {}*\nContas: {}",
                names[0],
                names.join(", ")
            );
            return self.say(chat, &text).await;
        }
        let buttons: Vec<(Option<String>, String)> = accounts
            .iter()
            .map(|a| {
                (
                    Some(format!("{PICK}{pending_id}:{}", a.config.id)),
                    a.config.label().chars().take(20).collect(),
                )
            })
            .collect();
        match OutgoingButtons::new("📸 Em qual conta?", None, &buttons) {
            Ok(question) => {
                if let Err(e) = self.session.send_buttons(chat, question).await {
                    tracing::warn!("pergunta da conta não foi: {e}");
                }
            }
            Err(e) => tracing::warn!("pergunta da conta inválida: {e}"),
        }
    }

    /// Cria o post da mídia e manda a prévia para aprovar.
    async fn create(&self, account: &Arc<IgAccount>, chat: &str, by: &str, media: &Media) {
        let video = media.kind == MediaKind::Video;
        let caption = media.caption.clone().unwrap_or_default();
        let Some(Ok(command)) = parse_media_command(&caption, video) else {
            return;
        };
        let Some(path) = media.path.as_deref() else {
            return self
                .say(chat, "⚠️ Não consegui baixar a mídia. Manda de novo?")
                .await;
        };
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if !video && !is_jpeg(&path) {
            return self
                .say(
                    chat,
                    "⚠️ A foto precisa ser JPEG (o Instagram só aceita JPEG).",
                )
                .await;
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
            cover: None,
        };
        let posts = &account.posts;
        let post = match posts.create(new, now) {
            Ok(post) => post,
            Err(e) => return self.say(chat, &format!("⚠️ Não deu: {e}")).await,
        };
        tracing::info!(id = %post.id, account = %account.config.id, by, "post do Instagram pedido no grupo");
        let mut text = format!(
            "📝 Montei o {} que {by} pediu{}. Confere a prévia e aprova aqui embaixo 👇",
            kind_label(post.kind).to_lowercase(),
            self.label(account)
        );
        if command.dropped_text {
            text.push_str("\n_O texto ficou de fora: story não tem legenda._");
        }
        self.say(chat, &text).await;
        // A prévia com os botões sai já, mesmo para um post agendado mais tarde.
        if let Err(e) = posts.request_approval_now(&post.id, now).await {
            self.say(
                chat,
                &format!(
                    "⚠️ Não consegui mandar a prévia agora ({e}). Tento de novo antes do horário."
                ),
            )
            .await;
        }
    }

    /// Posts agendados das contas do grupo.
    fn queue(&self, chat: &str) -> String {
        let accounts = self.accounts_of(chat);
        let multi = accounts.len() > 1;
        let mut posts: Vec<(String, Post)> = Vec::new();
        for account in &accounts {
            let label = if multi {
                format!("{} · ", account.config.label())
            } else {
                String::new()
            };
            posts.extend(account.posts.list().into_iter().map(|p| (label.clone(), p)));
        }
        queue_text(&posts)
    }

    /// Avisa nas conversas quando um post aprovado sai (ou falha).
    fn follow(&self, account: Arc<IgAccount>, id: &str, chats: Vec<String>) {
        let key = format!("{}/{id}", account.config.id);
        let fresh = self
            .following
            .lock()
            .is_ok_and(|mut f| f.insert(key.clone()));
        if !fresh {
            return;
        }
        let session = Arc::clone(&self.session);
        let recent = Arc::clone(&self.recent);
        let following = Arc::clone(&self.following);
        let label = self.label(&account);
        let id = id.to_string();
        tokio::spawn(async move {
            let text = loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let Ok(post) = account.posts.get(&id) else {
                    break None;
                };
                let kind = kind_label(post.kind);
                match post.status {
                    PostStatus::Published { permalink, .. } => {
                        let link = permalink.map(|l| format!("\n{l}")).unwrap_or_default();
                        break Some(format!("📢 {kind} publicado{label}!{link}"));
                    }
                    PostStatus::Failed { error } => {
                        break Some(format!("⚠️ {kind}{label} não saiu: {error}"));
                    }
                    PostStatus::Cancelled => break None,
                    // Parado muito depois do horário (sem aprovação, por exemplo): desiste.
                    _ if unix_now() > post.scheduled_at + 3600 => break None,
                    _ => {}
                }
            };
            if let Some(text) = text {
                for chat in &chats {
                    reply(&session, &recent, chat, &text).await;
                }
            }
            if let Ok(mut f) = following.lock() {
                f.remove(&key);
            }
        });
    }
}

/// Conta dita na legenda logo depois do comando (`story loja 18h`), pelo id ou pelo nome. Devolve
/// a legenda sem esse nome.
fn pick_account(caption: &str, accounts: &[&AccountConfig]) -> (Option<usize>, String) {
    let (first, rest) = split_word(caption);
    let (second, after) = split_word(rest);
    let wanted = second.trim_start_matches('@').to_lowercase();
    if wanted.is_empty() {
        return (None, caption.to_string());
    }
    let found = accounts
        .iter()
        .position(|a| a.id == wanted || a.label().to_lowercase() == wanted);
    match found {
        Some(index) => (Some(index), format!("{first} {after}").trim().to_string()),
        None => (None, caption.to_string()),
    }
}

fn help_text(has_bot: bool) -> String {
    let mut text = String::from(
        "🤖 *O que eu faço aqui*

📸 *Foto ou vídeo* com a legenda começando por:
• *story*: story agora
• *story 18h*: story às 18h
• *post* sua legenda: foto no feed (vídeo vira reel)
• *post 9:30* sua legenda: post agendado
• *reel* sua legenda: reel (só vídeo)
Com mais de uma conta no grupo, diga qual: *story loja*.

Eu monto e mando a prévia na hora; alguém do grupo aprova, pede ajuste ou recusa. Quando sair, aviso com o link.",
    );
    if has_bot {
        text.push_str(
            "

💡 *Sem foto?* Peça em texto: \"story sobre a promoção\", \"post com dicas de…\" ou só \"me dá ideias de story\": eu sugiro temas do que está bombando no nicho, crio a arte e mando para aprovar.",
        );
    }
    text.push_str(
        "

💬 *Texto*
• *fila*: o que está agendado
• *ajuda*: esta mensagem",
    );
    text
}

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

/// Lista dos agendados; cada post vem com o prefixo da conta (vazio com uma conta só).
fn queue_text(posts: &[(String, Post)]) -> String {
    let mut queue: Vec<&(String, Post)> = posts
        .iter()
        .filter(|(_, p)| matches!(p.status, PostStatus::Scheduled | PostStatus::Publishing))
        .collect();
    if queue.is_empty() {
        return "📭 Nada na fila.".into();
    }
    queue.sort_by_key(|(_, p)| p.scheduled_at);
    let mut text = String::from("🗓️ *Na fila*\n");
    for (prefix, post) in queue {
        let state = match (&post.status, &post.approval) {
            (PostStatus::Publishing, _) => "publicando",
            (_, Approval::Approved { .. }) => "aprovado",
            _ => "esperando aprovação",
        };
        text.push_str(&format!(
            "\n• {prefix}{} · {} · {state}",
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

/// Chave e nome de quem respondeu, se puder aprovar. Nos grupos atendidos, qualquer participante
/// decide; fora deles, só o dono e os aprovadores do privado (sem grupo geral configurado).
fn approver(
    groups: &[String],
    global: Option<&ApprovalConfig>,
    event: &ReplyEvent,
) -> Option<(String, String)> {
    if groups.contains(&event.chat) {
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
    let config = global.filter(|g| g.chat.is_none() && !g.approvers.is_empty())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, groups: &[&str]) -> AccountConfig {
        AccountConfig {
            id: id.into(),
            name: String::new(),
            token_file: Default::default(),
            niche: String::new(),
            hashtags: Vec::new(),
            groups: groups.iter().map(|g| g.to_string()).collect(),
            bot_url: None,
        }
    }

    fn event(chat: &str, from_me: bool, phone: Option<&str>, name: Option<&str>) -> ReplyEvent {
        ReplyEvent {
            chat: chat.into(),
            from_me,
            sender_phone: phone.map(str::to_string),
            sender_name: name.map(str::to_string),
            button_id: None,
            text: None,
            media: None,
        }
    }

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
        std::fs::write(&file, r#"{"chat":"5511999@s.whatsapp.net"}"#).unwrap();
        assert!(
            ApprovalConfig::load(&file).is_none(),
            "só grupo vale como chat"
        );
    }

    #[test]
    fn approvers_in_private_are_the_owner_or_listed_numbers() {
        let config = ApprovalConfig {
            approvers: vec!["555491600185".into()],
            chat: None,
            lead_secs: 300,
        };
        let g = Some(&config);
        assert_eq!(
            approver(&[], g, &event("c", true, None, Some("Nicole"))),
            Some(("eu".into(), "você".into()))
        );
        assert_eq!(
            approver(
                &[],
                g,
                &event("c", false, Some("5554991600185"), Some("Nicole"))
            ),
            Some(("555491600185".into(), "Nicole".into()))
        );
        assert_eq!(
            approver(&[], g, &event("c", false, Some("5511999999999"), None)),
            None
        );
        assert_eq!(approver(&[], g, &event("c", false, None, None)), None);
        assert_eq!(approver(&[], None, &event("c", true, None, None)), None);
    }

    #[test]
    fn in_project_groups_anyone_there_decides_and_nobody_outside() {
        let groups = vec!["120363000@g.us".to_string(), "999@g.us".to_string()];
        let global = ApprovalConfig {
            approvers: Vec::new(),
            chat: Some("120363000@g.us".into()),
            lead_secs: 300,
        };
        let g = Some(&global);
        assert_eq!(
            approver(
                &groups,
                g,
                &event("999@g.us", false, Some("5511988887777"), Some("Ana"))
            ),
            Some(("551188887777".into(), "Ana".into()))
        );
        assert_eq!(
            approver(&groups, g, &event("120363000@g.us", true, None, None)),
            Some(("eu".into(), "você".into()))
        );
        assert_eq!(
            approver(&groups, g, &event("999@g.us", false, None, Some("Bia"))),
            Some(("Bia".into(), "Bia".into()))
        );
        assert_eq!(
            approver(
                &groups,
                g,
                &event("outro@g.us", false, Some("5511988887777"), None)
            ),
            None
        );
        assert_eq!(
            approver(&groups, g, &event("5511@s.whatsapp.net", true, None, None)),
            None,
            "com grupo geral, o privado não decide"
        );
    }

    #[test]
    fn each_account_asks_its_own_groups_or_the_general_ones() {
        let global = ApprovalConfig {
            approvers: vec!["5511".into()],
            chat: None,
            lead_secs: 300,
        };
        assert_eq!(
            targets_for(&account("loja", &["1@g.us"]), Some(&global)),
            ["1@g.us"]
        );
        assert_eq!(
            targets_for(&account("principal", &[]), Some(&global)),
            ["5511@s.whatsapp.net"]
        );
        let group = ApprovalConfig {
            chat: Some("9@g.us".into()),
            ..global
        };
        assert_eq!(
            targets_for(&account("principal", &[]), Some(&group)),
            ["9@g.us"]
        );
        assert!(targets_for(&account("x", &[]), None).is_empty());
    }

    #[test]
    fn question_has_kind_time_caption_account_and_three_buttons() {
        let post = Post {
            id: "ig1".into(),
            kind: PostKind::Reel,
            media: Vec::new(),
            caption: "a".repeat(800),
            scheduled_at: 1_799_182_800,
            created_at: 0,
            status: PostStatus::Scheduled,
            approval: Default::default(),
            approval_requested_at: None,
            cover: None,
            cover_error: None,
        };
        let q = WhatsAppApproval::question(&post, "loja", Some("Loja"));
        assert!(
            q.text.starts_with("📣 *Posso publicar no Loja?*"),
            "{}",
            q.text
        );
        assert!(
            q.text.contains("Reel agendado para *05/01 18:00*"),
            "{}",
            q.text
        );
        assert!(q.text.ends_with('…'));
        assert!(!q.text.contains("capa"), "{}", q.text);
        let with_cover = Post {
            cover: Some("/capas/capa.jpg".into()),
            ..post.clone()
        };
        let text = WhatsAppApproval::question(&with_cover, "loja", None).text;
        assert!(text.contains("*05/01 18:00*, com a capa acima."), "{text}");
        let ids: Vec<&str> = q.buttons.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(
            ids,
            ["aprovar:loja/ig1", "ajustar:loja/ig1", "recusar:loja/ig1"]
        );
        let empty = Post {
            caption: String::new(),
            ..post
        };
        let plain = WhatsAppApproval::question(&empty, "principal", None);
        assert!(plain.text.starts_with("📣 *Posso publicar?*"));
        assert!(plain.text.contains("(sem legenda)"));
        assert_eq!(split_target("loja/ig1"), (Some("loja"), "ig1"));
        assert_eq!(split_target("ig1"), (None, "ig1"));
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
        assert!(help_text(true).contains("Sem foto?"));
        assert!(!help_text(false).contains("Sem foto?"));
    }

    #[test]
    fn the_caption_can_name_the_account() {
        let main = AccountConfig {
            name: "Digital".into(),
            ..account("principal", &["1@g.us"])
        };
        let loja = account("loja", &["1@g.us"]);
        let both = [&main, &loja];
        assert_eq!(
            pick_account("story loja 18h", &both),
            (Some(1), "story 18h".to_string())
        );
        assert_eq!(
            pick_account("post @digital Promo", &both),
            (Some(0), "post Promo".to_string())
        );
        assert_eq!(
            pick_account("post Promo de hoje", &both),
            (None, "post Promo de hoje".to_string())
        );
        assert_eq!(pick_account("story", &both), (None, "story".to_string()));
    }
}
