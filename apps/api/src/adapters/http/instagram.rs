//! Rotas do canal Instagram. Cada conta tem as suas em `/instagram/{conta}/...` (conta, posts,
//! publicação e pesquisa de hashtags); as rotas sem conta (`/instagram/posts`...) são as da
//! conta principal. `GET /instagram/accounts` lista as contas (filtro `?group=` para as de um
//! grupo do WhatsApp).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::{ApiError, AppState};
use crate::application::use_cases::instagram_posts::{NewPost, PostChanges, PostError};
use crate::domain::instagram::{
    COVER_HEIGHT, COVER_WIDTH, InstagramAccount, MediaItem, Post, PostKind, TrendPost, format_time,
    jpeg_size, parse_time,
};
use crate::infra::instagram::GraphInstagram;
use crate::infra::instagram::accounts::{AccountConfig, clean_hashtags};
use crate::infra::whatsapp::unix_now;

pub(super) fn routes() -> Router<AppState> {
    let mut router = Router::new().route("/instagram/accounts", get(accounts));
    for prefix in ["/instagram", "/instagram/{account}"] {
        router = router
            .route(&format!("{prefix}/account"), get(account))
            .route(&format!("{prefix}/trends"), get(trends))
            .route(&format!("{prefix}/posts"), get(list).post(create))
            .route(
                &format!("{prefix}/posts/{{id}}"),
                get(show).patch(update).delete(cancel),
            )
            .route(&format!("{prefix}/posts/{{id}}/publish"), post(publish_now));
    }
    router
}

type Posts = super::InstagramPosts;

/// Uma conta do Instagram ligada: configuração, posts e a Graph API dela.
pub(super) struct IgAccount {
    pub config: AccountConfig,
    pub posts: Arc<Posts>,
    pub graph: Arc<GraphInstagram>,
}

/// Todas as contas, a principal primeiro (sempre existe).
pub(super) struct InstagramHub {
    pub accounts: Vec<Arc<IgAccount>>,
}

impl InstagramHub {
    pub fn main(&self) -> &Arc<IgAccount> {
        &self.accounts[0]
    }

    pub fn get(&self, id: &str) -> Option<&Arc<IgAccount>> {
        self.accounts.iter().find(|a| a.config.id == id)
    }

    /// Contas de um grupo do WhatsApp, na ordem da configuração.
    pub fn for_group(&self, chat: &str) -> Vec<Arc<IgAccount>> {
        self.accounts
            .iter()
            .filter(|a| a.config.groups.iter().any(|g| g == chat))
            .cloned()
            .collect()
    }

    /// Conta que tem o post (para botões antigos, sem a conta no id).
    pub fn with_post(&self, post_id: &str) -> Option<&Arc<IgAccount>> {
        self.accounts.iter().find(|a| a.posts.get(post_id).is_ok())
    }

    /// Uma conta só: dá para não mostrar o nome nas mensagens.
    pub fn single(&self) -> bool {
        self.accounts.len() == 1
    }
}

/// Parâmetros do caminho (`account`, `id`); vazio nas rotas sem parâmetro.
struct Params(HashMap<String, String>);

impl<S: Send + Sync> FromRequestParts<S> for Params {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let params = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map(|Path(p)| p)
            .unwrap_or_default();
        Ok(Self(params))
    }
}

impl Params {
    fn id(&self) -> String {
        self.0.get("id").cloned().unwrap_or_default()
    }
}

fn hub(state: &AppState) -> Result<&InstagramHub, ApiError> {
    state.instagram.as_deref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "canal Instagram desligado: ligue no painel do plugin",
        )
    })
}

/// A conta do caminho, ou a principal nas rotas sem conta.
fn ig<'a>(state: &'a AppState, params: &Params) -> Result<&'a Arc<IgAccount>, ApiError> {
    let hub = hub(state)?;
    match params.0.get("account") {
        None => Ok(hub.main()),
        Some(id) => hub.get(&id.to_lowercase()).ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!("conta do Instagram desconhecida: {id} (veja GET /instagram/accounts)"),
            )
        }),
    }
}

fn posts<'a>(state: &'a AppState, params: &Params) -> Result<&'a Posts, ApiError> {
    Ok(&ig(state, params)?.posts)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountView {
    #[serde(flatten)]
    config: AccountConfig,
    /// Usuário do Instagram, quando o token responde.
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    main: bool,
    configured: bool,
    /// Tem um bot do Orca ligado aos grupos.
    has_bot: bool,
}

#[derive(Deserialize)]
struct AccountsQuery {
    /// Só as contas deste grupo do WhatsApp (`…@g.us`).
    group: Option<String>,
}

/// `GET /instagram/accounts?group=<id>@g.us`: contas, com nicho, hashtags e grupos.
async fn accounts(
    State(state): State<AppState>,
    Query(query): Query<AccountsQuery>,
) -> Result<Json<Vec<AccountView>>, ApiError> {
    let hub = hub(&state)?;
    let group = query
        .group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty());
    let mut list = Vec::new();
    for (index, account) in hub.accounts.iter().enumerate() {
        if group.is_some_and(|g| !account.config.groups.iter().any(|x| x == g)) {
            continue;
        }
        let configured = account.posts.configured();
        let username = if configured {
            account.posts.account().await.ok().map(|a| a.username)
        } else {
            None
        };
        list.push(AccountView {
            config: account.config.clone(),
            username,
            main: index == 0,
            configured,
            has_bot: account.config.bot_url.is_some(),
        });
    }
    Ok(Json(list))
}

#[derive(Deserialize)]
struct TrendsQuery {
    /// Hashtags separadas por vírgula; ausente usa as da conta.
    hashtags: Option<String>,
    /// Quantos posts devolver no total (padrão 10, até 50).
    limit: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrendsView {
    hashtags: Vec<String>,
    niche: String,
    posts: Vec<TrendPost>,
    /// Hashtags que falharam e o motivo (as outras seguem valendo).
    errors: Vec<TrendError>,
}

#[derive(Serialize)]
struct TrendError {
    hashtag: String,
    error: String,
}

/// `GET /instagram/{conta}/trends?hashtags=a,b&limit=10`: posts em alta nas hashtags do nicho,
/// do mais engajado para o menos.
async fn trends(
    State(state): State<AppState>,
    params: Params,
    Query(query): Query<TrendsQuery>,
) -> Result<Json<TrendsView>, ApiError> {
    let account = ig(&state, &params)?;
    let hashtags = match query.hashtags.as_deref() {
        Some(list) if !list.trim().is_empty() => {
            clean_hashtags(&list.split(',').map(str::to_string).collect::<Vec<_>>())
        }
        _ => account.config.hashtags.clone(),
    };
    if hashtags.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "sem hashtags: passe ?hashtags=a,b ou configure as da conta no painel",
        ));
    }
    let limit = query.limit.unwrap_or(10).clamp(1, 50);
    let mut posts = Vec::new();
    let mut errors = Vec::new();
    for tag in hashtags.iter().take(10) {
        match account.graph.hashtag_top(tag, 25).await {
            Ok(found) => posts.extend(found),
            Err(e) => errors.push(TrendError {
                hashtag: tag.clone(),
                error: e.to_string(),
            }),
        }
    }
    let mut seen = std::collections::HashSet::new();
    posts.retain(|p| seen.insert(p.id.clone()));
    posts.sort_by_key(|p| std::cmp::Reverse(p.score()));
    posts.truncate(limit);
    if posts.is_empty() && !errors.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("pesquisa de hashtags falhou: {}", errors[0].error),
        ));
    }
    Ok(Json(TrendsView {
        hashtags,
        niche: account.config.niche.clone(),
        posts,
        errors,
    }))
}

fn post_error(error: PostError) -> ApiError {
    let status = match &error {
        PostError::Invalid(_) => StatusCode::BAD_REQUEST,
        PostError::NotConfigured | PostError::Conflict(_) => StatusCode::CONFLICT,
        PostError::NotFound => StatusCode::NOT_FOUND,
        PostError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        PostError::Remote(_) => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, error.to_string())
}

/// Post na resposta: os campos do post mais a data em ISO 8601 (UTC).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PostView {
    #[serde(flatten)]
    post: Post,
    scheduled_at_iso: String,
}

fn view(post: Post) -> Json<PostView> {
    Json(PostView {
        scheduled_at_iso: format_time(post.scheduled_at),
        post,
    })
}

/// Mídia: só a URL, ou `{url, video}`.
#[derive(Deserialize)]
#[serde(untagged)]
enum MediaInput {
    Url(String),
    Item { url: String, video: Option<bool> },
}

/// Data: segundos Unix ou ISO 8601 com fuso.
#[derive(Deserialize)]
#[serde(untagged)]
enum TimeInput {
    Unix(i64),
    Text(String),
}

fn time(input: Option<TimeInput>) -> Result<Option<i64>, ApiError> {
    match input {
        None => Ok(None),
        Some(TimeInput::Unix(secs)) => Ok(Some(secs)),
        Some(TimeInput::Text(text)) if text.trim().is_empty() => Ok(None),
        Some(TimeInput::Text(text)) => parse_time(&text).map(Some).ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "scheduledAt inválido: use ISO 8601 com fuso (ex.: 2027-01-05T18:00:00-03:00) ou segundos Unix",
            )
        }),
    }
}

/// Vídeo quando dito; senão reel é vídeo, e o resto olha a extensão da URL.
fn media(kind: PostKind, input: Vec<MediaInput>) -> Vec<MediaItem> {
    input
        .into_iter()
        .map(|item| {
            let (url, video) = match item {
                MediaInput::Url(url) => (url, None),
                MediaInput::Item { url, video } => (url, video),
            };
            let url = url.trim().to_string();
            let video = video.unwrap_or_else(|| kind == PostKind::Reel || looks_like_video(&url));
            MediaItem { url, video }
        })
        .collect()
}

/// Confere os arquivos locais antes de agendar: existem, e foto é JPEG (o Instagram só aceita
/// JPEG). URLs passam direto.
fn checked(media: Vec<MediaItem>) -> Result<Vec<MediaItem>, ApiError> {
    for item in &media {
        let Some(path) = item.local_path().filter(|p| p.is_absolute()) else {
            continue;
        };
        let bad = |message: String| ApiError::new(StatusCode::BAD_REQUEST, message);
        if !path.is_file() {
            return Err(bad(format!("arquivo não encontrado: {}", path.display())));
        }
        if !item.video {
            let mut head = [0u8; 3];
            let jpeg = std::fs::File::open(path)
                .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
                .is_ok()
                && head == [0xFF, 0xD8, 0xFF];
            if !jpeg {
                return Err(bad(format!(
                    "a foto precisa ser JPEG (o Instagram só aceita JPEG): {}",
                    path.display()
                )));
            }
        }
    }
    Ok(media)
}

/// Confere a capa antes de agendar: o arquivo existe e é um JPEG de 1080x1920. Caminho relativo,
/// URL ou outra extensão ficam para a validação do post, com a mensagem dela. Vazio: sem capa.
fn checked_cover(cover: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(cover) = cover.map(|c| c.trim().to_string()) else {
        return Ok(None);
    };
    let path = std::path::Path::new(&cover);
    if cover.is_empty()
        || cover.starts_with("https://")
        || cover.starts_with("http://")
        || !path.is_absolute()
    {
        return Ok(Some(cover));
    }
    let bad = |message: String| ApiError::new(StatusCode::BAD_REQUEST, message);
    if !path.is_file() {
        return Err(bad(format!("capa não encontrada: {}", path.display())));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| bad(format!("não foi possível ler a capa: {}", e.kind())))?;
    match jpeg_size(&bytes) {
        Some((COVER_WIDTH, COVER_HEIGHT)) => Ok(Some(cover)),
        Some((width, height)) => Err(bad(format!(
            "a capa precisa ter {COVER_WIDTH}x{COVER_HEIGHT} pixels (recebi {width}x{height}): {}",
            path.display()
        ))),
        None => Err(bad(format!(
            "a capa precisa ser JPEG de {COVER_WIDTH}x{COVER_HEIGHT}: {}",
            path.display()
        ))),
    }
}

fn looks_like_video(url: &str) -> bool {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    [".mp4", ".mov", ".m4v"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewPostBody {
    #[serde(rename = "type", alias = "kind")]
    kind: PostKind,
    media: Vec<MediaInput>,
    #[serde(default)]
    caption: String,
    /// Ausente: publicar agora.
    scheduled_at: Option<TimeInput>,
    /// `"now"`: manda a prévia para aprovar já, sem esperar a antecedência configurada.
    approval: Option<String>,
    /// Só reel: caminho completo de um JPEG 1080x1920 nesta máquina, a capa do reel.
    cover: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateBody {
    caption: Option<String>,
    media: Option<Vec<MediaInput>>,
    scheduled_at: Option<TimeInput>,
    /// Nova capa do reel; `""` tira a capa.
    cover: Option<String>,
    /// `"now"`: a mudança pede aprovação de novo, e a prévia vai já.
    approval: Option<String>,
}

fn approval_now(value: Option<&str>) -> Result<bool, ApiError> {
    match value.map(str::trim) {
        None | Some("") => Ok(false),
        Some(v) if v.eq_ignore_ascii_case("now") => Ok(true),
        Some(_) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "approval só aceita \"now\" (mandar a prévia para aprovar já)",
        )),
    }
}

/// Manda a prévia já. A falha não desfaz o post: o agendador tenta de novo no horário.
async fn ask_now(posts: &Posts, post: &Post) {
    if let Err(e) = posts.request_approval_now(&post.id, unix_now()).await {
        tracing::warn!(id = %post.id, "prévia para aprovar não saiu agora: {e}");
    }
}

#[derive(Deserialize)]
struct ListQuery {
    /// Só os posts neste estado (`scheduled`, `published`, `failed`...).
    status: Option<String>,
}

/// `GET /instagram/account`: conta ligada ao token e a cota de publicação das últimas 24 h.
async fn account(
    State(state): State<AppState>,
    params: Params,
) -> Result<Json<InstagramAccount>, ApiError> {
    posts(&state, &params)?
        .account()
        .await
        .map(Json)
        .map_err(post_error)
}

/// `GET /instagram/posts?status=scheduled`: posts do mais novo para o mais antigo.
async fn list(
    State(state): State<AppState>,
    params: Params,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<PostView>>, ApiError> {
    let all = posts(&state, &params)?.list();
    let wanted = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let body = all
        .into_iter()
        .filter(|post| wanted.is_none_or(|status| status_label(post) == status))
        .map(|post| view(post).0)
        .collect();
    Ok(Json(body))
}

fn status_label(post: &Post) -> String {
    serde_json::to_value(&post.status)
        .ok()
        .and_then(|v| v["status"].as_str().map(str::to_string))
        .unwrap_or_default()
}

async fn show(State(state): State<AppState>, params: Params) -> Result<Json<PostView>, ApiError> {
    posts(&state, &params)?
        .get(&params.id())
        .map(view)
        .map_err(post_error)
}

/// `POST /instagram/posts`: agenda um post, ou publica já se não houver `scheduledAt`. Responde
/// na hora (201) com o post `scheduled`; a publicação acontece em seguida, em segundo plano.
/// Com `"approval": "now"`, a prévia para aprovar vai já para o grupo da conta.
async fn create(
    State(state): State<AppState>,
    params: Params,
    Json(body): Json<NewPostBody>,
) -> Result<(StatusCode, Json<PostView>), ApiError> {
    let posts = posts(&state, &params)?;
    let now_please = approval_now(body.approval.as_deref())?;
    let new = NewPost {
        kind: body.kind,
        media: checked(media(body.kind, body.media))?,
        caption: body.caption,
        scheduled_at: time(body.scheduled_at)?,
        cover: checked_cover(body.cover)?,
    };
    let post = posts.create(new, unix_now()).map_err(post_error)?;
    tracing::info!(id = %post.id, kind = ?post.kind, at = %format_time(post.scheduled_at), "post do Instagram agendado");
    if now_please {
        ask_now(posts, &post).await;
    }
    let post = posts.get(&post.id).unwrap_or(post);
    Ok((StatusCode::CREATED, view(post)))
}

/// `PATCH /instagram/posts/{id}`: muda legenda, mídia ou data de um post ainda agendado.
async fn update(
    State(state): State<AppState>,
    params: Params,
    Json(body): Json<UpdateBody>,
) -> Result<Json<PostView>, ApiError> {
    let posts = posts(&state, &params)?;
    let id = params.id();
    let now_please = approval_now(body.approval.as_deref())?;
    let kind = posts.get(&id).map_err(post_error)?.kind;
    let changes = PostChanges {
        caption: body.caption,
        media: body.media.map(|m| checked(media(kind, m))).transpose()?,
        scheduled_at: time(body.scheduled_at)?,
        cover: checked_cover(body.cover)?,
    };
    let post = posts.update(&id, changes, unix_now()).map_err(post_error)?;
    if now_please {
        ask_now(posts, &post).await;
    }
    Ok(view(posts.get(&id).unwrap_or(post)))
}

/// `DELETE /instagram/posts/{id}`: cancela um post agendado.
async fn cancel(State(state): State<AppState>, params: Params) -> Result<Json<PostView>, ApiError> {
    let post = posts(&state, &params)?
        .cancel(&params.id())
        .map_err(post_error)?;
    tracing::info!(id = %post.id, "post do Instagram cancelado");
    Ok(view(post))
}

/// `POST /instagram/posts/{id}/publish`: publica já um post agendado, ou tenta de novo um que
/// falhou.
async fn publish_now(
    State(state): State<AppState>,
    params: Params,
) -> Result<Json<PostView>, ApiError> {
    posts(&state, &params)?
        .publish_now(&params.id(), unix_now())
        .map(view)
        .map_err(post_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_guesses_videos_from_kind_and_extension() {
        let items = media(
            PostKind::Carousel,
            vec![
                MediaInput::Url(" https://x/a.jpg ".into()),
                MediaInput::Url("https://x/b.MP4?sig=1".into()),
                MediaInput::Item {
                    url: "https://x/c".into(),
                    video: Some(true),
                },
            ],
        );
        assert_eq!(
            items[0],
            MediaItem {
                url: "https://x/a.jpg".into(),
                video: false
            }
        );
        assert!(items[1].video);
        assert!(items[2].video);
        let reel = media(PostKind::Reel, vec![MediaInput::Url("https://x/v".into())]);
        assert!(reel[0].video);
    }

    #[test]
    fn local_files_must_exist_and_photos_must_be_jpeg() {
        let dir = std::env::temp_dir().join(format!("ig-checked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jpeg = dir.join("a.jpg");
        std::fs::write(&jpeg, b"\xFF\xD8\xFF\xE0resto").unwrap();
        let png = dir.join("b.png");
        std::fs::write(&png, b"\x89PNG").unwrap();
        let item = |path: &std::path::Path, video: bool| MediaItem {
            url: path.to_string_lossy().into_owned(),
            video,
        };

        assert!(checked(vec![item(&jpeg, false), item(&png, true)]).is_ok());
        assert!(
            checked(vec![MediaItem {
                url: "https://x/a.gif".into(),
                video: false
            }])
            .is_ok()
        );
        let error = checked(vec![item(&png, false)]).err().unwrap();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert!(error.message.contains("JPEG"), "{}", error.message);
        let error = checked(vec![item(&dir.join("sumiu.jpg"), false)])
            .err()
            .unwrap();
        assert!(
            error.message.contains("não encontrado"),
            "{}",
            error.message
        );
        // Caminho relativo fica para a validação do post, com a mensagem dela.
        assert!(
            checked(vec![MediaItem {
                url: "a.jpg".into(),
                video: false
            }])
            .is_ok()
        );
    }

    #[test]
    fn cover_must_be_an_existing_1080x1920_jpeg() {
        use crate::domain::instagram::test_jpeg;
        let dir = std::env::temp_dir().join(format!("ig-cover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = |path: &std::path::Path| Some(path.to_string_lossy().into_owned());
        let good = dir.join("capa.jpg");
        std::fs::write(&good, test_jpeg(1080, 1920)).unwrap();
        let wide = dir.join("deitada.jpg");
        std::fs::write(&wide, test_jpeg(1920, 1080)).unwrap();
        let png = dir.join("falsa.jpg");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();

        assert_eq!(checked_cover(None).ok().flatten(), None);
        assert_eq!(checked_cover(text(&good)).ok().flatten(), text(&good));
        // `""` passa: no PATCH, tira a capa.
        assert_eq!(
            checked_cover(Some(" ".into())).ok().flatten(),
            Some(String::new())
        );
        let error = checked_cover(text(&wide)).err().unwrap();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert!(
            error.message.contains("recebi 1920x1080"),
            "{}",
            error.message
        );
        let error = checked_cover(text(&png)).err().unwrap();
        assert!(error.message.contains("JPEG"), "{}", error.message);
        let error = checked_cover(text(&dir.join("sumiu.jpg"))).err().unwrap();
        assert!(
            error.message.contains("não encontrada"),
            "{}",
            error.message
        );
        // Relativo ou URL fica para a validação do post.
        assert!(checked_cover(Some("capa.jpg".into())).is_ok());
    }

    #[test]
    fn times_accept_unix_iso_or_nothing() {
        assert_eq!(time(None).ok().flatten(), None);
        assert_eq!(time(Some(TimeInput::Unix(5))).ok().flatten(), Some(5));
        assert_eq!(time(Some(TimeInput::Text(" ".into()))).ok().flatten(), None);
        assert_eq!(
            time(Some(TimeInput::Text("1970-01-01T00:01:00Z".into())))
                .ok()
                .flatten(),
            Some(60)
        );
        assert!(time(Some(TimeInput::Text("amanhã".into()))).is_err());
    }

    #[tokio::test]
    async fn params_work_with_and_without_the_account() {
        async fn echo(params: Params) -> String {
            format!(
                "{}|{}",
                params.0.get("account").cloned().unwrap_or_default(),
                params.id()
            )
        }
        let app: Router = Router::new()
            .route("/instagram/posts", get(echo))
            .route("/instagram/posts/{id}", get(echo))
            .route("/instagram/{account}/posts/{id}", get(echo));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let get_text = |path: &'static str| {
            let url = format!("http://{addr}{path}");
            tokio::task::spawn_blocking(move || {
                ureq::get(&url)
                    .call()
                    .unwrap()
                    .body_mut()
                    .read_to_string()
                    .unwrap()
            })
        };
        assert_eq!(get_text("/instagram/posts").await.unwrap(), "|");
        assert_eq!(get_text("/instagram/posts/ig1").await.unwrap(), "|ig1");
        assert_eq!(
            get_text("/instagram/loja/posts/ig1").await.unwrap(),
            "loja|ig1"
        );
    }
}
