use std::path::{Path, PathBuf};

use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::application::error::AppError;
use crate::domain::attendance::Delivery;
use crate::domain::channel::ChannelStatus;
use crate::domain::contact::{Contact, Group};
use crate::domain::instagram::{ContainerRequest, ContainerState, InstagramAccount, Post};
use crate::domain::message::{
    IncomingMessage, OutgoingButtons, OutgoingImage, OutgoingVideo, ReplyEvent, SentMessage,
};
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

    /// Envia um vídeo MP4 com legenda opcional. Devolve o id da mensagem enviada.
    async fn send_video(&self, _chat: &str, _video: OutgoingVideo) -> Result<String, AppError> {
        Err(AppError::Whatsapp("envio de vídeo não suportado".into()))
    }

    /// Cliques em botões e textos (inclusive do próprio número), para a aprovação de posts.
    fn replies(&self) -> broadcast::Receiver<ReplyEvent> {
        broadcast::channel(1).1
    }

    /// Envia uma mensagem com botões de resposta rápida (experimental). Devolve o id da mensagem.
    async fn send_buttons(
        &self,
        _chat: &str,
        _buttons: OutgoingButtons,
    ) -> Result<String, AppError> {
        Err(AppError::Whatsapp("envio de botões não suportado".into()))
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

    /// Reage com `emoji` à mensagem `id` da conversa `chat` (vazio tira a reação). Em grupo,
    /// `sender` é quem mandou a mensagem. Cada número tem uma reação por mensagem: a nova troca a
    /// anterior.
    async fn react(
        &self,
        _chat: &str,
        _id: &str,
        _sender: Option<&str>,
        _emoji: &str,
    ) -> Result<(), AppError> {
        Err(AppError::Whatsapp("reações não suportadas".into()))
    }

    /// Contatos cujo nome casa com `query` (agenda do celular e push names).
    async fn search_contacts(&self, _query: &str, _limit: usize) -> Result<Vec<Contact>, AppError> {
        Ok(Vec::new())
    }

    /// Grupos de que este número participa, cujo nome contém `query` (vazio: todos).
    async fn search_groups(&self, _query: &str) -> Result<Vec<Group>, AppError> {
        Ok(Vec::new())
    }
}

/// Um canal do bridge (WhatsApp, Instagram...). `GET /channels` lista todos com o estado de cada um.
#[async_trait]
pub trait ChannelPort: Send + Sync {
    async fn channel_status(&self) -> ChannelStatus;
}

/// Porta para a API de publicação do Instagram. A implementação com a Graph API fica em `infra`.
#[async_trait]
pub trait InstagramPort: Send + Sync {
    /// Há um token salvo? Sem ele nada é chamado.
    fn configured(&self) -> bool;

    /// Conta ligada ao token, com a cota de publicação das últimas 24 h.
    async fn account(&self) -> Result<InstagramAccount, AppError>;

    /// Cria um contêiner de mídia e devolve o id dele.
    async fn create_container(&self, request: &ContainerRequest) -> Result<String, AppError>;

    async fn container_state(&self, id: &str) -> Result<ContainerState, AppError>;

    /// Publica um contêiner pronto e devolve o id da mídia publicada.
    async fn publish(&self, container_id: &str) -> Result<String, AppError>;

    /// Link público da mídia publicada.
    async fn permalink(&self, media_id: &str) -> Result<Option<String>, AppError>;

    /// Renova o token de longa duração quando estiver na hora. `now` em segundos Unix.
    async fn refresh_token(&self, _now: i64) -> Result<(), AppError> {
        Ok(())
    }
}

/// Pede permissão para publicar: manda a prévia do post e os botões a quem pode aprovar.
#[async_trait]
pub trait ApprovalPort: Send + Sync {
    async fn request(&self, post: &Post) -> Result<(), AppError>;
}

/// Arquivos locais entregues numa URL pública temporária, enquanto o `MediaShare` existir. É assim
/// que uma foto desta máquina chega ao Instagram, que só aceita foto por URL.
#[async_trait]
pub trait PublicMediaPort: Send + Sync {
    /// Abre o acesso público aos arquivos e só responde depois de conferir que os links abrem.
    async fn share(&self, files: &[PathBuf]) -> Result<MediaShare, AppError>;
}

/// Links públicos de arquivos locais. Ao ser descartado, fecha o acesso (o túnel e os links).
pub struct MediaShare {
    urls: Vec<(PathBuf, String)>,
    _guard: Box<dyn Send + Sync>,
}

impl MediaShare {
    pub fn new(urls: Vec<(PathBuf, String)>, guard: Box<dyn Send + Sync>) -> Self {
        Self {
            urls,
            _guard: guard,
        }
    }

    /// Link público do arquivo `path`.
    pub fn url_for(&self, path: &Path) -> Option<&str> {
        self.urls
            .iter()
            .find(|(file, _)| file == path)
            .map(|(_, url)| url.as_str())
    }
}

/// Onde os posts agendados ficam guardados entre reinícios.
pub trait PostRepository: Send + Sync {
    fn load(&self) -> Vec<Post>;
    fn save(&self, posts: &[Post]) -> Result<(), AppError>;
}

/// Porta para entregar mensagens ao webhook do bot. A implementação HTTP fica em `infra`.
#[async_trait]
pub trait WebhookPort: Send + Sync {
    /// Envia o corpo JSON já montado. `Err` quando o destino recusou ou não respondeu.
    async fn post(&self, body: &str) -> Result<(), AppError>;
}

/// Registro do atendimento: as mensagens que vão aos bots e o resultado de cada entrega. Também
/// diz quais conversas estão pausadas (atendidas por uma pessoa, sem o bot).
pub trait AttendancePort: Send + Sync {
    /// A conversa está pausada: nada dela vai ao bot.
    fn is_paused(&self, chat: &str) -> bool;
    /// Uma mensagem casou com a rota de um bot e vai ser entregue (ou segurada, se pausada).
    fn incoming(&self, message: &IncomingMessage);
    /// Como terminou a entrega da mensagem `message`.
    fn delivery(&self, message: &IncomingMessage, outcome: Delivery);
}
