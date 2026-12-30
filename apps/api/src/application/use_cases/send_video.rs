use std::path::Path;
use std::sync::Arc;

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;
use crate::domain::message::{OutgoingVideo, mp4_seconds, video_mime};

/// Maior vídeo aceito para envio como vídeo (acima disso o WhatsApp costuma recusar).
pub const MAX_VIDEO_BYTES: u64 = 64 * 1024 * 1024;

/// Erros de validação, para a API responder 400 em vez de 502.
#[derive(Debug, PartialEq, Eq)]
pub enum VideoError {
    NotFound,
    TooLarge,
    NotAVideo,
    Unreadable(String),
}

impl std::fmt::Display for VideoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "arquivo não encontrado"),
            Self::TooLarge => write!(f, "vídeo maior que 64 MB"),
            Self::NotAVideo => write!(f, "o arquivo não é um vídeo MP4"),
            Self::Unreadable(e) => write!(f, "não foi possível ler o arquivo: {e}"),
        }
    }
}

/// Lê e valida um vídeo local: MP4 pelo conteúdo, até 64 MB.
pub async fn load_video(path: &Path, caption: Option<String>) -> Result<OutgoingVideo, VideoError> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => VideoError::NotFound,
            _ => VideoError::Unreadable(e.to_string()),
        })?;
    if !metadata.is_file() {
        return Err(VideoError::NotFound);
    }
    if metadata.len() > MAX_VIDEO_BYTES {
        return Err(VideoError::TooLarge);
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|e| VideoError::Unreadable(e.to_string()))?;
    let mime = video_mime(&bytes).ok_or(VideoError::NotAVideo)?;
    Ok(OutgoingVideo {
        seconds: mp4_seconds(&bytes),
        bytes,
        mime,
        caption: caption.filter(|c| !c.trim().is_empty()),
    })
}

/// Caso de uso: enviar um vídeo já validado. Só envia com a sessão conectada.
pub struct SendVideoUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
}

impl<P: WhatsAppSessionPort> SendVideoUseCase<P> {
    pub fn new(session: Arc<P>) -> Self {
        Self { session }
    }

    pub async fn execute(&self, chat: &str, video: OutgoingVideo) -> Result<String, AppError> {
        if !self.session.snapshot().await?.state.can_send() {
            return Err(AppError::Whatsapp(
                "sessão não conectada: não dá para enviar".into(),
            ));
        }
        self.session.send_video(chat, video).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MP4 mínimo: `ftyp` e um `mvhd` versão 0 com escala 1000 e duração 25.733 s.
    fn tiny_mp4() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0, 0, 0, 16]);
        bytes.extend_from_slice(b"ftypisom");
        bytes.extend_from_slice(&[0, 0, 2, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 32]);
        bytes.extend_from_slice(b"mvhd");
        bytes.extend_from_slice(&[0, 0, 0, 0]); // versão e flags
        bytes.extend_from_slice(&[0; 8]); // criação e modificação
        bytes.extend_from_slice(&1000u32.to_be_bytes());
        bytes.extend_from_slice(&25_733u32.to_be_bytes());
        bytes
    }

    fn temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("send-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn loads_mp4_with_duration_and_trims_empty_caption() {
        let path = temp("ok.mp4", &tiny_mp4());
        let video = load_video(&path, Some("  ".into())).await.unwrap();
        assert_eq!(video.mime, "video/mp4");
        assert_eq!(video.seconds, Some(26));
        assert_eq!(video.caption, None);
        let video = load_video(&path, Some("legenda".into())).await.unwrap();
        assert_eq!(video.caption.as_deref(), Some("legenda"));
    }

    #[tokio::test]
    async fn rejects_missing_files_folders_and_non_videos() {
        let dir = std::env::temp_dir();
        assert_eq!(
            load_video(&dir.join("nao-existe.mp4"), None)
                .await
                .unwrap_err(),
            VideoError::NotFound
        );
        assert_eq!(
            load_video(&dir, None).await.unwrap_err(),
            VideoError::NotFound
        );
        let jpeg = temp("foto.mp4", &[0xFF, 0xD8, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            load_video(&jpeg, None).await.unwrap_err(),
            VideoError::NotAVideo
        );
        assert_eq!(VideoError::TooLarge.to_string(), "vídeo maior que 64 MB");
    }

    #[test]
    fn reads_mp4_duration_in_both_header_versions() {
        assert_eq!(mp4_seconds(&tiny_mp4()), Some(26));
        let mut v1 = b"mvhd".to_vec();
        v1.extend_from_slice(&[1, 0, 0, 0]);
        v1.extend_from_slice(&[0; 16]);
        v1.extend_from_slice(&600u32.to_be_bytes());
        v1.extend_from_slice(&6000u64.to_be_bytes());
        assert_eq!(mp4_seconds(&v1), Some(10));
        assert_eq!(mp4_seconds(b"sem caixa"), None);
        let mut zero = tiny_mp4();
        let at = zero.len() - 8;
        zero[at..at + 4].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(mp4_seconds(&zero), None);
        assert_eq!(video_mime(b"curto"), None);
    }
}
