use std::path::PathBuf;

/// Mensagem recebida, sem detalhes do protocolo do WhatsApp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingMessage {
    /// Identificador da mensagem na plataforma.
    pub id: String,
    /// Conversa onde a mensagem chegou (número ou grupo).
    pub chat: String,
    /// Quem enviou dentro da conversa (em grupo, é o participante).
    pub sender: String,
    /// Número de telefone do remetente (só dígitos), quando conhecido. Com endereçamento por LID,
    /// `sender` traz o identificador oculto e este campo traz o número.
    pub sender_phone: Option<String>,
    /// Nome que o remetente mostra no WhatsApp, se houver.
    pub sender_name: Option<String>,
    /// Momento do envio, em segundos desde a época Unix.
    pub timestamp: i64,
    pub content: Content,
}

impl IncomingMessage {
    /// Número usado para casar com as listas de permitidos: o telefone, se conhecido; senão, os
    /// dígitos de `sender`.
    pub fn sender_number(&self) -> String {
        self.sender_phone
            .clone()
            .unwrap_or_else(|| crate::domain::chat::phone_digits(&self.sender))
    }
}

/// Imagem a enviar, já lida e validada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub caption: Option<String>,
    pub size: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Media(Media),
}

/// Mídia recebida. O arquivo fica em disco; `path` é `None` se o download falhou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    pub kind: MediaKind,
    pub mime_type: Option<String>,
    pub caption: Option<String>,
    pub file_name: Option<String>,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    /// Áudio enviado como arquivo.
    Audio,
    /// Nota de voz (PTT).
    Voice,
    Document,
    Sticker,
}

/// Mensagem enviada por este número (pelo bridge ou pelo dono no celular), para editar ou apagar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub id: String,
    /// Conversa como a mensagem foi enviada (`…@lid`, `…@s.whatsapp.net` ou `…@g.us`).
    pub chat: String,
    /// Momento do envio, em segundos desde a época Unix.
    pub timestamp: i64,
    pub kind: SentKind,
    /// `false` quando a mensagem com esse id foi recebida, não enviada por este número.
    pub from_me: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentKind {
    Text,
    Image,
    /// Vinda da base de conhecimento, que só guarda o texto ou a legenda.
    Unknown,
}
