//! Modo `http` (`MODE=http`). API local para os agentes: estado da sessão, mensagens recebidas
//! e envio de texto. Exige `API_TOKEN` e escuta só em localhost por padrão (`HTTP_BIND`).
//! Mantém a sessão do WhatsApp ativa, como o modo `worker`.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, Request, State};
use axum::http::{StatusCode, header::AUTHORIZATION, header::CONTENT_TYPE};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::application::error::AppError;
use crate::application::ports::{AttendancePort, ChannelPort, WhatsAppSessionPort};
use crate::application::use_cases::connect_session::ConnectSessionUseCase;
use crate::application::use_cases::edit_message::{
    ActionDone, MessageActionError, MessageActionsUseCase,
};
use crate::application::use_cases::forward_to_webhook::{Audience, ForwardToWebhookUseCase, Route};
use crate::application::use_cases::get_session_status::GetSessionStatusUseCase;
use crate::application::use_cases::instagram_posts::InstagramPostsUseCase;
use crate::application::use_cases::mark_read::{MarkReadUseCase, ReadTracker};
use crate::application::use_cases::receive_messages::ReceiveMessagesUseCase;
use crate::application::use_cases::send_image::{SendImageUseCase, load_image};
use crate::application::use_cases::send_pacer::SendPacer;
use crate::application::use_cases::send_text::SendTextUseCase;
use crate::application::use_cases::send_video::{SendVideoUseCase, load_video};
use crate::domain::channel::ChannelStatus;
use crate::domain::contact::{Contact, Group};
use crate::domain::message::{Content, IncomingMessage, Media, MediaKind, OutgoingButtons};
use crate::domain::session::SessionState;
use crate::infra::activity::ActivityEvent;
use crate::infra::config::{Config, DEFAULT_CONNECTION, GroupProjects, OrcaProject};
use crate::infra::conversations::{Author, ConversationLog};
use crate::infra::instagram::GraphInstagram;
use crate::infra::instagram::accounts as instagram_accounts;
use crate::infra::instagram::media_host::TunnelMediaHost;
use crate::infra::instagram::store::JsonPostStore;
use crate::infra::webhook::HttpWebhook;
use crate::infra::whatsapp::{WhatsAppRustSession, unix_now};

mod approval;
mod connections;
mod conversations;
mod instagram;
mod qr;

use qr::pairing_svg;

/// Quantas mensagens recentes ficam na memória para os agentes lerem.
const INBOX_CAPACITY: usize = 200;
const DEFAULT_LIMIT: usize = 50;

/// Posts do Instagram com a Graph API e o arquivo de posts.
type InstagramPosts = InstagramPostsUseCase<GraphInstagram, JsonPostStore>;

#[derive(Clone)]
struct AppState {
    status: Arc<GetSessionStatusUseCase<WhatsAppRustSession>>,
    send: Arc<SendTextUseCase<WhatsAppRustSession>>,
    send_image: Arc<SendImageUseCase<WhatsAppRustSession>>,
    send_video: Arc<SendVideoUseCase<WhatsAppRustSession>>,
    session: Arc<WhatsAppRustSession>,
    inbox: Arc<Mutex<VecDeque<IncomingMessage>>>,
    pacer: Arc<SendPacer>,
    actions: Arc<MessageActionsUseCase<WhatsAppRustSession>>,
    mark_read: Arc<MarkReadUseCase<WhatsAppRustSession>>,
    /// Marca as recebidas como lidas quando o bot responde na conversa.
    mark_read_on_reply: bool,
    /// Canais ligados, na ordem em que aparecem em `GET /channels`.
    channels: Arc<Vec<Arc<dyn ChannelPort>>>,
    /// Canal do Instagram; `None` quando desligado.
    instagram: Option<Arc<instagram::InstagramHub>>,
    /// Registro do atendimento (painel); `None` com `CONVERSATION_LOG` desligado.
    conversations: Option<Arc<ConversationLog>>,
    /// Repasse ao webhook, para o painel reenviar uma mensagem; `None` sem rotas.
    forward: Option<Arc<ForwardToWebhookUseCase<HttpWebhook>>>,
    /// Esta conexão de WhatsApp e as outras (cada número roda num processo).
    connection: Arc<connections::ConnectionInfo>,
    /// Nomes dos grupos do WhatsApp para os atendimentos, guardados por alguns minutos.
    group_names: Arc<conversations::GroupNames>,
    /// Projetos do Orca liberados por grupo (`GROUP_PROJECTS`).
    group_projects: Arc<GroupProjects>,
    token: Arc<str>,
}

pub async fn bootstrap(config: &Config) -> Result<(), AppError> {
    let token = config
        .api_token
        .clone()
        .ok_or_else(|| AppError::Config("API_TOKEN é obrigatório no modo http".into()))?;

    let mut session = WhatsAppRustSession::new(config.whatsapp_session_db.clone());
    match &config.knowledge_dir {
        Some(dir) => {
            tracing::info!(dir = %dir.display(), "base de conhecimento ligada");
            session = session.with_knowledge(dir.clone());
        }
        None => tracing::info!("base de conhecimento desligada"),
    }
    let conversations = if config.conversation_log {
        tracing::info!("registro de atendimentos ligado (30 dias, só nesta máquina)");
        Some(Arc::new(ConversationLog::open(
            config
                .whatsapp_session_db
                .with_file_name("conversations.jsonl"),
            unix_now,
        )))
    } else {
        tracing::info!("registro de atendimentos desligado");
        None
    };
    if let Some(log) = &conversations {
        session = session.with_conversations(Arc::clone(log));
    }
    let session = Arc::new(session);
    let connect = ConnectSessionUseCase::new(Arc::clone(&session));
    let status = GetSessionStatusUseCase::new(Arc::clone(&session));
    let receive = ReceiveMessagesUseCase::new(Arc::clone(&session));
    let send = SendTextUseCase::new(Arc::clone(&session));
    let send_image = SendImageUseCase::new(Arc::clone(&session));
    let send_video = SendVideoUseCase::new(Arc::clone(&session));
    let tracker = Arc::new(ReadTracker::new());
    let mark_read = MarkReadUseCase::new(Arc::clone(&session), Arc::clone(&tracker));

    // Assina antes de conectar, para não perder mensagens que chegam logo na conexão.
    let incoming = receive.execute();
    let to_webhook = receive.execute();
    // Não espera o pareamento: sem sessão, a API sobe mesmo assim e mostra o QR em /pairing.
    connect.execute().await?;

    let inbox = Arc::new(Mutex::new(VecDeque::with_capacity(INBOX_CAPACITY)));
    let pacer = Arc::new(SendPacer::new(config.send_pacing));
    tracing::info!(
        min_secs = config.send_pacing.min.as_secs(),
        jitter_secs = config.send_pacing.jitter.as_secs(),
        "intervalo entre envios a números diferentes"
    );
    tracing::info!(
        on = config.mark_read_on_reply,
        "marcar como lidas ao responder"
    );
    tokio::spawn(collect(
        incoming,
        Arc::clone(&inbox),
        Arc::clone(&pacer),
        tracker,
    ));

    // Contas do Instagram (e a aprovação geral) antes das rotas: os grupos de cada conta vão ao
    // bot dela.
    let instagram_setup = config.instagram_token_file.as_ref().map(|token_file| {
        let global =
            approval::ApprovalConfig::load(&token_file.with_file_name("instagram-approval.json"));
        let mut accounts = instagram_accounts::load(token_file);
        // Sem grupo próprio, a principal fica com o grupo geral de aprovação (como era antes).
        if accounts[0].groups.is_empty()
            && let Some(chat) = global.as_ref().and_then(|g| g.chat.clone())
        {
            accounts[0].groups.push(chat);
        }
        (token_file.clone(), accounts, global)
    });
    let bot_groups = |url: &str| -> Vec<String> {
        instagram_setup
            .iter()
            .flat_map(|(_, accounts, _)| accounts.iter())
            .filter(|a| a.bot_url.as_deref() == Some(url))
            .flat_map(|a| a.groups.iter().cloned())
            .collect()
    };

    let mut routes = Vec::new();
    let mut route_urls: Vec<String> = Vec::new();
    for route in &config.webhook_routes {
        let mut groups = route.groups.clone();
        groups.extend(bot_groups(&route.url));
        if route.numbers.is_empty() && !route.anyone && groups.is_empty() {
            tracing::warn!("uma rota de webhook não tem números: ela não recebe nenhuma mensagem");
        }
        let audience = if route.anyone {
            Audience::Anyone
        } else {
            Audience::Numbers(route.numbers.clone())
        };
        route_urls.push(route.url.clone());
        routes.push(Route {
            webhook: Arc::new(HttpWebhook::new(
                route.url.clone(),
                config.webhook_token.clone(),
            )),
            audience,
            groups,
        });
    }
    // WEBHOOK_URL é a rota única antiga: continua valendo, depois das rotas.
    if let Some(url) = config.webhook_url.clone() {
        let audience = if config.allow_anyone {
            tracing::warn!("ALLOW_ANYONE=true: qualquer número pode conversar com o bot");
            Audience::Anyone
        } else {
            if config.allowed_numbers.is_empty() {
                tracing::warn!(
                    "WEBHOOK_URL definido sem ALLOWED_NUMBERS: nenhuma mensagem vai ao webhook"
                );
            }
            Audience::Numbers(config.allowed_numbers.clone())
        };
        let groups = bot_groups(&url);
        route_urls.push(url.clone());
        routes.push(Route {
            webhook: Arc::new(HttpWebhook::new(url, config.webhook_token.clone())),
            audience,
            groups,
        });
    }
    // Bot de conta do Instagram que não está nas rotas: ganha uma rota só para os grupos.
    if let Some((_, accounts, _)) = &instagram_setup {
        for account in accounts {
            if let Some(url) = &account.bot_url
                && !route_urls.contains(url)
            {
                route_urls.push(url.clone());
                routes.push(Route {
                    webhook: Arc::new(HttpWebhook::new(url.clone(), config.webhook_token.clone())),
                    audience: Audience::Numbers(Vec::new()),
                    groups: bot_groups(url),
                });
            }
        }
    }
    let forward = if routes.is_empty() {
        None
    } else {
        tracing::info!("{} rota(s) de webhook ativa(s)", routes.len());
        let mut forward = ForwardToWebhookUseCase::new(routes).with_allowed_projects(
            config
                .group_projects
                .iter()
                .map(|(chat, projects)| {
                    (
                        chat.clone(),
                        projects.iter().map(|p| p.name.clone()).collect(),
                    )
                })
                .collect(),
        );
        // A conexão vai no webhook quando há mais de um número. Sozinho, o principal manda o
        // corpo de sempre, sem campos novos.
        if config.connection_id != DEFAULT_CONNECTION || !config.peers.is_empty() {
            forward = forward.with_origin(&config.connection_id, &config.connection_name);
        }
        if let Some(log) = &conversations {
            forward = forward.with_attendance(Arc::clone(log) as Arc<dyn AttendancePort>);
        }
        let forward = Arc::new(forward);
        tokio::spawn(Arc::clone(&forward).run(to_webhook));
        Some(forward)
    };

    let mut channels: Vec<Arc<dyn ChannelPort>> =
        vec![Arc::clone(&session) as Arc<dyn ChannelPort>];
    let instagram = match instagram_setup {
        Some((token_file, accounts, global)) => {
            let tunnels = &config.instagram_media_tunnels;
            let host = if tunnels.is_empty() {
                tracing::info!("fotos locais desligadas: só URLs https:// no Instagram");
                None
            } else {
                let data_dir = token_file.parent().unwrap_or(Path::new("."));
                let host = TunnelMediaHost::start(data_dir, tunnels.clone()).await?;
                let names: Vec<&str> = tunnels.iter().map(|t| t.name()).collect();
                tracing::info!(tunnels = %names.join(","), "fotos locais entregues por link público temporário");
                Some(host)
            };
            let lead = global
                .as_ref()
                .map_or(approval::DEFAULT_LEAD_SECS, |g| g.lead_secs);
            let single = accounts.len() == 1;
            let mut list = Vec::new();
            for account in accounts {
                if let Some(dir) = account.token_file.parent()
                    && let Err(e) = std::fs::create_dir_all(dir)
                {
                    tracing::warn!("pasta da conta {} do Instagram: {e}", account.id);
                }
                let graph = Arc::new(GraphInstagram::new(account.token_file.clone()));
                let store = JsonPostStore::new(account.posts_file());
                let mut posts =
                    InstagramPostsUseCase::new(Arc::clone(&graph), store, Duration::from_secs(5));
                if let Some(host) = &host {
                    posts = posts.with_media_host(Arc::clone(host) as _);
                }
                let targets = approval::targets_for(&account, global.as_ref());
                if targets.is_empty() {
                    tracing::info!(account = %account.id, "aprovação de posts desligada");
                } else {
                    tracing::info!(
                        account = %account.id,
                        conversations = targets.len(),
                        lead_minutes = lead / 60,
                        "aprovação de posts ligada: sem permissão, não publica"
                    );
                    posts = posts.with_approval(
                        Arc::new(
                            approval::WhatsAppApproval::new(
                                Arc::clone(&session),
                                &account,
                                !single,
                                targets,
                            )
                            .with_log(conversations.clone()),
                        ),
                        lead,
                    );
                }
                // Grupos de projeto: fotos e vídeos com "story"/"post"/"reel" viram post, e o que
                // o dono escreve lá vai ao bot.
                for group in &account.groups {
                    session.watch_media_in(group);
                }
                let posts = Arc::new(posts);
                tracing::info!(
                    account = %account.id,
                    token = posts.configured(),
                    "conta do Instagram ligada (publicar e agendar)"
                );
                tokio::spawn(Arc::clone(&posts).run(unix_now));
                if list.is_empty() {
                    channels.push(Arc::clone(&graph) as Arc<dyn ChannelPort>);
                }
                list.push(Arc::new(instagram::IgAccount {
                    config: account,
                    posts,
                    graph,
                }));
            }
            let hub = Arc::new(instagram::InstagramHub { accounts: list });
            tokio::spawn(approval::listen(
                Arc::clone(&session),
                Arc::clone(&hub),
                global,
            ));
            Some(hub)
        }
        None => {
            tracing::info!("canal Instagram desligado");
            None
        }
    };

    let state = AppState {
        status: Arc::new(status),
        send: Arc::new(send),
        send_image: Arc::new(send_image),
        send_video: Arc::new(send_video),
        session: Arc::clone(&session),
        inbox,
        pacer,
        actions: Arc::new(MessageActionsUseCase::new(Arc::clone(&session))),
        mark_read: Arc::new(mark_read),
        mark_read_on_reply: config.mark_read_on_reply,
        channels: Arc::new(channels),
        instagram,
        conversations,
        forward,
        connection: Arc::new(connections::ConnectionInfo::new(
            config.connection_id.clone(),
            config.connection_name.clone(),
            config.peers.clone(),
        )),
        group_names: Arc::default(),
        group_projects: Arc::new(config.group_projects.clone()),
        token: Arc::from(token),
    };
    let listener = tokio::net::TcpListener::bind(config.http_bind)
        .await
        .map_err(|e| {
            AppError::Config(format!(
                "não foi possível ouvir em {}: {e}",
                config.http_bind
            ))
        })?;
    tracing::info!(
        bind = %config.http_bind,
        connection = %config.connection_id,
        others = config.peers.len(),
        "API local pronta"
    );

    axum::serve(listener, router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|e| AppError::Config(format!("servidor HTTP: {e}")))
}

/// Guarda as mensagens recebidas na caixa em memória, descartando as mais antigas, e anota as
/// que ainda não foram lidas.
async fn collect(
    mut incoming: broadcast::Receiver<IncomingMessage>,
    inbox: Arc<Mutex<VecDeque<IncomingMessage>>>,
    pacer: Arc<SendPacer>,
    tracker: Arc<ReadTracker>,
) {
    loop {
        match incoming.recv().await {
            Ok(message) => {
                pacer.remember(&message);
                tracker.remember(&message);
                if let Ok(mut queue) = inbox.lock() {
                    if queue.len() == INBOX_CAPACITY {
                        queue.pop_front();
                    }
                    queue.push_back(message);
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/session", get(session))
        .route("/messages", get(messages).post(send_message))
        .route("/messages/image", post(send_image_message))
        .route("/messages/video", post(send_video_message))
        .route("/messages/buttons", post(send_buttons_message))
        .route("/messages/read", post(read_messages))
        .route("/messages/react", post(react_message))
        .route("/messages/edit", post(edit_message))
        .route("/messages/delete", post(delete_message))
        .route("/contacts", get(contacts))
        .route("/groups", get(groups))
        .route("/groups/permissions", get(group_permissions))
        .route("/activity", get(activity))
        .route("/pairing", get(pairing))
        .route("/channels", get(channels))
        .merge(conversations::routes())
        .merge(instagram::routes())
        .route("/connections", get(connections::list))
        // Primeiro o token (camada de fora), depois o repasse para a conexão pedida.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            connections::route_to_connection,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token));

    Router::new()
        .route("/health", get(|| async { "ok" }))
        .merge(protected)
        .with_state(state)
}

/// Exige `Authorization: Bearer <API_TOKEN>` nas rotas protegidas.
async fn require_token(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let presented = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if presented == Some(&*state.token) {
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

#[derive(Serialize)]
struct SessionBody {
    state: &'static str,
    /// Id da conexão de WhatsApp (`principal` para a de sempre).
    connection: String,
    #[serde(rename = "connectionName", skip_serializing_if = "String::is_empty")]
    connection_name: String,
    /// Número conectado (só dígitos), quando a sessão já sabe.
    #[serde(skip_serializing_if = "Option::is_none")]
    phone: Option<String>,
}

/// QR de pareamento em SVG, enquanto a sessão espera ser pareada. 404 quando não há QR.
async fn pairing(State(state): State<AppState>) -> Result<Response, ApiError> {
    let snapshot = state.status.execute().await?;
    let code = match (snapshot.state, snapshot.pairing_code) {
        (SessionState::AwaitingPairing, Some(code)) => code,
        _ => return Err(ApiError::new(StatusCode::NOT_FOUND, "sem QR de pareamento")),
    };
    let svg =
        pairing_svg(&code).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(([(CONTENT_TYPE, "image/svg+xml")], svg).into_response())
}

/// `GET /channels`: os canais ligados (WhatsApp, Instagram...) e o estado de cada um.
async fn channels(State(state): State<AppState>) -> Json<Vec<ChannelStatus>> {
    let mut list = Vec::with_capacity(state.channels.len());
    for channel in state.channels.iter() {
        list.push(channel.channel_status().await);
    }
    Json(list)
}

async fn session(State(state): State<AppState>) -> Result<Json<SessionBody>, ApiError> {
    let snapshot = state.status.execute().await?;
    let label = match snapshot.state {
        SessionState::Connected => "connected",
        SessionState::AwaitingPairing => "awaiting_pairing",
        SessionState::Disconnected => "disconnected",
    };
    Ok(Json(SessionBody {
        state: label,
        connection: state.connection.id.clone(),
        connection_name: state.connection.name.clone(),
        phone: state.session.own_phone(),
    }))
}

#[derive(Deserialize)]
struct MessagesQuery {
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct ContactsQuery {
    q: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct ActivityQuery {
    since: Option<i64>,
    limit: Option<usize>,
}

/// `GET /activity?since=<unix>&limit=N`: atividade do WhatsApp (tipo, hora e conversa; nunca o
/// conteúdo), do mais antigo ao mais novo. Padrão: últimos 30 dias, até 20 mil eventos.
async fn activity(
    State(state): State<AppState>,
    Query(query): Query<ActivityQuery>,
) -> Json<Vec<ActivityEvent>> {
    let since = query.since.unwrap_or_else(|| unix_now() - 30 * 86_400);
    let limit = query.limit.unwrap_or(20_000).clamp(1, 50_000);
    Json(state.session.activity_since(since, limit))
}

#[derive(Deserialize)]
struct GroupsQuery {
    q: Option<String>,
}

/// `GET /groups?q=nome`: grupos de que este número participa, cujo nome contém `q` (sem `q`: todos).
async fn groups(
    State(state): State<AppState>,
    Query(query): Query<GroupsQuery>,
) -> Result<Json<Vec<Group>>, ApiError> {
    if !state.status.execute().await?.state.can_send() {
        return Err(ApiError::new(StatusCode::CONFLICT, "sessão não conectada"));
    }
    let found = state
        .session
        .search_groups(query.q.as_deref().unwrap_or_default())
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(found))
}

#[derive(Deserialize)]
struct PermissionsQuery {
    chat: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PermissionsBody {
    chat: String,
    /// Nome do grupo no WhatsApp; `null` se a sessão ainda não o informou.
    group_name: Option<String>,
    projects: Vec<OrcaProject>,
}

/// `GET /groups/permissions?chat=<...@g.us>`: projetos do Orca que a equipe deste grupo pode pedir
/// ao bot. Grupo sem configuração: `projects` vazio. É a fonte de verdade para o bot.
async fn group_permissions(
    State(state): State<AppState>,
    Query(query): Query<PermissionsQuery>,
) -> Result<Json<PermissionsBody>, ApiError> {
    let chat = query.chat.trim().to_string();
    if !chat.ends_with("@g.us") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "chat precisa ser um grupo (...@g.us)",
        ));
    }
    Ok(Json(PermissionsBody {
        projects: state.group_projects.get(&chat).cloned().unwrap_or_default(),
        group_name: conversations::group_name(&state, &chat).await,
        chat,
    }))
}

/// Maior número de contatos numa resposta.
const MAX_CONTACTS: usize = 100;

/// `GET /contacts?q=nome&limit=N`: contatos cujo nome (agenda ou push name) contém as palavras.
async fn contacts(
    State(state): State<AppState>,
    Query(query): Query<ContactsQuery>,
) -> Result<Json<Vec<Contact>>, ApiError> {
    let q = query.q.unwrap_or_default();
    if q.trim().chars().count() < 2 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "informe q com pelo menos 2 letras",
        ));
    }
    let limit = query.limit.unwrap_or(20).clamp(1, MAX_CONTACTS);
    let found = state
        .session
        .search_contacts(&q, limit)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(found))
}

#[derive(Deserialize)]
struct SendImageBody {
    chat: String,
    /// Caminho de um arquivo PNG ou JPEG nesta máquina.
    path: String,
    caption: Option<String>,
}

/// `POST /messages/image`: envia uma imagem local, respeitando a pausa entre envios.
async fn send_image_message(
    State(state): State<AppState>,
    Json(body): Json<SendImageBody>,
) -> Result<Json<SentBody>, ApiError> {
    if body.chat.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "chat vazio"));
    }
    conversations::ensure_bot_may_send(&state, &body.chat, Author::Bot)?;
    // Valida antes de entrar na fila, para um erro de arquivo não custar a pausa.
    let image = load_image(Path::new(&body.path), body.caption.clone())
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    if !state.status.execute().await?.state.can_send() {
        return Err(ApiError::new(StatusCode::CONFLICT, "sessão não conectada"));
    }
    state.pacer.wait_turn(&body.chat).await;
    let id = state
        .send_image
        .execute(&body.chat, image)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    conversations::record_sent(
        &state,
        &body.chat,
        &id,
        Author::Bot,
        body.caption.as_deref(),
        Some(("image", Path::new(&body.path))),
    );
    mark_read_after_reply(&state, &body.chat).await;
    Ok(Json(SentBody { status: "sent", id }))
}

#[derive(Deserialize)]
struct ButtonInput {
    id: Option<String>,
    text: String,
}

#[derive(Deserialize)]
struct ButtonsBody {
    chat: String,
    text: String,
    footer: Option<String>,
    buttons: Vec<ButtonInput>,
}

/// `POST /messages/buttons`: texto com 1 a 3 botões de resposta rápida. Experimental: o WhatsApp
/// pode não mostrar os botões em alguns aparelhos, e o clique ainda não chega ao webhook.
async fn send_buttons_message(
    State(state): State<AppState>,
    Json(body): Json<ButtonsBody>,
) -> Result<Json<SentBody>, ApiError> {
    if body.chat.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "chat vazio"));
    }
    conversations::ensure_bot_may_send(&state, &body.chat, Author::Bot)?;
    let buttons: Vec<(Option<String>, String)> =
        body.buttons.into_iter().map(|b| (b.id, b.text)).collect();
    let message = OutgoingButtons::new(&body.text, body.footer.as_deref(), &buttons)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    if !state.status.execute().await?.state.can_send() {
        return Err(ApiError::new(StatusCode::CONFLICT, "sessão não conectada"));
    }
    state.pacer.wait_turn(&body.chat).await;
    let id = state
        .session
        .send_buttons(&body.chat, message)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let labels: Vec<&str> = buttons.iter().map(|(_, text)| text.as_str()).collect();
    let shown = format!("{}\n[ {} ]", body.text, labels.join(" | "));
    conversations::record_sent(&state, &body.chat, &id, Author::Bot, Some(&shown), None);
    mark_read_after_reply(&state, &body.chat).await;
    Ok(Json(SentBody { status: "sent", id }))
}

/// `POST /messages/video`: envia um vídeo MP4 local (até 64 MB), com a mesma pausa da imagem.
async fn send_video_message(
    State(state): State<AppState>,
    Json(body): Json<SendImageBody>,
) -> Result<Json<SentBody>, ApiError> {
    if body.chat.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "chat vazio"));
    }
    conversations::ensure_bot_may_send(&state, &body.chat, Author::Bot)?;
    // Valida antes de entrar na fila, para um erro de arquivo não custar a pausa.
    let video = load_video(Path::new(&body.path), body.caption.clone())
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    if !state.status.execute().await?.state.can_send() {
        return Err(ApiError::new(StatusCode::CONFLICT, "sessão não conectada"));
    }
    state.pacer.wait_turn(&body.chat).await;
    let id = state
        .send_video
        .execute(&body.chat, video)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    conversations::record_sent(
        &state,
        &body.chat,
        &id,
        Author::Bot,
        body.caption.as_deref(),
        Some(("video", Path::new(&body.path))),
    );
    mark_read_after_reply(&state, &body.chat).await;
    Ok(Json(SentBody { status: "sent", id }))
}

#[derive(Serialize)]
struct MessageBody {
    /// Conexão (número) que recebeu a mensagem.
    connection: String,
    chat: String,
    sender: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    media: Option<MediaBody>,
}

#[derive(Serialize)]
struct MediaBody {
    kind: &'static str,
    mime_type: Option<String>,
    caption: Option<String>,
    file_name: Option<String>,
    /// Caminho local do arquivo salvo; `None` se o download falhou.
    path: Option<String>,
}

impl MessageBody {
    fn new(connection: &str, message: &IncomingMessage) -> Self {
        let (text, media) = match &message.content {
            Content::Text(text) => (Some(text.clone()), None),
            Content::Media(media) => (None, Some(MediaBody::from(media))),
        };
        Self {
            connection: connection.to_string(),
            chat: message.chat.clone(),
            sender: message.sender.clone(),
            text,
            media,
        }
    }
}

impl From<&Media> for MediaBody {
    fn from(media: &Media) -> Self {
        Self {
            kind: kind_label(media.kind),
            mime_type: media.mime_type.clone(),
            caption: media.caption.clone(),
            file_name: media.file_name.clone(),
            path: media.path.as_deref().map(path_text),
        }
    }
}

fn kind_label(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image",
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::Voice => "voice",
        MediaKind::Document => "document",
        MediaKind::Sticker => "sticker",
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

async fn messages(
    State(state): State<AppState>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<Vec<MessageBody>>, ApiError> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, INBOX_CAPACITY);
    let queue = state
        .inbox
        .lock()
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "caixa indisponível"))?;
    let skip = queue.len().saturating_sub(limit);
    let body = queue
        .iter()
        .skip(skip)
        .map(|m| MessageBody::new(&state.connection.id, m))
        .collect();
    Ok(Json(body))
}

#[derive(Deserialize)]
struct SendBody {
    chat: String,
    text: String,
    /// `panel`: resposta de uma pessoa pelo painel (passa mesmo com a conversa pausada).
    /// Ausente: o bot.
    origin: Option<String>,
}

#[derive(Serialize)]
struct SentBody {
    status: &'static str,
    /// Id da mensagem enviada, para editar ou apagar depois.
    id: String,
}

async fn send_message(
    State(state): State<AppState>,
    Json(body): Json<SendBody>,
) -> Result<Json<SentBody>, ApiError> {
    if body.text.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "mensagem vazia"));
    }
    let author = conversations::author_of(body.origin.as_deref());
    conversations::ensure_bot_may_send(&state, &body.chat, author)?;
    if !state.status.execute().await?.state.can_send() {
        return Err(ApiError::new(StatusCode::CONFLICT, "sessão não conectada"));
    }
    // Números novos entram na fila do intervalo; quem já escreveu para o bot responde na hora.
    state.pacer.wait_turn(&body.chat).await;
    let id = state
        .send
        .execute(&body.chat, &body.text)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    conversations::record_sent(&state, &body.chat, &id, author, Some(&body.text), None);
    mark_read_after_reply(&state, &body.chat).await;
    Ok(Json(SentBody { status: "sent", id }))
}

/// Erro da API: código HTTP e mensagem em `{"error": ...}`.
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

/// Depois de o bot responder, marca como lidas as mensagens que a conversa mandou antes. Uma
/// falha aqui só vai para o log: a resposta já saiu.
async fn mark_read_after_reply(state: &AppState, chat: &str) {
    if !state.mark_read_on_reply {
        return;
    }
    match state.mark_read.execute(chat, None, None).await {
        Ok(0) => {}
        Ok(count) => tracing::info!(chat, count, "mensagens marcadas como lidas após a resposta"),
        Err(error) => tracing::warn!(chat, "não foi possível marcar como lidas: {error}"),
    }
}

#[derive(Deserialize)]
struct ReactBody {
    chat: String,
    /// Id da mensagem (o `messageId` do webhook).
    id: String,
    /// Emoji da reação; vazio tira a reação.
    emoji: String,
    /// Em grupo, quem mandou a mensagem (JID). Ausente, o bridge procura pela mensagem.
    sender: Option<String>,
    /// `"panel"`: reação de uma pessoa pelo painel (passa mesmo com a conversa pausada).
    origin: Option<String>,
}

#[derive(Serialize)]
struct ReactDone {
    status: &'static str,
}

/// Uma reação é um emoji só (com modificadores e junções), ou vazio para tirar.
fn valid_reaction(emoji: &str) -> bool {
    emoji.is_empty()
        || (emoji.chars().count() <= 12
            && !emoji
                .chars()
                .any(|c| c.is_whitespace() || c.is_ascii_alphanumeric()))
}

/// Quem mandou a mensagem `id` num grupo: o `sender` informado (JID), a caixa de recebidas,
/// o atendimento ou, por último, o telefone informado (`from` do webhook). Fora de grupo, só o
/// JID informado.
fn reaction_sender(state: &AppState, chat: &str, id: &str, sender: Option<&str>) -> Option<String> {
    let given = sender.map(str::trim).filter(|s| !s.is_empty());
    if let Some(jid) = given.filter(|s| s.contains('@')) {
        return Some(jid.to_string());
    }
    if !chat.ends_with("@g.us") {
        return None;
    }
    let from_inbox = state.inbox.lock().ok().and_then(|queue| {
        queue
            .iter()
            .rev()
            .find(|m| m.id == id && m.chat == chat)
            .map(|m| m.sender.clone())
    });
    from_inbox
        .or_else(|| state.conversations.as_ref()?.sender_of(chat, id))
        .or_else(|| {
            let digits: String = given?.chars().filter(char::is_ascii_digit).collect();
            (!digits.is_empty()).then(|| format!("{digits}@s.whatsapp.net"))
        })
}

/// `POST /messages/react` com `{"chat", "id", "emoji", "sender"?}`: reage à mensagem (👀, ⏳,
/// ✅...). Cada número tem uma reação por mensagem: a nova troca a anterior. Emoji vazio tira.
/// Não passa pela pausa entre envios e não vai ao webhook.
async fn react_message(
    State(state): State<AppState>,
    Json(body): Json<ReactBody>,
) -> Result<Json<ReactDone>, ApiError> {
    let chat = body.chat.trim();
    let id = body.id.trim();
    if chat.is_empty() || id.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "chat e id são obrigatórios",
        ));
    }
    if !valid_reaction(&body.emoji) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "emoji precisa ser um emoji só (ou vazio para tirar a reação)",
        ));
    }
    let author = conversations::author_of(body.origin.as_deref());
    conversations::ensure_bot_may_send(&state, chat, author)?;
    if !state.status.execute().await?.state.can_send() {
        return Err(ApiError::new(StatusCode::CONFLICT, "sessão não conectada"));
    }
    let sender = reaction_sender(&state, chat, id, body.sender.as_deref());
    if chat.ends_with("@g.us") && sender.is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "em grupo, informe sender (quem mandou a mensagem): a mensagem não está na caixa do bridge",
        ));
    }
    state
        .session
        .react(chat, id, sender.as_deref(), &body.emoji)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    if let Some(log) = &state.conversations {
        log.reaction(chat, id, &body.emoji);
    }
    Ok(Json(ReactDone { status: "reacted" }))
}

#[derive(Deserialize)]
struct ReadBody {
    chat: String,
    /// Só estas mensagens; ausente marca todas as pendentes da conversa.
    ids: Option<Vec<String>>,
    /// Em grupo, quem mandou os `ids` que o bridge não viu chegar.
    sender: Option<String>,
}

#[derive(Serialize)]
struct ReadDone {
    status: &'static str,
    marked: usize,
}

/// `POST /messages/read`: marca como lidas (tiques azuis) as mensagens de uma conversa sem
/// responder. Não passa pela pausa entre envios.
async fn read_messages(
    State(state): State<AppState>,
    Json(body): Json<ReadBody>,
) -> Result<Json<ReadDone>, ApiError> {
    if body.chat.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "chat vazio"));
    }
    if !state.status.execute().await?.state.can_send() {
        return Err(ApiError::new(StatusCode::CONFLICT, "sessão não conectada"));
    }
    let marked = state
        .mark_read
        .execute(&body.chat, body.ids.as_deref(), body.sender.as_deref())
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(ReadDone {
        status: "read",
        marked,
    }))
}

#[derive(Deserialize)]
struct EditBody {
    chat: String,
    id: String,
    text: String,
}

#[derive(Deserialize)]
struct DeleteBody {
    chat: String,
    id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActionBody {
    status: &'static str,
    /// Id da mensagem editada ou apagada.
    id: String,
    /// Conversa para onde o aviso foi (a do envio original, quando o bridge o conhece).
    chat: String,
    /// `false`: o bridge não achou a mensagem (nem no registro de enviadas nem na base) e não
    /// conferiu a janela. O WhatsApp ignora o pedido se ela já tiver passado.
    window_checked: bool,
}

fn action_body(status: &'static str, done: ActionDone) -> Json<ActionBody> {
    Json(ActionBody {
        status,
        id: done.id,
        chat: done.chat,
        window_checked: done.window_checked,
    })
}

fn action_error(error: MessageActionError) -> ApiError {
    let status = match &error {
        MessageActionError::Invalid(_) | MessageActionError::NotText => StatusCode::BAD_REQUEST,
        MessageActionError::NotConnected => StatusCode::CONFLICT,
        MessageActionError::NotOwn => StatusCode::FORBIDDEN,
        MessageActionError::TooOld { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        MessageActionError::Whatsapp(_) => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, error.to_string())
}

/// `POST /messages/edit`: troca o texto de uma mensagem enviada por este número, até 15 minutos
/// depois do envio.
async fn edit_message(
    State(state): State<AppState>,
    Json(body): Json<EditBody>,
) -> Result<Json<ActionBody>, ApiError> {
    let done = state
        .actions
        .edit(&body.chat, &body.id, &body.text, unix_now())
        .await
        .map_err(action_error)?;
    tracing::info!(id = %done.id, chat = %done.chat, window_checked = done.window_checked, "mensagem editada");
    Ok(action_body("edited", done))
}

/// `POST /messages/delete`: apaga para todos uma mensagem enviada por este número.
async fn delete_message(
    State(state): State<AppState>,
    Json(body): Json<DeleteBody>,
) -> Result<Json<ActionBody>, ApiError> {
    let done = state
        .actions
        .delete(&body.chat, &body.id, unix_now())
        .await
        .map_err(action_error)?;
    tracing::info!(id = %done.id, chat = %done.chat, window_checked = done.window_checked, "mensagem apagada para todos");
    Ok(action_body("deleted", done))
}

#[cfg(test)]
mod tests {
    use super::valid_reaction;

    #[test]
    fn a_reaction_is_one_emoji_or_empty() {
        for ok in ["", "👀", "⏳", "✅", "👍🏽", "👨‍💻", "❤️"] {
            assert!(valid_reaction(ok), "{ok}");
        }
        for bad in ["ok", "👀 ", "✅✅✅✅✅✅✅✅✅✅✅✅✅", "a👀"] {
            assert!(!valid_reaction(bad), "{bad}");
        }
    }
}
