//! Rotas do canal Instagram (`/instagram/...`): conta, posts agendados e publicação.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::{ApiError, AppState};
use crate::application::use_cases::instagram_posts::{NewPost, PostChanges, PostError};
use crate::domain::instagram::{
    InstagramAccount, MediaItem, Post, PostKind, format_time, parse_time,
};
use crate::infra::whatsapp::unix_now;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/instagram/account", get(account))
        .route("/instagram/posts", get(list).post(create))
        .route(
            "/instagram/posts/{id}",
            get(show).patch(update).delete(cancel),
        )
        .route("/instagram/posts/{id}/publish", post(publish_now))
}

type Posts = super::InstagramPosts;

fn posts(state: &AppState) -> Result<&Posts, ApiError> {
    state.instagram.as_deref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "canal Instagram desligado: ligue no painel do plugin",
        )
    })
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
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateBody {
    caption: Option<String>,
    media: Option<Vec<MediaInput>>,
    scheduled_at: Option<TimeInput>,
}

#[derive(Deserialize)]
struct ListQuery {
    /// Só os posts neste estado (`scheduled`, `published`, `failed`...).
    status: Option<String>,
}

/// `GET /instagram/account`: conta ligada ao token e a cota de publicação das últimas 24 h.
async fn account(State(state): State<AppState>) -> Result<Json<InstagramAccount>, ApiError> {
    posts(&state)?.account().await.map(Json).map_err(post_error)
}

/// `GET /instagram/posts?status=scheduled`: posts do mais novo para o mais antigo.
async fn list(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<PostView>>, ApiError> {
    let all = posts(&state)?.list();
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

async fn show(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PostView>, ApiError> {
    posts(&state)?.get(&id).map(view).map_err(post_error)
}

/// `POST /instagram/posts`: agenda um post, ou publica já se não houver `scheduledAt`. Responde
/// na hora (201) com o post `scheduled`; a publicação acontece em seguida, em segundo plano.
async fn create(
    State(state): State<AppState>,
    Json(body): Json<NewPostBody>,
) -> Result<(StatusCode, Json<PostView>), ApiError> {
    let posts = posts(&state)?;
    let new = NewPost {
        kind: body.kind,
        media: checked(media(body.kind, body.media))?,
        caption: body.caption,
        scheduled_at: time(body.scheduled_at)?,
    };
    let post = posts.create(new, unix_now()).map_err(post_error)?;
    tracing::info!(id = %post.id, kind = ?post.kind, at = %format_time(post.scheduled_at), "post do Instagram agendado");
    Ok((StatusCode::CREATED, view(post)))
}

/// `PATCH /instagram/posts/{id}`: muda legenda, mídia ou data de um post ainda agendado.
async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateBody>,
) -> Result<Json<PostView>, ApiError> {
    let posts = posts(&state)?;
    let kind = posts.get(&id).map_err(post_error)?.kind;
    let changes = PostChanges {
        caption: body.caption,
        media: body.media.map(|m| checked(media(kind, m))).transpose()?,
        scheduled_at: time(body.scheduled_at)?,
    };
    posts
        .update(&id, changes, unix_now())
        .map(view)
        .map_err(post_error)
}

/// `DELETE /instagram/posts/{id}`: cancela um post agendado.
async fn cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PostView>, ApiError> {
    let post = posts(&state)?.cancel(&id).map_err(post_error)?;
    tracing::info!(id = %post.id, "post do Instagram cancelado");
    Ok(view(post))
}

/// `POST /instagram/posts/{id}/publish`: publica já um post agendado, ou tenta de novo um que
/// falhou.
async fn publish_now(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PostView>, ApiError> {
    posts(&state)?
        .publish_now(&id, unix_now())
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
}
