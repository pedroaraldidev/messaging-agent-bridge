//! Adaptador da porta `WhatsAppSessionPort` com whatsapp-rust (Rust, em processo).
//! Conexão não oficial: use só um número secundário.

mod media;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::broadcast;
use whatsapp_rust::prelude::{Bot, BotHandle, Client, MessageContext, SqliteStore};
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::device_props::PlatformType;
use whatsapp_rust::{Jid, SendRequest};

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;
use crate::domain::chat::phone_digits;
use crate::domain::message::{Content, IncomingMessage};
use crate::domain::session::{SessionSnapshot, SessionState};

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
}

impl WhatsAppRustSession {
    pub fn new(db_path: PathBuf) -> Self {
        let (incoming, _) = broadcast::channel(INCOMING_CAPACITY);
        Self {
            media_dir: db_path.with_file_name("media"),
            db_path,
            state: Arc::new(Mutex::new(SessionSnapshot::disconnected())),
            handle: Mutex::new(None),
            client: Arc::new(Mutex::new(None)),
            incoming,
        }
    }

    /// Escolhe outra pasta para a mídia recebida (o conector usa a `inboxDir` do relay).
    pub fn with_media_dir(mut self, media_dir: PathBuf) -> Self {
        self.media_dir = media_dir;
        self
    }
}

/// Texto de uma mensagem normal ou de uma resposta com citação.
fn text_of(message: &wa::Message) -> Option<String> {
    // Campos ausentes viram valor padrão (`None`) pelo Deref de `MessageField`.
    message
        .conversation
        .clone()
        .or_else(|| message.extended_text_message.text.clone())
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
async fn forward(tx: &broadcast::Sender<IncomingMessage>, ctx: &MessageContext, media_dir: &Path) {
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
    if source.is_from_me {
        tracing::info!(id = %ctx.info.id, "ignorada: enviada por este próprio número");
        return;
    }
    if chat == STATUS_BROADCAST {
        tracing::info!(id = %ctx.info.id, "ignorada: status do WhatsApp");
        return;
    }
    let Some(content) = content_of(ctx, media_dir).await else {
        tracing::info!(id = %ctx.info.id, "ignorada: sem texto nem mídia suportada");
        return;
    };
    let sender_phone = sender_phone(ctx).await;
    tracing::info!(id = %ctx.info.id, sender_phone = sender_phone.as_deref().unwrap_or("-"), "telefone do remetente");
    // Sem assinante, o envio falha; é esperado quando ninguém está ouvindo.
    let push_name = ctx.info.push_name.to_string();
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

fn update(state: &Mutex<SessionSnapshot>, value: SessionState, pairing_code: Option<String>) {
    if let Ok(mut current) = state.lock() {
        current.state = value;
        current.pairing_code = pairing_code;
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

        let on_qr = Arc::clone(&self.state);
        let on_connected = Arc::clone(&self.state);
        let on_logged_out = Arc::clone(&self.state);
        let client_slot = Arc::clone(&self.client);
        let incoming = self.incoming.clone();
        let media_dir = self.media_dir.clone();

        // Nome do aparelho na lista "Aparelhos conectados" do celular. Só vale na pareação inicial.
        let device_props = DevicePropsOverride::new()
            .with_os(DEVICE_OS)
            .with_platform_type(PlatformType::CHROME);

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
                async move {
                    if let Ok(mut current) = slot.lock() {
                        *current = Some(client);
                    }
                    update(&state, SessionState::Connected, None);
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
                let media_dir = media_dir.clone();
                async move {
                    forward(&tx, &ctx, &media_dir).await;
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

    async fn send_text(&self, chat: &str, text: &str) -> Result<(), AppError> {
        // Copia o Arc e solta o lock antes do await.
        let client = self
            .client
            .lock()
            .map_err(|_| AppError::Whatsapp("cliente indisponível".into()))?
            .clone()
            .ok_or_else(|| AppError::Whatsapp("sessão não conectada".into()))?;
        let to: Jid = chat
            .parse()
            .map_err(|e| AppError::Whatsapp(format!("destinatário inválido: {e}")))?;

        let mut message = wa::Message::default();
        message.conversation = Some(text.to_string());
        client
            .send(SendRequest::new(&to, message))
            .await
            .map_err(|e| AppError::Whatsapp(format!("enviar: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_text_messages() {
        let mut message = wa::Message::default();
        message.conversation = Some("oi".to_string());
        assert_eq!(text_of(&message), Some("oi".to_string()));
    }

    #[test]
    fn ignores_messages_without_text() {
        assert_eq!(text_of(&wa::Message::default()), None);
    }
}
