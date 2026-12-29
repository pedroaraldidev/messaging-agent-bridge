use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::application::error::AppError;
use crate::domain::contact::Contact;
use crate::domain::message::{IncomingMessage, OutgoingImage, SentMessage};
use crate::domain::session::SessionSnapshot;

/// Porta para a sessão do WhatsApp. A implementação com whatsapp-rust fica em `infra`.
#[async_trait]
pub trait WhatsAppSessionPort: Send + Sync {
    /// Inicia a conexão (carrega a sessão salva ou começa a pareação). Não espera o pareamento.
    async fn connect(&self) -> Result<(), AppError>;

    /// Estado atual da sessão e o QR a mostrar, se estiver pareando.
    async fn snapshot(&self) -> Result<SessionSnapshot, AppError>;

    /// Assina as mensagens recebidas a partir de agora.
    fn incoming(&self) -> broadcast::Receiver<IncomingMessage>;

    /// Envia um texto para a conversa `chat` (o mesmo identificador que chega em `IncomingMessage`). Devolve o id da
    /// mensagem enviada.
    async fn send_text(&self, chat: &str, text: &str) -> Result<String, AppError>;

    /// Envia uma imagem (PNG ou JPEG) com legenda opcional. Devolve o id da mensagem enviada.
    async fn send_image(&self, _chat: &str, _image: OutgoingImage) -> Result<String, AppError> {
        Err(AppError::Whatsapp("envio de imagem não suportado".into()))
    }

    /// Procura uma mensagem com `id` na conversa `chat` (aceita `@lid` ou `@s.whatsapp.net` para o
    /// mesmo contato) entre as enviadas pelo bridge e, com a base ligada, na base de conhecimento.
    async fn find_sent(&self, _chat: &str, _id: &str) -> Result<Option<SentMessage>, AppError> {
        Ok(None)
    }

    /// Troca o texto de uma mensagem enviada por este número. Devolve o id do aviso de edição.
    async fn edit_text(&self, _chat: &str, _id: &str, _text: &str) -> Result<String, AppError> {
        Err(AppError::Whatsapp("edição não suportada".into()))
    }

    /// Apaga para todos uma mensagem enviada por este número. Devolve o id do aviso.
    async fn revoke(&self, _chat: &str, _id: &str) -> Result<String, AppError> {
        Err(AppError::Whatsapp("apagar para todos não suportado".into()))
    }

    /// Manda a confirmação de leitura (tiques azuis) das mensagens `ids` da conversa `chat`.
    /// Em grupo, `sender` é quem mandou essas mensagens.
    async fn mark_read(
        &self,
        _chat: &str,
        _sender: Option<&str>,
        _ids: &[String],
    ) -> Result<(), AppError> {
        Err(AppError::Whatsapp(
            "confirmação de leitura não suportada".into(),
        ))
    }

    /// Contatos cujo nome casa com `query` (agenda do celular e push names).
    async fn search_contacts(&self, _query: &str, _limit: usize) -> Result<Vec<Contact>, AppError> {
        Ok(Vec::new())
    }
}

/// Porta para entregar mensagens ao webhook do bot. A implementação HTTP fica em `infra`.
#[async_trait]
pub trait WebhookPort: Send + Sync {
    /// Envia o corpo JSON já montado. `Err` quando o destino recusou ou não respondeu.
    async fn post(&self, body: &str) -> Result<(), AppError>;
}
