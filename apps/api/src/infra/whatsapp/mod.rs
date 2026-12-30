//! Adaptador da porta `WhatsAppSessionPort` com whatsapp-rust (Rust, em processo).
//! Conexão não oficial: use só um número secundário.

mod media;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::broadcast;
use whatsapp_rust::download::MediaType;
use whatsapp_rust::prelude::{Bot, BotHandle, Client, MessageContext, SqliteStore};
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::wacore::store::device::default_history_sync_config;
use whatsapp_rust::wacore::types::events::{Event, EventKind};
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::device_props::PlatformType;
use whatsapp_rust::{
    AppStateResyncMode, EditOptions, Jid, MessageId, MessageRef, MessageRefError, RevokeType,
    SendRequest, UploadOptions, WAPatchName,
};

use crate::application::error::AppError;
use crate::application::ports::{ChannelPort, WhatsAppSessionPort};
use crate::domain::channel::{ChannelKind, ChannelState, ChannelStatus, Feature};
use crate::domain::chat::phone_digits;
use crate::domain::contact::{Contact, Group};
use crate::domain::message::{
    Content, IncomingMessage, OutgoingButtons, OutgoingImage, OutgoingVideo, ReplyEvent, SentKind,
    SentMessage,
};
use crate::domain::session::{SessionSnapshot, SessionState};
use crate::infra::activity::{ActivityEvent, ActivityKind, ActivityLog};
use crate::infra::contacts::ContactBook;
use crate::infra::conversations::ConversationLog;
use crate::infra::knowledge::{KnowledgeEntry, KnowledgeStore, Source};
use crate::infra::sent_log::SentLog;

/// Aparece no celular como "Chrome (Windows)".
const DEVICE_OS: &str = "Windows";

/// Quantas mensagens ficam na fila de cada assinante antes de ele perder algumas.
const INCOMING_CAPACITY: usize = 256;

pub struct WhatsAppRustSession {
    db_path: PathBuf,
    /// Mídia recebida fica ao lado do banco da sessão (`data/media/`), fora do versionamento.
    media_dir: PathBuf,
    state: Arc<Mutex<SessionSnapshot>>,
    handle: Mutex<Option<BotHandle>>,
    /// Cliente do whatsapp-rust, preenchido quando conecta. Usado para enviar.
    client: Arc<Mutex<Option<Arc<Client>>>>,
    incoming: broadcast::Sender<IncomingMessage>,
    /// Cliques e textos para a aprovação de posts (inclusive do próprio número).
    replies: broadcast::Sender<ReplyEvent>,
    /// Conversas cujas fotos e vídeos também vão em `replies`, já baixados (o grupo de
    /// aprovação, onde uma foto com "story" na legenda vira post).
    media_chats: Arc<Mutex<HashSet<String>>>,
    /// Base de conhecimento local, quando o dono liga a opção. `None`: nada é gravado.
    knowledge: Option<Arc<KnowledgeStore>>,
    /// Nomes para a busca de contatos, em `contacts.json` ao lado da sessão.
    contacts: Arc<ContactBook>,
    /// Mensagens enviadas pelo bridge, em `sent-messages.json` ao lado da sessão.
    sent: Arc<SentLog>,
    /// Atividade para o painel (só tipo, hora e conversa), em `activity.jsonl` ao lado da sessão.
    activity: Arc<ActivityLog>,
    /// Registro do atendimento (painel), para anotar o que o dono escreve pelo celular nas
    /// conversas com os bots. `None`: desligado.
    conversations: Option<Arc<ConversationLog>>,
}

/// Dias de histórico pedidos na pareação com a base de conhecimento ligada (o WhatsApp corta no
/// que permitir).
const FULL_SYNC_DAYS: u32 = 3650;

impl WhatsAppRustSession {
    pub fn new(db_path: PathBuf) -> Self {
        let (incoming, _) = broadcast::channel(INCOMING_CAPACITY);
        let (replies, _) = broadcast::channel(INCOMING_CAPACITY);
        let contacts = Arc::new(ContactBook::open(db_path.with_file_name("contacts.json")));
        let sent = Arc::new(SentLog::open(db_path.with_file_name("sent-messages.json")));
        let activity = Arc::new(ActivityLog::open(
            db_path.with_file_name("activity.jsonl"),
            unix_now(),
        ));
        Self {
            media_dir: db_path.with_file_name("media"),
            db_path,
            state: Arc::new(Mutex::new(SessionSnapshot::disconnected())),
            handle: Mutex::new(None),
            client: Arc::new(Mutex::new(None)),
            incoming,
            replies,
            media_chats: Arc::default(),
            knowledge: None,
            contacts,
            sent,
            activity,
            conversations: None,
        }
    }

    /// Atividade a partir de `since` (segundos Unix), até `limit` eventos.
    pub fn activity_since(&self, since: i64, limit: usize) -> Vec<ActivityEvent> {
        self.activity.since(since, limit)
    }

    /// Telefone (só dígitos) do número conectado, quando a sessão já sabe.
    pub fn own_phone(&self) -> Option<String> {
        let client = self.client.lock().ok()?.clone()?;
        client.pn().map(|jid| jid.user.to_string())
    }

    /// Liga a base de conhecimento: grava o histórico sincronizado e as mensagens novas em
    /// `dir`, e pede o histórico completo na próxima pareação.
    pub fn with_knowledge(mut self, dir: PathBuf) -> Self {
        self.knowledge = Some(Arc::new(KnowledgeStore::new(dir)));
        self
    }

    /// Grupo de projeto: passa a mandar em `replies` as fotos e os vídeos dele (baixados), e o que
    /// o dono escreve lá pelo celular também vai ao bot.
    pub fn watch_media_in(&self, chat: &str) {
        if let Ok(mut chats) = self.media_chats.lock() {
            chats.insert(chat.to_string());
        }
    }

    /// Põe uma mensagem na fila das recebidas, como se tivesse chegado (vai ao bot pela rota da
    /// conversa). É assim que o bridge conta ao bot de um grupo que pediram ajuste num post.
    pub fn inject(&self, message: IncomingMessage) {
        let _ = self.incoming.send(message);
    }

    /// Liga o registro do atendimento: o que o dono escrever pelo celular numa conversa com um
    /// bot também aparece no painel.
    pub fn with_conversations(mut self, log: Arc<ConversationLog>) -> Self {
        self.conversations = Some(log);
        self
    }

    /// Escolhe outra pasta para a mídia recebida (o conector usa a `inboxDir` do relay).
    pub fn with_media_dir(mut self, media_dir: PathBuf) -> Self {
        self.media_dir = media_dir;
        self
    }
}

/// Texto de uma mensagem normal ou de uma resposta com citação.
fn text_of(message: &wa::Message) -> Option<String> {
    let message = base_message(message);
    // Campos ausentes viram valor padrão (`None`) pelo Deref de `MessageField`.
    message
        .conversation
        .clone()
        .or_else(|| message.extended_text_message.text.clone())
        .or_else(|| button_reply(message))
}

/// Id do botão ou da linha de lista clicada, se a mensagem for um clique.
fn button_reply_id(message: &wa::Message) -> Option<String> {
    use wa::message::interactive_response_message::InteractiveResponseMessage as Flow;
    let message = base_message(message);
    if let Some(reply) = message.interactive_response_message.as_option() {
        return match &reply.interactive_response_message {
            Some(Flow::NativeFlowResponseMessage(flow)) => flow
                .params_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
                .and_then(|params| params["id"].as_str().map(str::to_string)),
            _ => None,
        };
    }
    if let Some(reply) = message.template_button_reply_message.as_option() {
        return reply.selected_id.clone();
    }
    if let Some(reply) = message.buttons_response_message.as_option() {
        return reply.selected_button_id.clone();
    }
    message
        .list_response_message
        .as_option()
        .and_then(|reply| reply.single_select_reply.selected_row_id.clone())
}

/// Clique num botão ou numa lista: vira o texto do botão (o que a pessoa "respondeu"), ou o id
/// quando o texto não vem.
fn button_reply(message: &wa::Message) -> Option<String> {
    use wa::message::buttons_response_message::Response;
    use wa::message::interactive_response_message::InteractiveResponseMessage as Flow;
    let filled = |text: Option<String>| text.filter(|t| !t.trim().is_empty());
    if let Some(reply) = message.interactive_response_message.as_option() {
        let id = match &reply.interactive_response_message {
            Some(Flow::NativeFlowResponseMessage(flow)) => flow
                .params_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
                .and_then(|params| params["id"].as_str().map(str::to_string)),
            _ => None,
        };
        tracing::info!(id = id.as_deref().unwrap_or("-"), "clique em botão");
        return filled(reply.body.text.clone()).or(id);
    }
    if let Some(reply) = message.template_button_reply_message.as_option() {
        return filled(reply.selected_display_text.clone()).or(reply.selected_id.clone());
    }
    if let Some(reply) = message.buttons_response_message.as_option() {
        let text = match &reply.response {
            Some(Response::SelectedDisplayText(text)) => Some(text.clone()),
            _ => None,
        };
        return filled(text).or(reply.selected_button_id.clone());
    }
    if let Some(reply) = message.list_response_message.as_option() {
        return filled(reply.title.clone()).or(reply.single_select_reply.selected_row_id.clone());
    }
    None
}

/// Tipo da mídia de uma mensagem (para o painel), quando ela tem uma.
fn media_label(message: &wa::Message) -> Option<&'static str> {
    let message = base_message(message);
    if message.image_message.as_option().is_some() {
        Some("image")
    } else if message.video_message.as_option().is_some() {
        Some("video")
    } else if let Some(audio) = message.audio_message.as_option() {
        Some(if audio.ptt == Some(true) {
            "voice"
        } else {
            "audio"
        })
    } else if message.document_message.as_option().is_some() {
        Some("document")
    } else if message.sticker_message.as_option().is_some() {
        Some("sticker")
    } else {
        None
    }
}

/// Mensagem de verdade dentro dos envelopes do WhatsApp: enviada de outro aparelho deste
/// número, temporária, de visualização única, documento com legenda e edição. Sem envelope,
/// devolve a própria mensagem.
pub fn base_message(mut message: &wa::Message) -> &wa::Message {
    // Poucos níveis bastam; o limite evita laço com uma mensagem malformada.
    for _ in 0..5 {
        let inner = message
            .device_sent_message
            .as_option()
            .and_then(|w| w.message.as_option())
            .or_else(|| {
                message
                    .ephemeral_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| {
                message
                    .view_once_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| {
                message
                    .view_once_message_v2
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| {
                message
                    .document_with_caption_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| {
                message
                    .edited_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            // Edição: o texto novo vem em protocol_message.edited_message.
            .or_else(|| {
                message
                    .protocol_message
                    .as_option()
                    .and_then(|p| p.edited_message.as_option())
            });
        match inner {
            Some(inner) => message = inner,
            None => break,
        }
    }
    message
}

/// Tipos presentes numa mensagem (só os nomes, sem conteúdo), para o log das ignoradas.
fn message_kinds(message: &wa::Message) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    if message.conversation.is_some() {
        kinds.push("conversation");
    }
    macro_rules! present {
        ($($field:ident),* $(,)?) => {
            $(
                if message.$field.as_option().is_some() {
                    kinds.push(stringify!($field));
                }
            )*
        };
    }
    present!(
        extended_text_message,
        image_message,
        video_message,
        audio_message,
        document_message,
        sticker_message,
        reaction_message,
        enc_reaction_message,
        protocol_message,
        ephemeral_message,
        view_once_message,
        view_once_message_v2,
        device_sent_message,
        edited_message,
        document_with_caption_message,
        poll_creation_message,
        poll_creation_message_v3,
        poll_update_message,
        location_message,
        live_location_message,
        contact_message,
        contacts_array_message,
        sender_key_distribution_message,
        message_context_info,
        album_message,
        associated_child_message,
        ptv_message,
        event_message,
        pin_in_chat_message,
        keep_in_chat_message,
        group_status_message_v2,
        template_message,
        interactive_message,
        buttons_response_message,
        list_response_message,
        interactive_response_message,
        template_button_reply_message,
    );
    kinds
}

/// Conteúdo útil da mensagem: mídia tem prioridade; senão, texto. Outros tipos são ignorados.
async fn content_of(ctx: &MessageContext, media_dir: &Path) -> Option<Content> {
    if let Some(media) = media::media_of(ctx, media_dir).await {
        return Some(Content::Media(media));
    }
    text_of(&ctx.message).map(Content::Text)
}

/// Canal dos status do WhatsApp. Não são conversas, então não entram no app.
const STATUS_BROADCAST: &str = "status@broadcast";

/// Repassa só mensagens de conversas, recebidas de outras pessoas, com texto ou mídia.
// Recebe as dependências da sessão uma a uma (canais, registros, pastas); agrupar não ajudaria.
#[allow(clippy::too_many_arguments)]
async fn forward(
    tx: &broadcast::Sender<IncomingMessage>,
    replies: &broadcast::Sender<ReplyEvent>,
    media_chats: &Mutex<HashSet<String>>,
    sent: &SentLog,
    activity: &ActivityLog,
    ctx: &MessageContext,
    media_dir: &Path,
    knowledge: Option<&Arc<KnowledgeStore>>,
    contacts: &ContactBook,
    conversations: Option<&Arc<ConversationLog>>,
) {
    let source = &ctx.info.source;
    let chat = source.chat.to_string();
    // Todo evento recebido vai para o log, com os endereços como o bridge os vê (sem conteúdo).
    let alt = |jid: &Option<Jid>| jid.as_ref().map_or_else(|| "-".to_string(), Jid::to_string);
    tracing::info!(
        id = %ctx.info.id,
        chat = %chat,
        sender = %source.sender,
        sender_alt = %alt(&source.sender_alt),
        recipient = %alt(&source.recipient),
        recipient_alt = %alt(&source.recipient_alt),
        addressing = ?source.addressing_mode,
        from_me = source.is_from_me,
        group = source.is_group,
        "evento de mensagem recebido"
    );
    let push_name = ctx.info.push_name.to_string();
    if !source.is_from_me && !push_name.is_empty() {
        contacts.set_push_name(&source.sender.to_string(), &push_name);
        if let Some(alt) = &source.sender_alt {
            contacts.set_push_name(&alt.to_non_ad().to_string(), &push_name);
        }
    }
    if let Some(store) = knowledge
        && chat != STATUS_BROADCAST
    {
        remember_live(store, ctx).await;
    }
    // Foto ou vídeo numa conversa vigiada (o grupo de aprovação): baixa uma vez só, para a
    // aprovação e, se for o caso, para o webhook. O que o próprio bridge mandou (as prévias)
    // não volta.
    let watched = media_chats.lock().is_ok_and(|chats| chats.contains(&chat))
        && !(source.is_from_me && sent.contains(&ctx.info.id));
    let command_media = if watched && has_photo_or_video(&ctx.message) {
        media::media_of(ctx, media_dir).await
    } else {
        None
    };
    // Cliques e textos vão para a aprovação de posts, inclusive os do próprio número (é assim
    // que o dono responde na conversa consigo mesmo). Nada disso vai ao webhook por aqui.
    if chat != STATUS_BROADCAST {
        let button_id = button_reply_id(&ctx.message);
        let text = text_of(&ctx.message);
        if button_id.is_some() || text.is_some() || command_media.is_some() {
            if button_id.is_some() {
                activity.record(ActivityKind::ButtonClick, Some(&chat), unix_now());
            }
            let phone = if source.is_from_me {
                None
            } else {
                sender_phone(ctx).await
            };
            let _ = replies.send(ReplyEvent {
                chat: chat.clone(),
                from_me: source.is_from_me,
                sender_phone: phone,
                sender_name: Some(ctx.info.push_name.to_string()).filter(|n| !n.is_empty()),
                button_id,
                text,
                media: command_media.clone(),
            });
        }
    }
    // O dono respondendo pelo celular numa conversa do atendimento: aparece no painel. O que o
    // próprio bridge enviou já foi anotado no envio. Num grupo de projeto, o que ele escreve vai
    // ao bot como pedido (e é anotado assim).
    let project_group = media_chats.lock().is_ok_and(|chats| chats.contains(&chat));
    if source.is_from_me
        && !is_self_chat(source)
        && !project_group
        && !sent.contains(&ctx.info.id)
        && let Some(log) = conversations
    {
        let text = knowledge_text(&ctx.message);
        let media = media_label(&ctx.message);
        if text.is_some() || media.is_some() {
            log.owner_message(&chat, &ctx.info.id, text.as_deref(), media);
        }
    }
    // Do próprio número, só passa o que o dono escreve na conversa consigo mesmo (é o canal de
    // comando dele com o bot) e nos grupos de projeto (onde ele pede posts ao bot). O que o bridge
    // enviou não volta, para não virar laço.
    if source.is_from_me
        && (!(is_self_chat(source) || project_group) || sent.contains(&ctx.info.id))
    {
        tracing::info!(id = %ctx.info.id, "ignorada: enviada por este próprio número");
        return;
    }
    if chat == STATUS_BROADCAST {
        tracing::info!(id = %ctx.info.id, "ignorada: status do WhatsApp");
        return;
    }
    let content = match command_media {
        Some(media) => Some(Content::Media(media)),
        None => content_of(ctx, media_dir).await,
    };
    let Some(content) = content else {
        tracing::info!(
            id = %ctx.info.id,
            kinds = ?message_kinds(&ctx.message),
            "ignorada: sem texto nem mídia suportada"
        );
        return;
    };
    let sender_phone = sender_phone(ctx).await;
    tracing::info!(id = %ctx.info.id, sender_phone = sender_phone.as_deref().unwrap_or("-"), "telefone do remetente");
    // Sem assinante, o envio falha; é esperado quando ninguém está ouvindo.
    let push_name = ctx.info.push_name.to_string();
    activity.record(ActivityKind::Received, Some(&chat), unix_now());
    let _ = tx.send(IncomingMessage {
        id: ctx.info.id.to_string(),
        chat,
        sender: ctx.info.source.sender.to_string(),
        sender_phone,
        sender_name: (!push_name.is_empty()).then_some(push_name),
        timestamp: ctx.info.timestamp.as_secs(),
        content,
    });
}

fn has_photo_or_video(message: &wa::Message) -> bool {
    let message = base_message(message);
    message.image_message.as_option().is_some() || message.video_message.as_option().is_some()
}

/// Conversa do dono consigo mesmo ("Você"): a conversa é o próprio remetente.
fn is_self_chat(source: &whatsapp_rust::wacore::types::message::MessageSource) -> bool {
    let me = source.sender.to_non_ad();
    source.chat.to_non_ad() == me
        || source
            .sender_alt
            .as_ref()
            .is_some_and(|alt| alt.to_non_ad() == source.chat.to_non_ad())
}

/// Telefone do remetente (só dígitos). Com endereçamento por telefone, é o próprio `sender`. Com
/// LID, vem do número que o WhatsApp manda junto (`sender_alt`) ou do mapeamento LID↔telefone
/// guardado na sessão. `None` quando não dá para saber.
async fn sender_phone(ctx: &MessageContext) -> Option<String> {
    let source = &ctx.info.source;
    let digits = |jid: &Jid| Some(phone_digits(&jid.to_string())).filter(|d| !d.is_empty());
    if source.sender.server.is_pn_family() {
        return digits(&source.sender);
    }
    if !source.sender.server.is_lid_family() {
        return None;
    }
    if let Some(alt) = source
        .sender_alt
        .as_ref()
        .filter(|j| j.server.is_pn_family())
    {
        return digits(alt);
    }
    match ctx.client.get_lid_pn_entry(&source.sender).await {
        Ok(entry) => entry
            .map(|e| phone_digits(&e.phone_number))
            .filter(|d| !d.is_empty()),
        Err(e) => {
            tracing::warn!(id = %ctx.info.id, "não foi possível ler o mapeamento LID↔telefone: {e}");
            None
        }
    }
}

/// Texto que vale guardar na base: o da mensagem ou a legenda da mídia.
fn knowledge_text(message: &wa::Message) -> Option<String> {
    let message = base_message(message);
    text_of(message)
        .or_else(|| message.image_message.caption.clone())
        .or_else(|| message.video_message.caption.clone())
        .or_else(|| message.document_message.caption.clone())
        .filter(|text| !text.trim().is_empty())
}

/// Grava na base uma mensagem recebida agora (inclusive as enviadas por este número).
async fn remember_live(store: &Arc<KnowledgeStore>, ctx: &MessageContext) {
    let Some(text) = knowledge_text(&ctx.message) else {
        return;
    };
    let source = &ctx.info.source;
    let push_name = ctx.info.push_name.to_string();
    let entry = KnowledgeEntry {
        id: ctx.info.id.to_string(),
        chat: source.chat.to_string(),
        sender: source.sender.to_string(),
        from_me: source.is_from_me,
        name: (!push_name.is_empty()).then_some(push_name),
        text,
        ts: ctx.info.timestamp.as_secs(),
        source: Source::Live,
    };
    let store = Arc::clone(store);
    let result = tokio::task::spawn_blocking(move || store.record(&[entry])).await;
    if let Ok(Err(e)) = result {
        tracing::warn!("não foi possível gravar na base de conhecimento: {e}");
    }
}

/// Mensagens com texto de um bloco do histórico, no formato da base. Nunca vão ao webhook.
pub fn history_entries(history: &wa::HistorySync) -> Vec<KnowledgeEntry> {
    let mut entries = Vec::new();
    for conversation in &history.conversations {
        for item in &conversation.messages {
            let info = &item.message;
            let key = &info.key;
            let Some(text) = knowledge_text(&info.message) else {
                continue;
            };
            let from_me = key.from_me.unwrap_or(false);
            let chat = key
                .remote_jid
                .clone()
                .filter(|jid| !jid.is_empty())
                .unwrap_or_else(|| conversation.id.clone());
            let sender = if from_me {
                "me".to_string()
            } else {
                info.participant
                    .clone()
                    .or_else(|| key.participant.clone())
                    .filter(|jid| !jid.is_empty())
                    .unwrap_or_else(|| chat.clone())
            };
            entries.push(KnowledgeEntry {
                id: key.id.clone().unwrap_or_default(),
                chat,
                sender,
                from_me,
                name: info.push_name.clone().filter(|name| !name.is_empty()),
                text,
                ts: info.message_timestamp.map_or(0, |ts| ts as i64),
                source: Source::History,
            });
        }
    }
    entries
}

fn recipient(chat: &str) -> Result<Jid, AppError> {
    chat.parse()
        .map_err(|e| AppError::Whatsapp(format!("destinatário inválido: {e}")))
}

impl WhatsAppRustSession {
    /// Cliente conectado. Copia o Arc e solta o lock antes de qualquer await.
    fn connected_client(&self) -> Result<Arc<Client>, AppError> {
        self.client
            .lock()
            .map_err(|_| AppError::Whatsapp("cliente indisponível".into()))?
            .clone()
            .ok_or_else(|| AppError::Whatsapp("sessão não conectada".into()))
    }

    /// Envia, anota no registro de enviadas (para editar e apagar depois) e devolve o id.
    async fn send_and_record(
        &self,
        client: &Client,
        to: &Jid,
        message: wa::Message,
        kind: SentKind,
    ) -> Result<String, AppError> {
        let result = client
            .send(SendRequest::new(to, message))
            .await
            .map_err(|e| AppError::Whatsapp(format!("enviar: {e}")))?;
        let id = result.message_id.to_string();
        self.sent
            .record(&id, &to.to_non_ad().to_string(), unix_now(), kind);
        let activity = match kind {
            SentKind::Image => ActivityKind::SentImage,
            SentKind::Video => ActivityKind::SentVideo,
            SentKind::Interactive => ActivityKind::SentButtons,
            SentKind::Text | SentKind::Unknown => ActivityKind::SentText,
        };
        self.activity
            .record(activity, Some(&to.to_non_ad().to_string()), unix_now());
        Ok(id)
    }

    /// Formas da mesma conversa: numa privada, o JID com LID e com telefone, quando a sessão
    /// conhece o mapeamento. Em grupo, só o próprio JID.
    async fn aliases(&self, chat: &str) -> Result<Vec<String>, AppError> {
        let jid = recipient(chat)?.to_non_ad();
        let mut chats = vec![jid.to_string()];
        if !(jid.server.is_lid_family() || jid.server.is_pn_family()) {
            return Ok(chats);
        }
        let Ok(client) = self.connected_client() else {
            return Ok(chats);
        };
        if let Ok(Some(entry)) = client.get_lid_pn_entry(&jid).await {
            for alias in [
                format!("{}@lid", entry.lid),
                format!("{}@s.whatsapp.net", entry.phone_number),
            ] {
                if !chats.contains(&alias) {
                    chats.push(alias);
                }
            }
        }
        Ok(chats)
    }
}

/// Agora, em segundos Unix.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn update(state: &Mutex<SessionSnapshot>, value: SessionState, pairing_code: Option<String>) {
    if let Ok(mut current) = state.lock() {
        current.state = value;
        current.pairing_code = pairing_code;
    }
}

#[async_trait]
impl ChannelPort for WhatsAppRustSession {
    async fn channel_status(&self) -> ChannelStatus {
        let state = match self.snapshot().await.map(|s| s.state) {
            Ok(SessionState::Connected) => ChannelState::Connected,
            Ok(SessionState::AwaitingPairing) => ChannelState::AwaitingPairing,
            _ => ChannelState::Disconnected,
        };
        ChannelStatus {
            id: "whatsapp",
            kind: ChannelKind::Whatsapp,
            state,
            features: vec![Feature::Messages],
            account: None,
            detail: (state == ChannelState::AwaitingPairing)
                .then(|| "escaneie o QR no painel".to_string()),
        }
    }
}

#[async_trait]
impl WhatsAppSessionPort for WhatsAppRustSession {
    async fn connect(&self) -> Result<(), AppError> {
        let already_running = self.handle.lock().map(|h| h.is_some()).unwrap_or(false);
        if already_running {
            return Ok(());
        }

        if let Some(dir) = self.db_path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| AppError::Whatsapp(format!("pasta da sessão: {e}")))?;
        }
        let store = SqliteStore::open(&self.db_path.to_string_lossy())
            .await
            .map_err(|e| AppError::Whatsapp(format!("abrir a sessão: {e}")))?;

        // Agenda de contatos: lê os nomes da base uma vez e grava em disco a cada 15 s se mudou.
        let book = Arc::clone(&self.contacts);
        let knowledge_dir = self.knowledge.as_ref().map(|k| k.dir().to_path_buf());
        tokio::spawn(async move {
            if let Some(dir) = knowledge_dir {
                let index = Arc::clone(&book);
                match tokio::task::spawn_blocking(move || index.index_knowledge(&dir)).await {
                    Ok(Ok(names)) => {
                        tracing::info!(names, "nomes da base lidos para a busca de contatos")
                    }
                    Ok(Err(e)) => {
                        tracing::warn!("não foi possível ler a base para os contatos: {e}")
                    }
                    Err(_) => {}
                }
            }
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                tick.tick().await;
                let save = Arc::clone(&book);
                if let Ok(Err(e)) = tokio::task::spawn_blocking(move || save.save_if_dirty()).await
                {
                    tracing::warn!("não foi possível gravar a agenda de contatos: {e}");
                }
            }
        });

        let on_qr = Arc::clone(&self.state);
        let on_connected = Arc::clone(&self.state);
        let on_logged_out = Arc::clone(&self.state);
        let client_slot = Arc::clone(&self.client);
        let incoming = self.incoming.clone();
        let replies = self.replies.clone();
        let media_chats = Arc::clone(&self.media_chats);
        let sent_live = Arc::clone(&self.sent);
        let activity_live = Arc::clone(&self.activity);
        let media_dir = self.media_dir.clone();
        let knowledge = self.knowledge.clone();
        let history_store = self.knowledge.clone();
        let contacts_live = Arc::clone(&self.contacts);
        let contacts_history = Arc::clone(&self.contacts);
        let contacts_agenda = Arc::clone(&self.contacts);
        let contacts_connected = Arc::clone(&self.contacts);
        let conversations_live = self.conversations.clone();

        // Nome do aparelho na lista "Aparelhos conectados" do celular. Só vale na pareação inicial.
        let device_props = match &self.knowledge {
            // Pedido de histórico completo, no formato do cliente Windows (ver a doc do
            // `with_require_full_sync`). Só vale numa pareação nova.
            Some(_) => {
                let mut history = default_history_sync_config();
                history.full_sync_days_limit = Some(FULL_SYNC_DAYS);
                history.on_demand_ready = Some(true);
                history.complete_on_demand_ready = Some(true);
                DevicePropsOverride::new()
                    .with_os(DEVICE_OS)
                    .with_platform_type(PlatformType::UWP)
                    .with_require_full_sync(true)
                    .with_history_sync_config(history)
            }
            None => DevicePropsOverride::new()
                .with_os(DEVICE_OS)
                .with_platform_type(PlatformType::CHROME),
        };

        let bot = Bot::builder()
            .with_backend(store)
            .with_device_props(device_props)
            .on_qr_code(move |code, _timeout| {
                let state = Arc::clone(&on_qr);
                async move {
                    update(
                        &state,
                        SessionState::AwaitingPairing,
                        Some(code.to_string()),
                    );
                }
            })
            .on_connected(move |client| {
                let state = Arc::clone(&on_connected);
                let slot = Arc::clone(&client_slot);
                let contacts = Arc::clone(&contacts_connected);
                async move {
                    if let Ok(mut current) = slot.lock() {
                        *current = Some(Arc::clone(&client));
                    }
                    update(&state, SessionState::Connected, None);
                    // Sem nomes da agenda ainda (por exemplo, sessão pareada antes desta versão):
                    // pede de novo a coleção de estado onde ficam os contatos, uma vez.
                    if !contacts.has_agenda() {
                        tokio::spawn(async move {
                            match client
                                .resync_app_state(
                                    [WAPatchName::CriticalUnblockLow],
                                    AppStateResyncMode::Snapshot,
                                )
                                .await
                            {
                                Ok(_) => tracing::info!("agenda de contatos sincronizada de novo"),
                                Err(e) => {
                                    tracing::warn!("não foi possível sincronizar a agenda: {e}")
                                }
                            }
                        });
                    }
                }
            })
            // Nomes da agenda do celular, vindos da sincronização de estado.
            .on_event_for(&[EventKind::ContactUpdate], move |event, _client| {
                let contacts = Arc::clone(&contacts_agenda);
                async move {
                    if let Event::ContactUpdate(update) = &*event {
                        let action = &update.action;
                        let name = action
                            .full_name
                            .clone()
                            .or_else(|| action.first_name.clone())
                            .unwrap_or_default();
                        contacts.set_agenda(
                            &update.jid.to_string(),
                            &name,
                            action.pn_jid.as_deref(),
                        );
                    }
                }
            })
            .on_logged_out(move |_info| {
                let state = Arc::clone(&on_logged_out);
                async move {
                    update(&state, SessionState::Disconnected, None);
                }
            })
            .on_message(move |ctx| {
                let tx = incoming.clone();
                let replies = replies.clone();
                let media_chats = Arc::clone(&media_chats);
                let sent = Arc::clone(&sent_live);
                let activity = Arc::clone(&activity_live);
                let media_dir = media_dir.clone();
                let knowledge = knowledge.clone();
                let contacts = Arc::clone(&contacts_live);
                let conversations = conversations_live.clone();
                async move {
                    forward(
                        &tx,
                        &replies,
                        &media_chats,
                        &sent,
                        &activity,
                        &ctx,
                        &media_dir,
                        knowledge.as_ref(),
                        &contacts,
                        conversations.as_ref(),
                    )
                    .await;
                }
            })
            // Histórico: só para a base de conhecimento. Não passa por `forward`, então nunca
            // chega ao webhook nem ao app.
            .on_event_for(&[EventKind::HistorySync], move |event, _client| {
                let store = history_store.clone();
                let contacts = Arc::clone(&contacts_history);
                async move {
                    let Event::HistorySync(history) = &*event else {
                        return;
                    };
                    let Some(parsed) = history.get() else {
                        tracing::warn!("bloco de histórico ilegível; ignorado");
                        return;
                    };
                    for push in &parsed.pushnames {
                        if let (Some(id), Some(name)) = (&push.id, &push.pushname) {
                            contacts.set_push_name(id, name);
                        }
                    }
                    let Some(store) = store else {
                        return;
                    };
                    let entries = history_entries(parsed);
                    let total = entries.len();
                    let result = tokio::task::spawn_blocking(move || store.record(&entries)).await;
                    match result {
                        Ok(Ok(written)) => tracing::info!(
                            total,
                            written,
                            "histórico recebido gravado na base de conhecimento"
                        ),
                        Ok(Err(e)) => {
                            tracing::warn!("não foi possível gravar o histórico na base: {e}");
                        }
                        Err(_) => tracing::warn!("gravação do histórico interrompida"),
                    }
                }
            })
            .build()
            .await
            .map_err(|e| AppError::Whatsapp(format!("iniciar o cliente: {e}")))?;

        let handle = bot.spawn();
        if let Ok(mut slot) = self.handle.lock() {
            *slot = Some(handle);
        }
        Ok(())
    }

    async fn snapshot(&self) -> Result<SessionSnapshot, AppError> {
        self.state
            .lock()
            .map(|current| current.clone())
            .map_err(|_| AppError::Whatsapp("estado da sessão indisponível".into()))
    }

    fn incoming(&self) -> broadcast::Receiver<IncomingMessage> {
        self.incoming.subscribe()
    }

    fn replies(&self) -> broadcast::Receiver<ReplyEvent> {
        self.replies.subscribe()
    }

    async fn send_image(&self, chat: &str, image: OutgoingImage) -> Result<String, AppError> {
        let client = self.connected_client()?;
        let to = recipient(chat)?;
        let upload = client
            .upload(image.bytes, MediaType::Image, UploadOptions::new())
            .await
            .map_err(|e| AppError::Whatsapp(format!("enviar a imagem ao WhatsApp: {e}")))?;

        let mut picture = wa::message::ImageMessage::default();
        picture.url = Some(upload.url);
        picture.direct_path = Some(upload.direct_path);
        picture.media_key = Some(upload.media_key.to_vec());
        picture.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
        picture.file_sha256 = Some(upload.file_sha256.to_vec());
        picture.file_length = Some(upload.file_length);
        picture.media_key_timestamp = Some(upload.media_key_timestamp);
        picture.mimetype = Some(image.mime.to_string());
        picture.caption = image.caption;
        if let Some((width, height)) = image.size {
            picture.width = Some(width);
            picture.height = Some(height);
        }
        let mut message = wa::Message::default();
        message.image_message = picture.into();
        self.send_and_record(&client, &to, message, SentKind::Image)
            .await
    }

    async fn send_video(&self, chat: &str, video: OutgoingVideo) -> Result<String, AppError> {
        let client = self.connected_client()?;
        let to = recipient(chat)?;
        let upload = client
            .upload(video.bytes, MediaType::Video, UploadOptions::new())
            .await
            .map_err(|e| AppError::Whatsapp(format!("enviar o vídeo ao WhatsApp: {e}")))?;

        let mut clip = wa::message::VideoMessage::default();
        clip.url = Some(upload.url);
        clip.direct_path = Some(upload.direct_path);
        clip.media_key = Some(upload.media_key.to_vec());
        clip.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
        clip.file_sha256 = Some(upload.file_sha256.to_vec());
        clip.file_length = Some(upload.file_length);
        clip.media_key_timestamp = Some(upload.media_key_timestamp);
        clip.mimetype = Some(video.mime.to_string());
        clip.caption = video.caption;
        clip.seconds = video.seconds;
        let mut message = wa::Message::default();
        message.video_message = clip.into();
        self.send_and_record(&client, &to, message, SentKind::Video)
            .await
    }

    async fn send_buttons(&self, chat: &str, buttons: OutgoingButtons) -> Result<String, AppError> {
        use wa::message::interactive_message::{
            self as im, NativeFlowMessage, native_flow_message::NativeFlowButton,
        };
        let client = self.connected_client()?;
        let to = recipient(chat)?;
        let mut flow = NativeFlowMessage::default();
        flow.message_version = Some(1);
        flow.buttons = buttons
            .buttons
            .iter()
            .map(|(id, label)| {
                let mut button = NativeFlowButton::default();
                button.name = Some("quick_reply".into());
                button.button_params_json =
                    Some(serde_json::json!({ "display_text": label, "id": id }).to_string());
                button
            })
            .collect();
        let mut interactive = wa::message::InteractiveMessage::default();
        let mut body = im::Body::default();
        body.text = Some(buttons.text);
        interactive.body = body.into();
        if let Some(text) = buttons.footer {
            let mut footer = im::Footer::default();
            footer.text = Some(text);
            interactive.footer = footer.into();
        }
        interactive.interactive_message =
            Some(im::InteractiveMessage::NativeFlowMessage(Box::new(flow)));
        let mut message = wa::Message::default();
        message.interactive_message = interactive.into();
        self.send_and_record(&client, &to, message, SentKind::Interactive)
            .await
    }

    async fn mark_read(
        &self,
        chat: &str,
        sender: Option<&str>,
        ids: &[String],
    ) -> Result<(), AppError> {
        let client = self.connected_client()?;
        let chat = recipient(chat)?.to_non_ad();
        let sender = sender.map(recipient).transpose()?.map(|j| j.to_non_ad());
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        client
            .mark_as_read(&chat, sender.as_ref(), &ids)
            .await
            .map_err(|e| AppError::Whatsapp(format!("confirmar leitura: {e}")))?;
        self.activity
            .record(ActivityKind::Read, Some(&chat.to_string()), unix_now());
        Ok(())
    }

    async fn search_groups(&self, query: &str) -> Result<Vec<Group>, AppError> {
        let client = self.connected_client()?;
        let groups = client
            .groups()
            .list_participating()
            .await
            .map_err(|e| AppError::Whatsapp(format!("listar grupos: {e}")))?;
        let wanted = query.trim().to_lowercase();
        let mut found: Vec<Group> = groups
            .into_iter()
            .filter_map(|g| {
                let name = g.subject.unwrap_or_default();
                (wanted.is_empty() || name.to_lowercase().contains(&wanted)).then(|| Group {
                    name,
                    jid: g.id.to_string(),
                    members: g.participant_count,
                })
            })
            .collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(found)
    }

    async fn search_contacts(&self, query: &str, limit: usize) -> Result<Vec<Contact>, AppError> {
        Ok(self.contacts.search(query, limit))
    }

    async fn send_text(&self, chat: &str, text: &str) -> Result<String, AppError> {
        let client = self.connected_client()?;
        let to = recipient(chat)?;

        let mut message = wa::Message::default();
        message.conversation = Some(text.to_string());
        self.send_and_record(&client, &to, message, SentKind::Text)
            .await
    }

    async fn find_sent(&self, chat: &str, id: &str) -> Result<Option<SentMessage>, AppError> {
        let chats = self.aliases(chat).await?;
        if let Some(found) = self.sent.find(&chats, id) {
            return Ok(Some(found));
        }
        // Enviada antes do registro existir, ou pelo dono no celular: a base guarda a hora.
        let Some(store) = &self.knowledge else {
            return Ok(None);
        };
        Ok(store.find(&chats, id).map(|entry| SentMessage {
            id: entry.id,
            chat: entry.chat,
            timestamp: entry.ts,
            kind: SentKind::Unknown,
            from_me: entry.from_me,
        }))
    }

    async fn edit_text(&self, chat: &str, id: &str, text: &str) -> Result<String, AppError> {
        let client = self.connected_client()?;
        let to = recipient(chat)?.to_non_ad();
        let mut message = wa::Message::default();
        message.conversation = Some(text.to_string());
        let result = client
            .edit_message_raw(to.clone(), id, message, EditOptions::default())
            .await
            .map_err(|e| AppError::Whatsapp(format!("editar: {e}")))?;
        self.activity
            .record(ActivityKind::Edited, Some(&to.to_string()), unix_now());
        Ok(result.message_id.to_string())
    }

    async fn react(
        &self,
        chat: &str,
        id: &str,
        sender: Option<&str>,
        emoji: &str,
    ) -> Result<(), AppError> {
        let client = self.connected_client()?;
        let chat_jid = recipient(chat)?.to_non_ad();
        let sender_jid = sender.map(recipient).transpose()?.map(|j| j.to_non_ad());
        // A mensagem é deste número (enviada pelo bridge ou pelo dono no celular)? Muda a chave.
        let own = |jid: &Jid| {
            client.pn().is_some_and(|me| me.user == jid.user)
                || client.lid().is_some_and(|me| me.user == jid.user)
        };
        let from_me = match &sender_jid {
            Some(jid) => own(jid),
            None => self
                .find_sent(chat, id)
                .await
                .ok()
                .flatten()
                .is_some_and(|sent| sent.from_me),
        };
        let message_id =
            MessageId::new(id).map_err(|e| AppError::Whatsapp(format!("reagir: {e}")))?;
        let target =
            MessageRef::new(&chat_jid, message_id, sender_jid.as_ref(), from_me).map_err(|e| {
                match e {
                    MessageRefError::MissingSender => AppError::Whatsapp(
                        "reagir: em grupo, informe sender (quem mandou a mensagem)".into(),
                    ),
                    other => AppError::Whatsapp(format!("reagir: {other}")),
                }
            })?;
        client
            .send_reaction(&target, emoji)
            .await
            .map_err(|e| AppError::Whatsapp(format!("reagir: {e}")))?;
        Ok(())
    }

    async fn revoke(&self, chat: &str, id: &str) -> Result<String, AppError> {
        let client = self.connected_client()?;
        let to = recipient(chat)?.to_non_ad();
        let result = client
            .revoke_message_raw(to.clone(), id, RevokeType::Sender)
            .await
            .map_err(|e| AppError::Whatsapp(format!("apagar para todos: {e}")))?;
        self.activity
            .record(ActivityKind::Deleted, Some(&to.to_string()), unix_now());
        Ok(result.message_id.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_and_list_clicks_become_the_chosen_text() {
        use wa::message::{
            ButtonsResponseMessage, InteractiveResponseMessage, ListResponseMessage,
            TemplateButtonReplyMessage, buttons_response_message, interactive_response_message,
            list_response_message,
        };

        let mut flow = interactive_response_message::NativeFlowResponseMessage::default();
        flow.name = Some("quick_reply".into());
        flow.params_json = Some(r#"{"id":"apareceu"}"#.into());
        let mut reply = InteractiveResponseMessage::default();
        reply.interactive_response_message = Some(
            interactive_response_message::InteractiveResponseMessage::NativeFlowResponseMessage(
                Box::new(flow),
            ),
        );
        let mut message = wa::Message::default();
        message.interactive_response_message = reply.clone().into();
        // Sem texto no corpo, vale o id do botão.
        assert_eq!(text_of(&message), Some("apareceu".to_string()));
        let mut body = interactive_response_message::Body::default();
        body.text = Some("Apareceu ✅".into());
        reply.body = body.into();
        message.interactive_response_message = reply.into();
        assert_eq!(text_of(&message), Some("Apareceu ✅".to_string()));
        assert!(message_kinds(&message).contains(&"interactive_response_message"));

        let mut template = TemplateButtonReplyMessage::default();
        template.selected_id = Some("t1".into());
        let mut message = wa::Message::default();
        message.template_button_reply_message = template.into();
        assert_eq!(text_of(&message), Some("t1".to_string()));

        let mut old = ButtonsResponseMessage::default();
        old.selected_button_id = Some("b1".into());
        old.response = Some(buttons_response_message::Response::SelectedDisplayText(
            "Sim".into(),
        ));
        let mut message = wa::Message::default();
        message.buttons_response_message = old.into();
        assert_eq!(text_of(&message), Some("Sim".to_string()));

        let mut row = list_response_message::SingleSelectReply::default();
        row.selected_row_id = Some("linha-2".into());
        let mut list = ListResponseMessage::default();
        list.single_select_reply = row.into();
        let mut message = wa::Message::default();
        message.list_response_message = list.into();
        assert_eq!(text_of(&message), Some("linha-2".to_string()));
    }

    #[test]
    fn reads_plain_text_messages() {
        let mut message = wa::Message::default();
        message.conversation = Some("oi".to_string());
        assert_eq!(text_of(&message), Some("oi".to_string()));
    }

    #[test]
    fn history_becomes_knowledge_entries_with_text_only() {
        let mut key = wa::MessageKey::default();
        key.remote_jid = Some("225172284010570@lid".into());
        key.from_me = Some(false);
        key.id = Some("H1".into());
        let mut text = wa::Message::default();
        text.conversation = Some("oi do passado".into());
        let mut info = wa::WebMessageInfo::default();
        info.key = key.clone().into();
        info.message = text.into();
        info.message_timestamp = Some(1_700_000_000);
        info.push_name = Some("Ana".into());

        let mut mine = info.clone();
        let mut my_key = key.clone();
        my_key.from_me = Some(true);
        my_key.id = Some("H2".into());
        mine.key = my_key.into();

        let mut empty = info.clone();
        empty.message = wa::Message::default().into();

        let mut conversation = wa::Conversation::default();
        conversation.id = "225172284010570@lid".into();
        for message in [info, mine, empty] {
            let mut item = wa::HistorySyncMsg::default();
            item.message = message.into();
            conversation.messages.push(item);
        }
        let mut history = wa::HistorySync::default();
        history.conversations.push(conversation);

        let entries = history_entries(&history);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text, "oi do passado");
        assert_eq!(entries[0].sender, "225172284010570@lid");
        assert_eq!(entries[0].ts, 1_700_000_000);
        assert_eq!(entries[0].source, Source::History);
        assert!(entries[1].from_me);
        assert_eq!(entries[1].sender, "me");
    }

    #[test]
    fn reads_text_inside_wrappers() {
        let mut inner = wa::Message::default();
        inner.conversation = Some("temporária".to_string());

        let mut ephemeral = wa::message::FutureProofMessage::default();
        ephemeral.message = inner.clone().into();
        let mut wrapped = wa::Message::default();
        wrapped.ephemeral_message = ephemeral.into();
        assert_eq!(text_of(&wrapped), Some("temporária".to_string()));

        // Enviada de outro aparelho deste número, com a temporária dentro.
        let mut sent = wa::message::DeviceSentMessage::default();
        sent.message = wrapped.clone().into();
        let mut from_phone = wa::Message::default();
        from_phone.device_sent_message = sent.into();
        assert_eq!(text_of(&from_phone), Some("temporária".to_string()));
        assert_eq!(knowledge_text(&from_phone), Some("temporária".to_string()));

        // Legenda de imagem de visualização única.
        let mut image = wa::message::ImageMessage::default();
        image.caption = Some("olha".to_string());
        let mut picture = wa::Message::default();
        picture.image_message = image.into();
        let mut once = wa::message::FutureProofMessage::default();
        once.message = picture.into();
        let mut view_once = wa::Message::default();
        view_once.view_once_message_v2 = once.into();
        assert_eq!(knowledge_text(&view_once), Some("olha".to_string()));
        assert!(message_kinds(&view_once).contains(&"view_once_message_v2"));
    }

    #[test]
    fn ignores_messages_without_text() {
        assert_eq!(text_of(&wa::Message::default()), None);
    }
}
