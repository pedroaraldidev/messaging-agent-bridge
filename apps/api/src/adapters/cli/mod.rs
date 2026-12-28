//! Modo `cli` (`MODE=cli`). Pareia o número (mostra o QR) e espera a conexão.
//! A sessão fica salva no banco, então a próxima execução conecta sem QR.
//! Com `send <chat> <texto>`, envia uma mensagem de texto e sai (teste manual).

use std::sync::Arc;
use std::time::Duration;

use qrcode::QrCode;
use qrcode::render::unicode;

use crate::application::error::AppError;
use crate::application::use_cases::connect_session::ConnectSessionUseCase;
use crate::application::use_cases::get_session_status::GetSessionStatusUseCase;
use crate::application::use_cases::send_text::SendTextUseCase;
use crate::domain::session::SessionState;
use crate::infra::config::Config;
use crate::infra::whatsapp::WhatsAppRustSession;

const PAIRING_TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

pub async fn bootstrap(config: &Config) -> Result<(), AppError> {
    let send_args = send_args()?;
    let session = Arc::new(WhatsAppRustSession::new(config.whatsapp_session_db.clone()));
    let connect = ConnectSessionUseCase::new(Arc::clone(&session));
    let status = GetSessionStatusUseCase::new(Arc::clone(&session));
    let send = SendTextUseCase::new(Arc::clone(&session));

    connect.execute().await?;
    tokio::time::timeout(PAIRING_TIMEOUT, wait_until_connected(&status))
        .await
        .map_err(|_| AppError::Whatsapp("tempo esgotado esperando a conexão".into()))??;

    if let Some((chat, text)) = send_args {
        send.execute(&chat, &text).await?;
        println!("mensagem enviada para {chat}");
    }
    Ok(())
}

/// `send <chat> <texto>` pelos argumentos do processo. Sem argumentos, devolve `None` (só pareia).
fn send_args() -> Result<Option<(String, String)>, AppError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => Ok(None),
        [cmd, chat, text] if cmd == "send" => Ok(Some((chat.clone(), text.clone()))),
        [cmd, ..] if cmd == "send" => Err(AppError::Config("uso: send <chat> <texto>".into())),
        _ => Ok(None),
    }
}

async fn wait_until_connected(
    status: &GetSessionStatusUseCase<WhatsAppRustSession>,
) -> Result<(), AppError> {
    let mut shown: Option<String> = None;
    loop {
        let snapshot = status.execute().await?;
        if snapshot.pairing_code != shown {
            if let Some(code) = &snapshot.pairing_code {
                print_qr(code)?;
            }
            shown = snapshot.pairing_code.clone();
        }
        if snapshot.state == SessionState::Connected {
            println!("WhatsApp conectado");
            return Ok(());
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn print_qr(code: &str) -> Result<(), AppError> {
    let qr =
        QrCode::new(code.as_bytes()).map_err(|e| AppError::Whatsapp(format!("gerar o QR: {e}")))?;
    let image = qr.render::<unicode::Dense1x2>().build();
    println!(
        "Escaneie no celular: WhatsApp > Aparelhos conectados > Conectar um aparelho\n{image}"
    );
    Ok(())
}
