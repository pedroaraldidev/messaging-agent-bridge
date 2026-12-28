use std::fmt;

/// Erro da aplicação. Mensagem genérica para quem está de fora; detalhe fica no log.
#[derive(Debug)]
pub enum AppError {
    Config(String),
    Whatsapp(String),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::Config(msg) => write!(f, "configuração inválida: {msg}"),
            AppError::Whatsapp(msg) => write!(f, "falha no WhatsApp: {msg}"),
        }
    }
}

impl std::error::Error for AppError {}
