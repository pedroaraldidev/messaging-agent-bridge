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

/// Vídeo a enviar, já lido e validado (MP4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingVideo {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub caption: Option<String>,
    /// Duração em segundos, lida do próprio MP4 quando dá.
    pub seconds: Option<u32>,
}

/// `video/mp4` quando os bytes são de um MP4 (caixa `ftyp` no começo).
pub fn video_mime(bytes: &[u8]) -> Option<&'static str> {
    (bytes.len() >= 12 && &bytes[4..8] == b"ftyp").then_some("video/mp4")
}

/// Duração de um MP4, pela caixa `mvhd` (escala de tempo e duração).
pub fn mp4_seconds(bytes: &[u8]) -> Option<u32> {
    let at = bytes.windows(4).position(|w| w == b"mvhd")?;
    let body = bytes.get(at + 4..)?;
    let be32 = |i: usize| -> Option<u64> {
        Some(u32::from_be_bytes(body.get(i..i + 4)?.try_into().ok()?) as u64)
    };
    let (scale, duration) = match *body.first()? {
        0 => (be32(12)?, be32(16)?),
        1 => (
            be32(20)?,
            u64::from_be_bytes(body.get(24..32)?.try_into().ok()?),
        ),
        _ => return None,
    };
    (scale > 0).then(|| ((duration + scale / 2) / scale) as u32)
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
    Video,
    /// Vinda da base de conhecimento, que só guarda o texto ou a legenda.
    Unknown,
}
