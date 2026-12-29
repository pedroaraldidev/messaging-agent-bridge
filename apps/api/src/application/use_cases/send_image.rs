use std::path::Path;
use std::sync::Arc;

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;
use crate::domain::contact::{image_mime, image_size};
use crate::domain::message::OutgoingImage;

/// Maior imagem aceita (o WhatsApp recusa imagens acima de 16 MB).
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// Erros de validação, para a API responder 400 em vez de 502.
#[derive(Debug, PartialEq, Eq)]
pub enum ImageError {
    NotFound,
    TooLarge,
    NotAnImage,
    Unreadable(String),
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "arquivo não encontrado"),
            Self::TooLarge => write!(f, "imagem maior que 16 MB"),
            Self::NotAnImage => write!(f, "o arquivo não é PNG nem JPEG"),
            Self::Unreadable(e) => write!(f, "não foi possível ler o arquivo: {e}"),
        }
    }
}

/// Lê e valida uma imagem local: PNG ou JPEG pelo conteúdo, até 16 MB.
pub async fn load_image(path: &Path, caption: Option<String>) -> Result<OutgoingImage, ImageError> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ImageError::NotFound,
            _ => ImageError::Unreadable(e.to_string()),
        })?;
    if !metadata.is_file() {
        return Err(ImageError::NotFound);
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|e| ImageError::Unreadable(e.to_string()))?;
    let mime = image_mime(&bytes).ok_or(ImageError::NotAnImage)?;
    Ok(OutgoingImage {
        size: image_size(&bytes),
        bytes,
        mime,
        caption: caption.filter(|c| !c.trim().is_empty()),
    })
}

/// Caso de uso: enviar uma imagem já validada. Só envia com a sessão conectada.
pub struct SendImageUseCase<P: WhatsAppSessionPort> {
    session: Arc<P>,
}

impl<P: WhatsAppSessionPort> SendImageUseCase<P> {
    pub fn new(session: Arc<P>) -> Self {
        Self { session }
    }

    pub async fn execute(&self, chat: &str, image: OutgoingImage) -> Result<String, AppError> {
        if !self.session.snapshot().await?.state.can_send() {
            return Err(AppError::Whatsapp(
                "sessão não conectada: não dá para enviar".into(),
            ));
        }
        self.session.send_image(chat, image).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("mab-img-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn accepts_png_and_rejects_other_files() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&10u32.to_be_bytes());
        png.extend_from_slice(&20u32.to_be_bytes());
        let ok = temp("ok.png", &png);
        let image = load_image(&ok, Some("  ".into())).await.unwrap();
        assert_eq!(image.mime, "image/png");
        assert_eq!(image.size, Some((10, 20)));
        assert_eq!(image.caption, None);

        // Extensão de imagem não basta: vale o conteúdo.
        let fake = temp("fake.jpg", b"%PDF-1.7 segredo");
        assert_eq!(
            load_image(&fake, None).await.unwrap_err(),
            ImageError::NotAnImage
        );

        let missing = std::env::temp_dir().join("mab-img-nao-existe.png");
        assert_eq!(
            load_image(&missing, None).await.unwrap_err(),
            ImageError::NotFound
        );

        std::fs::remove_file(ok).unwrap();
        std::fs::remove_file(fake).unwrap();
    }
}
