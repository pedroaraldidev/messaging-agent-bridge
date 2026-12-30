//! Rotas do atendimento (`/conversations/...`): as conversas com os bots, a conversa inteira e as
//! ações do painel (pausar o bot, devolver ao bot e reenviar uma mensagem que não chegou).

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::{ApiError, AppState};
use crate::infra::conversations::{
    Author, ConversationEntry, ConversationLog, ConversationSummary, MediaEntry, sent_media,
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
}

fn log(state: &AppState) -> Result<&Arc<ConversationLog>, ApiError> {
    state.conversations.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "registro de atendimentos desligado (CONVERSATION_LOG)",
        )
    })
}

/// `GET /conversations`: conversas com os bots, da mais recente para a mais antiga.
async fn list(State(state): State<AppState>) -> Result<Json<Vec<ConversationSummary>>, ApiError> {
    Ok(Json(log(&state)?.summaries()))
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
        chat,
    }))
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
