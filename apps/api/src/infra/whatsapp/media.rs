//! Mídia recebida: identifica o tipo, baixa e salva em disco (`data/media/`).

use std::path::Path;

use whatsapp_rust::download::{DownloadLimits, Downloadable};
use whatsapp_rust::prelude::{Client, MessageContext};

use crate::domain::message::{Media, MediaKind};

/// Limite por arquivo, para um download não encher o disco.
const MAX_MEDIA_BYTES: u64 = 64 * 1024 * 1024;

/// Campos da mensagem que não dependem do tipo de mídia.
struct Details {
    mime_type: Option<String>,
    caption: Option<String>,
    file_name: Option<String>,
}

/// Mídia da mensagem, se houver. Mensagens sem mídia devolvem `None`.
pub async fn media_of(ctx: &MessageContext, media_dir: &Path) -> Option<Media> {
    let message = super::base_message(&ctx.message);

    if let Some(image) = message.image_message.as_option() {
        let details = Details {
            mime_type: image.mimetype.clone(),
            caption: image.caption.clone(),
            file_name: None,
        };
        return Some(store(ctx, media_dir, MediaKind::Image, image, details).await);
    }
    if let Some(video) = message.video_message.as_option() {
        let details = Details {
            mime_type: video.mimetype.clone(),
            caption: video.caption.clone(),
            file_name: None,
        };
        return Some(store(ctx, media_dir, MediaKind::Video, video, details).await);
    }
    if let Some(audio) = message.audio_message.as_option() {
        let kind = if audio.ptt == Some(true) {
            MediaKind::Voice
        } else {
            MediaKind::Audio
        };
        let details = Details {
            mime_type: audio.mimetype.clone(),
            caption: None,
            file_name: None,
        };
        return Some(store(ctx, media_dir, kind, audio, details).await);
    }
    if let Some(document) = message.document_message.as_option() {
        let details = Details {
            mime_type: document.mimetype.clone(),
            caption: document.caption.clone(),
            file_name: document.file_name.clone(),
        };
        return Some(store(ctx, media_dir, MediaKind::Document, document, details).await);
    }
    if let Some(sticker) = message.sticker_message.as_option() {
        let details = Details {
            mime_type: sticker.mimetype.clone(),
            caption: None,
            file_name: None,
        };
        return Some(store(ctx, media_dir, MediaKind::Sticker, sticker, details).await);
    }
    None
}

/// Baixa e salva a mídia. Falha de download não derruba o worker: a mensagem segue com `path: None`.
async fn store(
    ctx: &MessageContext,
    media_dir: &Path,
    kind: MediaKind,
    downloadable: &dyn Downloadable,
    details: Details,
) -> Media {
    let ext = extension(details.mime_type.as_deref(), details.file_name.as_deref());
    let path = media_dir.join(format!("{}.{ext}", ctx.info.id.as_str()));
    let saved = match save(&ctx.client, downloadable, media_dir, &path).await {
        Ok(()) => Some(path),
        Err(error) => {
            tracing::warn!(%error, "falha ao salvar mídia recebida");
            None
        }
    };
    Media {
        kind,
        mime_type: details.mime_type,
        caption: details.caption,
        file_name: details.file_name,
        path: saved,
    }
}

async fn save(
    client: &Client,
    downloadable: &dyn Downloadable,
    dir: &Path,
    path: &Path,
) -> Result<(), String> {
    let limits = DownloadLimits::new(MAX_MEDIA_BYTES, MAX_MEDIA_BYTES);
    let bytes = client
        .download(downloadable, limits)
        .await
        .map_err(|e| e.to_string())?;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| e.to_string())?;
    tokio::fs::write(path, bytes)
        .await
        .map_err(|e| e.to_string())
}

/// Extensão do arquivo: primeiro pelo nome original, depois pelo MIME. Desconhecido vira `bin`.
fn extension(mime_type: Option<&str>, file_name: Option<&str>) -> String {
    let from_name = file_name
        .and_then(|name| Path::new(name).extension())
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            ext.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(8)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|ext| !ext.is_empty());
    if let Some(ext) = from_name {
        return ext;
    }

    let mime = mime_type.and_then(|m| m.split(';').next()).map(str::trim);
    match mime {
        Some("image/jpeg") => "jpg",
        Some("image/png") => "png",
        Some("image/webp") => "webp",
        Some("image/gif") => "gif",
        Some("video/mp4") => "mp4",
        Some("audio/ogg") => "ogg",
        Some("audio/mpeg") => "mp3",
        Some("audio/mp4") => "m4a",
        Some("application/pdf") => "pdf",
        _ => "bin",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_original_file_extension() {
        assert_eq!(
            extension(Some("application/pdf"), Some("Contrato.PDF")),
            "pdf"
        );
    }

    #[test]
    fn falls_back_to_the_mime_type() {
        assert_eq!(extension(Some("image/jpeg; charset=x"), None), "jpg");
        assert_eq!(extension(Some("audio/ogg; codecs=opus"), None), "ogg");
    }

    #[test]
    fn unknown_types_become_bin() {
        assert_eq!(extension(None, None), "bin");
        assert_eq!(extension(Some("application/x-unknown"), None), "bin");
    }
}
