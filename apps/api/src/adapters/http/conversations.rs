//! Rotas do atendimento (`/conversations/...`): as conversas com os bots, a conversa inteira e as
//! ações do painel (pausar o bot, devolver ao bot e reenviar uma mensagem que não chegou).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::{ApiError, AppState};
use crate::application::ports::WhatsAppSessionPort;
use crate::infra::conversations::{
    Author, ConversationEntry, ConversationLog, ConversationSummary, MediaEntry, is_group,
    sent_media,
};

/// Mais mensagens numa resposta de `GET /conversations/messages`.
const MAX_MESSAGES: usize = 1_000;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/conversations", get(list))
        .route("/conversations/messages", get(messages))
        .route("/conversations/pause", post(pause))
        .route("/conversations/resume", post(resume))
        .route("/conversations/redeliver", post(redeliver))
        .route("/conversations/media", get(media))
}

fn log(state: &AppState) -> Result<&Arc<ConversationLog>, ApiError> {
    state.conversations.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "registro de atendimentos desligado (CONVERSATION_LOG)",
        )
    })
}

/// Releitura dos nomes dos grupos: no máximo uma por minuto quando falta um nome, e a cada 10
/// minutos para pegar grupos renomeados.
const GROUPS_RETRY: Duration = Duration::from_secs(60);
const GROUPS_REFRESH: Duration = Duration::from_secs(600);
const GROUPS_TIMEOUT: Duration = Duration::from_secs(5);

/// Nomes dos grupos do WhatsApp (JID → nome), lidos da sessão e guardados em memória: o painel
/// pede a lista a cada poucos segundos e listar os grupos vai ao servidor do WhatsApp.
#[derive(Default)]
pub(super) struct GroupNames {
    inner: Mutex<(HashMap<String, String>, Option<Instant>)>,
}

impl GroupNames {
    /// Precisa ler de novo para conhecer `wanted`?
    fn stale(&self, wanted: &[&str], now: Instant) -> bool {
        let Ok(inner) = self.inner.lock() else {
            return false;
        };
        let (names, last) = &*inner;
        match last {
            None => true,
            Some(last) => {
                let age = now.duration_since(*last);
                age >= GROUPS_REFRESH
                    || (age >= GROUPS_RETRY && wanted.iter().any(|jid| !names.contains_key(*jid)))
            }
        }
    }

    fn store(&self, found: Option<HashMap<String, String>>, now: Instant) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(found) = found {
                inner.0.extend(found);
            }
            inner.1 = Some(now);
        }
    }

    pub(super) fn name(&self, jid: &str) -> Option<String> {
        self.inner.lock().ok()?.0.get(jid).cloned()
    }
}

/// Relê os nomes dos grupos na sessão quando algum de `wanted` falta (ou estão velhos).
pub(super) async fn refresh_group_names(state: &AppState, wanted: &[&str]) {
    if wanted.is_empty() || !state.group_names.stale(wanted, Instant::now()) {
        return;
    }
    let found = tokio::time::timeout(GROUPS_TIMEOUT, state.session.search_groups(""))
        .await
        .ok()
        .and_then(Result::ok)
        .map(|groups| groups.into_iter().map(|g| (g.jid, g.name)).collect());
    state.group_names.store(found, Instant::now());
}

/// Nome do grupo no WhatsApp, lendo de novo da sessão se ainda não o conhece.
pub(super) async fn group_name(state: &AppState, jid: &str) -> Option<String> {
    refresh_group_names(state, &[jid]).await;
    state.group_names.name(jid).filter(|n| !n.trim().is_empty())
}

/// `GET /conversations`: conversas com os bots, da mais recente para a mais antiga. Cada grupo é
/// uma conversa só, com o nome dele no WhatsApp.
async fn list(State(state): State<AppState>) -> Result<Json<Vec<ConversationSummary>>, ApiError> {
    let mut list = log(&state)?.summaries();
    let wanted: Vec<&str> = list
        .iter()
        .filter(|s| s.group)
        .map(|s| s.chat.as_str())
        .collect();
    refresh_group_names(&state, &wanted).await;
    for summary in list.iter_mut().filter(|s| s.group) {
        summary.name = state
            .group_names
            .name(&summary.chat)
            .filter(|n| !n.trim().is_empty());
    }
    Ok(Json(list))
}

#[derive(Deserialize)]
struct MessagesQuery {
    chat: String,
    limit: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConversationBody {
    chat: String,
    /// Conversa de grupo: as mensagens do cliente trazem quem escreveu (`name`, `phone`).
    group: bool,
    /// Nome do grupo, quando a sessão já o informou.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    paused: bool,
    messages: Vec<ConversationEntry>,
}

/// `GET /conversations/messages?chat=...&limit=N`: as últimas mensagens da conversa (padrão 200).
async fn messages(
    State(state): State<AppState>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<ConversationBody>, ApiError> {
    let log = log(&state)?;
    let chat = log.canonical(query.chat.trim());
    let limit = query.limit.unwrap_or(200).clamp(1, MAX_MESSAGES);
    Ok(Json(ConversationBody {
        paused: crate::application::ports::AttendancePort::is_paused(log.as_ref(), &chat),
        messages: log.messages(&chat, limit),
        group: is_group(&chat),
        name: state.group_names.name(&chat),
        chat,
    }))
}

#[derive(Deserialize)]
struct MediaQuery {
    path: String,
}

/// `GET /conversations/media?path=...`: um arquivo da pasta de mídia desta conexão (recebido ou
/// enviado), para o painel mostrar. Qualquer outro caminho responde 404.
async fn media(
    State(state): State<AppState>,
    Query(query): Query<MediaQuery>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    let log = log(&state)?;
    let file = log.media_file(&query.path).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "arquivo não encontrado na pasta de mídia",
        )
    })?;
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, mime_for(&file)),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

/// Tipo do arquivo pela extensão; o resto vai como binário.
fn mime_for(file: &Path) -> &'static str {
    let ext = file
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ogg" | "opus" | "oga" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "mp4" => "video/mp4",
        "3gp" => "video/3gpp",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[derive(Deserialize)]
struct ChatBody {
    chat: String,
}

#[derive(Serialize)]
struct PauseDone {
    chat: String,
    paused: bool,
}

/// `POST /conversations/pause` com `{"chat"}`: o bot para de receber e de enviar nesta conversa.
async fn pause(
    State(state): State<AppState>,
    Json(body): Json<ChatBody>,
) -> Result<Json<PauseDone>, ApiError> {
    set_paused(&state, &body.chat, true)
}

/// `POST /conversations/resume` com `{"chat"}`: devolve a conversa ao bot.
async fn resume(
    State(state): State<AppState>,
    Json(body): Json<ChatBody>,
) -> Result<Json<PauseDone>, ApiError> {
    set_paused(&state, &body.chat, false)
}

fn set_paused(state: &AppState, chat: &str, paused: bool) -> Result<Json<PauseDone>, ApiError> {
    if chat.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "chat vazio"));
    }
    let log = log(state)?;
    log.set_paused(chat.trim(), paused)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tracing::info!(chat, paused, "atendimento pelo painel");
    Ok(Json(PauseDone {
        chat: log.canonical(chat.trim()),
        paused,
    }))
}

#[derive(Deserialize)]
struct RedeliverBody {
    chat: String,
    /// Mensagem do cliente a reenviar; ausente: a última dele.
    id: Option<String>,
}

#[derive(Serialize)]
struct RedeliverDone {
    status: &'static str,
    id: String,
}

/// `POST /conversations/redeliver` com `{"chat", "id"?}`: manda de novo ao bot uma mensagem do
/// cliente. Responde 202 na hora; o resultado aparece na conversa.
async fn redeliver(
    State(state): State<AppState>,
    Json(body): Json<RedeliverBody>,
) -> Result<(StatusCode, Json<RedeliverDone>), ApiError> {
    let log = log(&state)?;
    let Some(forward) = state.forward.clone() else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "nenhum bot configurado para receber a mensagem",
        ));
    };
    let message = log
        .customer_message(body.chat.trim(), body.id.as_deref())
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "mensagem não encontrada"))?;
    let id = message.id.clone();
    tokio::spawn(async move {
        if !forward.redeliver(&message).await {
            tracing::warn!(id = %message.id, "reenvio: a mensagem não casa mais com nenhuma rota");
        }
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(RedeliverDone {
            status: "redelivering",
            id,
        }),
    ))
}

/// Quem envia por `POST /messages`: o bot, ou o painel quando `origin` é `panel`.
pub(super) fn author_of(origin: Option<&str>) -> Author {
    if origin == Some("panel") {
        Author::Operator
    } else {
        Author::Bot
    }
}

/// Recusa o envio de um bot numa conversa pausada no painel.
pub(super) fn ensure_bot_may_send(
    state: &AppState,
    chat: &str,
    author: Author,
) -> Result<(), ApiError> {
    if author == Author::Bot
        && let Some(log) = &state.conversations
        && crate::application::ports::AttendancePort::is_paused(log.as_ref(), chat)
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "conversa pausada no painel: uma pessoa está atendendo, o bot não envia aqui",
        ));
    }
    Ok(())
}

/// Anota um envio bem-sucedido no atendimento.
pub(super) fn record_sent(
    state: &AppState,
    chat: &str,
    id: &str,
    author: Author,
    text: Option<&str>,
    media: Option<(&str, &Path)>,
) {
    if let Some(log) = &state.conversations {
        let media: Option<MediaEntry> = media.map(|(kind, path)| sent_media(kind, Some(path)));
        log.outgoing(chat, Some(id), author, text, media);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_types_come_from_the_extension() {
        assert_eq!(mime_for(Path::new("a.JPG")), "image/jpeg");
        assert_eq!(mime_for(Path::new("a.opus")), "audio/ogg");
        assert_eq!(mime_for(Path::new("a.pdf")), "application/pdf");
        assert_eq!(mime_for(Path::new("a.exe")), "application/octet-stream");
        assert_eq!(mime_for(Path::new("semext")), "application/octet-stream");
    }

    #[test]
    fn group_names_are_read_again_only_when_needed() {
        let names = GroupNames::default();
        let t0 = Instant::now();
        assert!(names.stale(&["1@g.us"], t0), "nunca leu");
        names.store(
            Some(HashMap::from([(
                "1@g.us".to_string(),
                "Digital".to_string(),
            )])),
            t0,
        );
        assert_eq!(names.name("1@g.us").as_deref(), Some("Digital"));
        assert!(!names.stale(&["1@g.us"], t0 + Duration::from_secs(30)));
        // Grupo novo: espera um minuto entre as tentativas.
        assert!(!names.stale(&["2@g.us"], t0 + Duration::from_secs(30)));
        assert!(names.stale(&["2@g.us"], t0 + GROUPS_RETRY));
        assert!(names.stale(&["1@g.us"], t0 + GROUPS_REFRESH));
        // Falha ao ler (sessão caída) mantém os nomes e espera para tentar de novo.
        names.store(None, t0 + GROUPS_REFRESH);
        assert_eq!(names.name("1@g.us").as_deref(), Some("Digital"));
        assert!(!names.stale(&["2@g.us"], t0 + GROUPS_REFRESH + Duration::from_secs(1)));
    }
}
