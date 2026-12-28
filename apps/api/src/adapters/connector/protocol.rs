//! Mensagens do Orca Messenger Relay (protocolo v1: JSON-RPC 2.0, uma linha por mensagem).
//! Funções puras: montam e leem JSON, sem I/O. Contrato: `docs/connector-protocol.md` do relay.

use serde_json::{Value, json};

use crate::domain::message::{Content, IncomingMessage, Media, MediaKind};
use crate::domain::session::SessionState;

/// Versão do protocolo que este conector fala (a maior que ele suporta, dentro da major 1).
pub const PROTOCOL_VERSION: &str = "1.0";

pub const ERR_FAILED: i64 = -32000;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID: i64 = -32602;
pub const ERR_RATE_LIMITED: i64 = -32003;
pub const ERR_NOT_CONNECTED: i64 = -32005;

/// Limite de texto por envio. O relay já divide o texto nesse tamanho.
const MAX_CHUNK: u32 = 4000;

/// Resposta de sucesso a uma requisição do relay.
pub fn result(id: &Value, value: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": value})
}

/// Erro de uma requisição. `kind` vai em `data.kind`, como o relay espera.
pub fn error(id: &Value, code: i64, kind: &str, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message, "data": {"kind": kind}}
    })
}

/// Requisição do conector para o relay (`inbound`, `stranger`...).
pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// Notificação sem resposta (`status`, `pairing`).
pub fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

/// Resultado de `initialize`: o que este conector sabe fazer. Só o anunciado é usado pelo relay.
pub fn initialize_result() -> Value {
    json!({
        "protocol": PROTOCOL_VERSION,
        "connector": {
            "kind": "whatsapp-rust",
            "platform": "whatsapp",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "capabilities": {
            "text": {"maxChunk": MAX_CHUNK, "formatting": "whatsapp"},
            "pairing": ["qr"],
        },
    })
}

/// Nome do estado para a notificação `status`.
pub fn state_name(state: SessionState) -> &'static str {
    match state {
        SessionState::Disconnected => "disconnected",
        SessionState::AwaitingPairing => "pairing",
        SessionState::Connected => "connected",
    }
}

/// Números de `settings.allowed`, já sem símbolos (o relay manda, por exemplo, `+55 11 9...`).
pub fn allowed_numbers(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(phone_digits)
                .filter(|digits| !digits.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Converte uma mensagem recebida em `inbound`. Devolve `None` quando ela não deve chegar ao
/// relay: grupos (o conector não anuncia `groups`), outras conversas e remetentes fora da lista.
pub fn inbound_params(message: &IncomingMessage, allowed: &[String]) -> Option<Value> {
    if !is_private_chat(&message.chat) {
        return None;
    }
    let sender = phone_digits(&message.sender);
    if !allowed.contains(&sender) {
        return None;
    }

    let mut params = json!({
        "id": message.id,
        "chat": message.chat,
        "sender": sender,
        "ts": message.timestamp,
        "text": "",
        "kind": "text",
        "edited": false,
        "deleted": false,
    });
    if let Some(name) = &message.sender_name {
        params["senderName"] = json!(name);
    }
    match &message.content {
        Content::Text(text) => params["text"] = json!(text),
        Content::Media(media) => {
            params["text"] = json!(media.caption.clone().unwrap_or_default());
            params["kind"] = json!(media_kind(media.kind));
            params["media"] = media_json(media);
        }
    }
    Some(params)
}

/// Conversas privadas: contato (`@s.whatsapp.net`) ou identificador oculto (`@lid`).
fn is_private_chat(chat: &str) -> bool {
    chat.ends_with("@s.whatsapp.net") || chat.ends_with("@lid")
}

/// Só os dígitos do usuário (antes do `@`), como a lista de permitidos do relay.
fn phone_digits(value: &str) -> String {
    value
        .split('@')
        .next()
        .unwrap_or("")
        .chars()
        .filter(char::is_ascii_digit)
        .collect()
}

fn media_kind(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image",
        MediaKind::Audio | MediaKind::Voice => "audio",
        MediaKind::Document => "document",
        MediaKind::Sticker => "sticker",
        MediaKind::Video => "unknown",
    }
}

/// Mídia como o relay espera: caminho dentro da `inboxDir`, ou o motivo de não ter o arquivo.
fn media_json(media: &Media) -> Value {
    let mut value = json!({});
    match (media.kind, &media.path) {
        (MediaKind::Video, _) => value["error"] = json!("video is not supported"),
        (_, Some(path)) => value["path"] = json!(path.to_string_lossy().into_owned()),
        (_, None) => value["error"] = json!("download failed"),
    }
    if let Some(mime) = &media.mime_type {
        value["mime"] = json!(mime);
    }
    if let Some(name) = &media.file_name {
        value["fileName"] = json!(name);
    }
    if media.kind == MediaKind::Voice {
        value["voice"] = json!(true);
    }
    value
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const OWNER: &str = "5511999000002";

    fn allowed() -> Vec<String> {
        vec![OWNER.to_string()]
    }

    fn text_from(sender: &str, chat: &str, text: &str) -> IncomingMessage {
        IncomingMessage {
            id: "3EB0A1".into(),
            chat: chat.into(),
            sender: sender.into(),
            sender_name: Some("Ana".into()),
            timestamp: 1_765_190_400,
            content: Content::Text(text.into()),
        }
    }

    fn media_from(kind: MediaKind, path: Option<PathBuf>) -> IncomingMessage {
        IncomingMessage {
            id: "3EB0B2".into(),
            chat: format!("{OWNER}@s.whatsapp.net"),
            sender: format!("{OWNER}@s.whatsapp.net"),
            sender_name: None,
            timestamp: 1_765_190_400,
            content: Content::Media(Media {
                kind,
                mime_type: Some("audio/ogg".into()),
                caption: None,
                file_name: None,
                path,
            }),
        }
    }

    #[test]
    fn forwards_text_from_an_allowed_contact() {
        let message = text_from(
            &format!("{OWNER}@s.whatsapp.net"),
            &format!("{OWNER}@s.whatsapp.net"),
            "oi",
        );
        let params = inbound_params(&message, &allowed()).expect("deve encaminhar");

        assert_eq!(params["id"], "3EB0A1");
        assert_eq!(params["chat"], format!("{OWNER}@s.whatsapp.net"));
        assert_eq!(params["sender"], OWNER);
        assert_eq!(params["senderName"], "Ana");
        assert_eq!(params["ts"], 1_765_190_400);
        assert_eq!(params["kind"], "text");
        assert_eq!(params["text"], "oi");
    }

    #[test]
    fn drops_senders_outside_the_allowed_list() {
        let message = text_from(
            "5511888000001@s.whatsapp.net",
            "5511888000001@s.whatsapp.net",
            "oi",
        );
        assert!(inbound_params(&message, &allowed()).is_none());
    }

    #[test]
    fn drops_group_messages() {
        let message = text_from(
            &format!("{OWNER}@s.whatsapp.net"),
            "120363000000000000@g.us",
            "oi grupo",
        );
        assert!(inbound_params(&message, &allowed()).is_none());
    }

    #[test]
    fn voice_note_is_audio_with_voice_flag_and_path() {
        let path = PathBuf::from("data/inbox/3EB0B2.ogg");
        let params = inbound_params(&media_from(MediaKind::Voice, Some(path)), &allowed())
            .expect("deve encaminhar");

        assert_eq!(params["kind"], "audio");
        assert_eq!(params["media"]["voice"], true);
        assert_eq!(params["media"]["mime"], "audio/ogg");
        assert!(
            params["media"]["path"]
                .as_str()
                .unwrap()
                .ends_with("3EB0B2.ogg")
        );
    }

    #[test]
    fn media_without_file_reports_download_failure() {
        let params = inbound_params(&media_from(MediaKind::Image, None), &allowed())
            .expect("deve encaminhar");

        assert_eq!(params["kind"], "image");
        assert_eq!(params["media"]["error"], "download failed");
        assert!(params["media"].get("path").is_none());
    }

    #[test]
    fn video_is_reported_as_unsupported() {
        let path = PathBuf::from("data/inbox/3EB0B2.mp4");
        let params = inbound_params(&media_from(MediaKind::Video, Some(path)), &allowed())
            .expect("deve encaminhar");

        assert_eq!(params["kind"], "unknown");
        assert_eq!(params["media"]["error"], "video is not supported");
    }

    #[test]
    fn allowed_numbers_drop_symbols() {
        let settings = json!(["+55 (11) 99900-0002", "", 42]);
        assert_eq!(
            allowed_numbers(&settings),
            vec!["5511999000002".to_string()]
        );
        assert!(allowed_numbers(&Value::Null).is_empty());
    }

    #[test]
    fn state_names_match_the_protocol() {
        assert_eq!(state_name(SessionState::Connected), "connected");
        assert_eq!(state_name(SessionState::AwaitingPairing), "pairing");
        assert_eq!(state_name(SessionState::Disconnected), "disconnected");
    }
}
