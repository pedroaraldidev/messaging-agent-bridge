//! Modo `worker` (`MODE=worker`). Mantém a sessão ativa e registra as mensagens recebidas.
//! Exige uma sessão já pareada: rode `MODE=cli` antes.

use std::sync::Arc;

use tokio::sync::broadcast::error::RecvError;

use crate::adapters::connection::wait_until_connected;
use crate::application::error::AppError;
use crate::application::use_cases::connect_session::ConnectSessionUseCase;
use crate::application::use_cases::get_session_status::GetSessionStatusUseCase;
use crate::application::use_cases::receive_messages::ReceiveMessagesUseCase;
use crate::domain::message::{Content, IncomingMessage};
use crate::infra::config::Config;
use crate::infra::whatsapp::WhatsAppRustSession;

pub async fn bootstrap(config: &Config) -> Result<(), AppError> {
    let session = Arc::new(WhatsAppRustSession::new(config.whatsapp_session_db.clone()));
    let connect = ConnectSessionUseCase::new(Arc::clone(&session));
    let status = GetSessionStatusUseCase::new(Arc::clone(&session));
    let receive = ReceiveMessagesUseCase::new(Arc::clone(&session));

    // Assina antes de conectar, para não perder mensagens que chegam logo na conexão.
    let mut incoming = receive.execute();
    connect.execute().await?;
    wait_until_connected(&status).await?;
    tracing::info!("WhatsApp conectado; aguardando mensagens (Ctrl+C para sair)");

    loop {
        tokio::select! {
            received = incoming.recv() => match received {
                Ok(message) => log_message(&message),
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "mensagens perdidas por lentidão");
                }
                Err(RecvError::Closed) => break,
            },
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("encerrando");
                break;
            }
        }
    }
    Ok(())
}

fn log_message(message: &IncomingMessage) {
    match &message.content {
        Content::Text(text) => tracing::info!(
            chat = %message.chat,
            sender = %message.sender,
            %text,
            "mensagem recebida"
        ),
        Content::Media(media) => tracing::info!(
            chat = %message.chat,
            sender = %message.sender,
            kind = ?media.kind,
            mime = ?media.mime_type,
            caption = ?media.caption,
            path = ?media.path,
            "mídia recebida"
        ),
    }
}
