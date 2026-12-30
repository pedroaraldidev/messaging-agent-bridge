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

/// Resposta numa conversa para a aprovação de posts: clique num botão (com o id dele) ou texto.
/// Inclui as mensagens do próprio número (`from_me`), que não vão ao webhook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyEvent {
    pub chat: String,
    pub from_me: bool,
    /// Telefone de quem respondeu (só dígitos); `None` para o próprio número.
    pub sender_phone: Option<String>,
    /// Nome que a pessoa mostra no WhatsApp.
    pub sender_name: Option<String>,
    pub button_id: Option<String>,
    pub text: Option<String>,
    /// Foto ou vídeo (já baixado), só nas conversas vigiadas (o grupo de aprovação).
    pub media: Option<Media>,
}

/// Mensagem com botões de resposta rápida (experimental: o WhatsApp pode não mostrar os botões
/// em todos os aparelhos quando a mensagem sai de um cliente não oficial).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingButtons {
    pub text: String,
    pub footer: Option<String>,
    /// `(id, texto do botão)`, de 1 a 3.
    pub buttons: Vec<(String, String)>,
}

pub const MAX_BUTTONS: usize = 3;
pub const MAX_BUTTON_TEXT: usize = 20;
pub const MAX_BUTTONS_BODY: usize = 1024;

impl OutgoingButtons {
    /// Confere os limites do WhatsApp: texto de até 1024 caracteres, de 1 a 3 botões com até 20
    /// caracteres e ids diferentes. Botão sem id usa o próprio texto.
    pub fn new(
        text: &str,
        footer: Option<&str>,
        buttons: &[(Option<String>, String)],
    ) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("texto vazio".into());
        }
        if text.chars().count() > MAX_BUTTONS_BODY {
            return Err(format!("texto com mais de {MAX_BUTTONS_BODY} caracteres"));
        }
        if buttons.is_empty() || buttons.len() > MAX_BUTTONS {
            return Err(format!("informe de 1 a {MAX_BUTTONS} botões"));
        }
        let mut list: Vec<(String, String)> = Vec::with_capacity(buttons.len());
        for (id, label) in buttons {
            let label = label.trim();
            if label.is_empty() {
                return Err("botão sem texto".into());
            }
            if label.chars().count() > MAX_BUTTON_TEXT {
                return Err(format!(
                    "botão \"{label}\" com mais de {MAX_BUTTON_TEXT} caracteres"
                ));
            }
            let id = id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .unwrap_or(label)
                .to_string();
            if list.iter().any(|(other, _)| *other == id) {
                return Err(format!("dois botões com o id \"{id}\""));
            }
            list.push((id, label.to_string()));
        }
        Ok(Self {
            text: text.to_string(),
            footer: footer
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_string),
            buttons: list,
        })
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
    /// Mensagem com botões: não dá para editar o texto.
    Interactive,
    /// Vinda da base de conhecimento, que só guarda o texto ou a legenda.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(id: Option<&str>, text: &str) -> (Option<String>, String) {
        (id.map(str::to_string), text.to_string())
    }

    #[test]
    fn buttons_follow_whatsapp_limits() {
        let ok = OutgoingButtons::new(
            " Oi ",
            Some(" teste "),
            &[b(Some("sim"), "Sim"), b(None, "Não")],
        )
        .unwrap();
        assert_eq!(ok.text, "Oi");
        assert_eq!(ok.footer.as_deref(), Some("teste"));
        assert_eq!(
            ok.buttons,
            vec![("sim".into(), "Sim".into()), ("Não".into(), "Não".into())]
        );
        assert_eq!(
            OutgoingButtons::new("x", Some(" "), &[b(None, "A")])
                .unwrap()
                .footer,
            None
        );

        assert_eq!(
            OutgoingButtons::new(" ", None, &[b(None, "A")]).unwrap_err(),
            "texto vazio"
        );
        assert!(OutgoingButtons::new(&"a".repeat(1025), None, &[b(None, "A")]).is_err());
        assert!(
            OutgoingButtons::new("x", None, &[])
                .unwrap_err()
                .contains("de 1 a 3")
        );
        assert!(
            OutgoingButtons::new(
                "x",
                None,
                &[b(None, "A"), b(None, "B"), b(None, "C"), b(None, "D")]
            )
            .is_err()
        );
        assert_eq!(
            OutgoingButtons::new("x", None, &[b(None, " ")]).unwrap_err(),
            "botão sem texto"
        );
        assert!(
            OutgoingButtons::new("x", None, &[b(None, &"a".repeat(21))])
                .unwrap_err()
                .contains("20")
        );
        assert!(
            OutgoingButtons::new("x", None, &[b(Some("1"), "A"), b(Some("1"), "B")])
                .unwrap_err()
                .contains("id")
        );
    }
}
