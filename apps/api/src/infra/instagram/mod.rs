//! Canal do Instagram pela API oficial da Meta. Exige conta profissional (Empresa ou Criador).
//!
//! Aceita os dois tipos de token da Meta:
//! - `IGAA...` (login do Instagram): chamadas em `graph.instagram.com`; a conta vem de `/me`.
//! - `EAA...` (login do Facebook ou login unificado): chamadas em `graph.facebook.com`; a conta é
//!   a do Instagram ligada a uma Página do token (`/me/accounts`), ou a de `userId` no arquivo.
//!
//! Os passos de publicar são os mesmos nos dois.
//!
//! O token fica num arquivo que o plugin grava (`INSTAGRAM_TOKEN_FILE`) e é lido a cada chamada:
//! trocar o token no painel vale na hora, sem reiniciar o bridge. O token de longa duração vence
//! em 60 dias; o bridge o renova sozinho a cada 7 dias e grava o novo no mesmo arquivo. O token
//! nunca vai para o log nem para as mensagens de erro.

pub mod accounts;
pub mod media_host;
pub mod store;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::application::error::AppError;
use crate::application::ports::{ChannelPort, InstagramPort};
use crate::domain::channel::{ChannelKind, ChannelState, ChannelStatus, Feature};
use crate::domain::instagram::{
    ContainerRequest, ContainerState, InstagramAccount, Source, TrendPost,
};
use crate::infra::whatsapp::unix_now;

const GRAPH_BASE: &str = "https://graph.instagram.com";
const FACEBOOK_BASE: &str = "https://graph.facebook.com";
/// Versão da Graph API usada nas chamadas.
pub const GRAPH_VERSION: &str = "v24.0";
const TIMEOUT: Duration = Duration::from_secs(60);
/// Envio de vídeo direto para a Meta.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Tentativas de envio do vídeo quando a Meta diz que dá para repetir (ou falha do servidor).
const UPLOAD_ATTEMPTS: u32 = 2;
const UPLOAD_RETRY_DELAY: Duration = Duration::from_secs(5);
/// Renova o token quando a última renovação (ou o salvamento) passou disto.
const REFRESH_AFTER_SECS: i64 = 7 * 86_400;
/// Depois de uma tentativa de renovação, espera isto antes de tentar de novo.
const REFRESH_RETRY_SECS: i64 = 3600;
/// Quanto tempo a conta fica em cache para `GET /channels`.
const ACCOUNT_CACHE_SECS: i64 = 300;

/// Conteúdo do arquivo do token. Um arquivo só com o token (texto puro) também vale.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenFile {
    token: String,
    #[serde(default)]
    saved_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refreshed_at: Option<i64>,
    /// Id da conta do Instagram, para quando o bridge não consegue descobrir sozinho.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_id: Option<String>,
}

/// Token do login do Facebook (`EAA...`), que usa `graph.facebook.com`.
fn is_facebook(token: &str) -> bool {
    token.starts_with("EAA")
}

pub struct GraphInstagram {
    token_file: PathBuf,
    base: String,
    /// Base para tokens do Facebook (`EAA...`).
    facebook_base: String,
    agent: ureq::Agent,
    /// Para enviar vídeos, que podem levar minutos.
    upload_agent: ureq::Agent,
    /// Espera antes de repetir um envio de vídeo que falhou.
    upload_retry_delay: Duration,
    /// Id da conta profissional, descoberto na primeira chamada. Vale para o token atual.
    user_id: Mutex<Option<(String, String)>>,
    account_cache: Mutex<Option<(i64, InstagramAccount)>>,
    last_refresh_try: Mutex<i64>,
    /// Id de cada hashtag já pesquisada (a busca conta no limite semanal da Meta).
    hashtag_ids: Mutex<HashMap<String, String>>,
}

impl GraphInstagram {
    pub fn new(token_file: PathBuf) -> Self {
        let mut graph = Self::with_base(token_file, GRAPH_BASE.into());
        graph.facebook_base = FACEBOOK_BASE.into();
        graph
    }

    /// Outra base da API, a mesma para os dois tipos de token (os testes usam um servidor local).
    pub fn with_base(token_file: PathBuf, base: String) -> Self {
        // Sem redirecionamento: o token vai no cabeçalho e não pode seguir para outro lugar.
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        let upload_agent = ureq::Agent::config_builder()
            .timeout_global(Some(UPLOAD_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self {
            token_file,
            facebook_base: base.clone(),
            base,
            agent,
            upload_agent,
            upload_retry_delay: UPLOAD_RETRY_DELAY,
            user_id: Mutex::new(None),
            account_cache: Mutex::new(None),
            last_refresh_try: Mutex::new(i64::MIN / 2),
            hashtag_ids: Mutex::new(HashMap::new()),
        }
    }

    fn read_token(&self) -> Option<TokenFile> {
        let text = fs::read_to_string(&self.token_file).ok()?;
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        match serde_json::from_str::<TokenFile>(text) {
            Ok(file) if !file.token.trim().is_empty() => Some(file),
            Ok(_) => None,
            Err(_) if !text.contains(char::is_whitespace) && !text.starts_with('{') => {
                Some(TokenFile {
                    token: text.to_string(),
                    saved_at: 0,
                    refreshed_at: None,
                    user_id: None,
                })
            }
            Err(_) => None,
        }
    }

    fn token(&self) -> Result<String, AppError> {
        self.read_token()
            .map(|file| file.token)
            .ok_or_else(|| AppError::Instagram("sem token: salve o token no painel".into()))
    }

    /// Chamada à Graph API com o token no cabeçalho. `path` é relativo à versão.
    async fn call(&self, post: bool, path: &str, body: Option<Value>) -> Result<Value, AppError> {
        let token = self.token()?;
        let base = if is_facebook(&token) {
            &self.facebook_base
        } else {
            &self.base
        };
        let url = format!("{base}/{GRAPH_VERSION}/{path}");
        let agent = self.agent.clone();
        tokio::task::spawn_blocking(move || {
            let bearer = format!("Bearer {token}");
            let result = if post {
                agent
                    .post(&url)
                    .header("Authorization", &bearer)
                    .header("Content-Type", "application/json")
                    .send(body.unwrap_or_else(|| json!({})).to_string())
            } else {
                agent.get(&url).header("Authorization", &bearer).call()
            };
            read_response(result)
        })
        .await
        .map_err(|_| AppError::Instagram("chamada ao Instagram interrompida".into()))?
    }

    /// Chave do cache do id da conta: muda quando o token ou o `userId` do arquivo mudam.
    fn user_key(&self) -> Result<String, AppError> {
        let file = self
            .read_token()
            .ok_or_else(|| AppError::Instagram("sem token: salve o token no painel".into()))?;
        Ok(format!(
            "{}|{}",
            file.token,
            file.user_id.unwrap_or_default()
        ))
    }

    /// Id da conta profissional que publica e o perfil dela (usuário, seguidores, posts).
    async fn profile(&self) -> Result<(String, Value), AppError> {
        let file = self
            .read_token()
            .ok_or_else(|| AppError::Instagram("sem token: salve o token no painel".into()))?;
        let facebook = is_facebook(&file.token);
        let known = file.user_id.filter(|id| !id.trim().is_empty());
        let id = match known {
            Some(id) => Some(id),
            None if facebook => Some(self.page_instagram_id().await?),
            None => None,
        };
        let Some(id) = id else {
            let me = self
                .call(
                    false,
                    "me?fields=user_id,username,account_type,media_count,followers_count",
                    None,
                )
                .await?;
            let id = text_of(&me["user_id"])
                .or_else(|| text_of(&me["id"]))
                .ok_or_else(|| AppError::Instagram("a API não devolveu o id da conta".into()))?;
            return Ok((id, me));
        };
        let fields = if facebook {
            "id,username,followers_count,media_count"
        } else {
            "user_id,username,account_type,media_count,followers_count"
        };
        let profile = self
            .call(false, &format!("{id}?fields={fields}"), None)
            .await?;
        Ok((id, profile))
    }

    /// Com token do Facebook, a conta do Instagram ligada à primeira Página do token que tiver uma.
    async fn page_instagram_id(&self) -> Result<String, AppError> {
        let pages = self
            .call(
                false,
                "me/accounts?fields=name,instagram_business_account&limit=100",
                None,
            )
            .await?;
        pages["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|page| text_of(&page["instagram_business_account"]["id"]))
            .ok_or_else(|| {
                AppError::Instagram(
                    "o token do Facebook não mostra nenhuma conta do Instagram ligada a uma Página: informe o ID da conta do Instagram no painel (aparece no painel da Meta, em Gerar tokens de acesso), ou gere o token com pages_show_list e uma Página ligada à conta".into(),
                )
            })
    }

    /// Id da conta profissional que publica, guardado enquanto o token não mudar.
    async fn user_id(&self) -> Result<String, AppError> {
        let key = self.user_key()?;
        if let Some((for_key, id)) = self.lock_user().as_ref()
            && *for_key == key
        {
            return Ok(id.clone());
        }
        let (id, _) = self.profile().await?;
        *self.lock_user() = Some((key, id.clone()));
        Ok(id)
    }

    /// Envia um vídeo local para o endereço de upload que a Meta devolveu ao criar o contêiner.
    async fn upload(&self, uri: &str, path: &Path) -> Result<(), AppError> {
        // O token vai junto: só para os servidores de upload da Meta (ou a base dos testes).
        let trusted = [
            "https://rupload.facebook.com/",
            "https://rupload.instagram.com/",
        ]
        .iter()
        .any(|host| uri.starts_with(host))
            || (!self.base.starts_with("https://") && uri.starts_with(&self.base));
        if !trusted {
            return Err(AppError::Instagram(
                "a API não devolveu um endereço de upload da Meta".into(),
            ));
        }
        let token = self.token()?;
        let mut attempt = 0;
        let answer = loop {
            attempt += 1;
            let file = fs::File::open(path).map_err(|e| {
                AppError::Instagram(format!(
                    "não foi possível abrir {}: {}",
                    path.display(),
                    e.kind()
                ))
            })?;
            let size = file.metadata().map(|m| m.len()).map_err(|_| {
                AppError::Instagram(format!("não foi possível ler {}", path.display()))
            })?;
            let agent = self.upload_agent.clone();
            let uri = uri.to_string();
            let token = token.clone();
            let (status, json, text) = tokio::task::spawn_blocking(move || {
                read_raw(
                    agent
                        .post(&uri)
                        .header("Authorization", format!("OAuth {token}"))
                        .header("offset", "0")
                        .header("file_size", size.to_string())
                        .send(file),
                )
            })
            .await
            .map_err(|_| AppError::Instagram("envio do vídeo interrompido".into()))??;
            if (200..300).contains(&status) && json.get("error").is_none() {
                break json;
            }
            let error = graph_error(status, &json, &text);
            if attempt < UPLOAD_ATTEMPTS && retriable_upload(status, &json) {
                tracing::warn!(%error, "envio do vídeo falhou; tentando de novo");
                tokio::time::sleep(self.upload_retry_delay).await;
                continue;
            }
            return Err(match error {
                AppError::Instagram(msg) => {
                    AppError::Instagram(format!("envio do vídeo para a Meta falhou: {msg}"))
                }
                other => other,
            });
        };
        if answer["success"].as_bool() == Some(false) {
            let message = answer["message"].as_str().unwrap_or("sem detalhe");
            return Err(AppError::Instagram(format!(
                "a Meta recusou o vídeo: {message}"
            )));
        }
        tracing::info!(attempt, "vídeo enviado direto para a Meta");
        Ok(())
    }

    /// Junta ao erro o estado do contêiner na Meta (`status_code` e `status`), quando der para ler.
    async fn with_container_status(&self, id: &str, error: AppError) -> AppError {
        let AppError::Instagram(message) = error else {
            return error;
        };
        let state = self
            .call(false, &format!("{id}?fields=status_code,status"), None)
            .await
            .ok()
            .and_then(|state| {
                let code = state["status_code"].as_str().filter(|c| !c.is_empty())?;
                Some(match state["status"].as_str().filter(|s| !s.is_empty()) {
                    Some(status) => format!("{code}: {status}"),
                    None => code.to_string(),
                })
            });
        match state {
            Some(state) => AppError::Instagram(format!("{message}; contêiner {id}: {state}")),
            None => AppError::Instagram(format!("{message}; contêiner {id}")),
        }
    }

    /// Posts em alta de uma hashtag (`top_media`), até `limit`. Só com token do Facebook
    /// (`EAA…`), e o app precisa do recurso "Instagram Public Content Access". A Meta permite
    /// 30 hashtags diferentes por conta a cada 7 dias; o id de cada uma fica guardado.
    pub async fn hashtag_top(&self, tag: &str, limit: usize) -> Result<Vec<TrendPost>, AppError> {
        if !is_facebook(&self.token()?) {
            return Err(AppError::Instagram(
                "pesquisa de hashtags só funciona com token do Facebook (EAA…)".into(),
            ));
        }
        let user = self.user_id().await?;
        let cached = self.lock_hashtags().get(tag).cloned();
        let hashtag_id = match cached {
            Some(id) => id,
            None => {
                let found = self
                    .call(
                        false,
                        &format!("ig_hashtag_search?user_id={user}&q={}", encode(tag)),
                        None,
                    )
                    .await?;
                let id = found["data"]
                    .as_array()
                    .and_then(|list| list.first())
                    .and_then(|item| text_of(&item["id"]))
                    .ok_or_else(|| AppError::Instagram(format!("hashtag #{tag} não encontrada")))?;
                self.lock_hashtags().insert(tag.to_string(), id.clone());
                id
            }
        };
        let fields = "id,caption,media_type,permalink,like_count,comments_count,timestamp";
        let page = self
            .call(
                false,
                &format!(
                    "{hashtag_id}/top_media?user_id={user}&fields={fields}&limit={}",
                    limit.clamp(1, 50)
                ),
                None,
            )
            .await?;
        Ok(page["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                Some(TrendPost {
                    hashtag: tag.to_string(),
                    id: text_of(&item["id"])?,
                    caption: item["caption"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(500)
                        .collect(),
                    media_type: text_of(&item["media_type"]),
                    permalink: text_of(&item["permalink"]),
                    likes: item["like_count"].as_u64().unwrap_or(0),
                    comments: item["comments_count"].as_u64().unwrap_or(0),
                    timestamp: text_of(&item["timestamp"]),
                })
            })
            .collect())
    }

    fn lock_hashtags(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.hashtag_ids.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_user(&self) -> std::sync::MutexGuard<'_, Option<(String, String)>> {
        self.user_id.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn container_body(request: &ContainerRequest) -> Value {
        match request {
            ContainerRequest::Image {
                url,
                caption,
                carousel_item,
            } => {
                let mut body = json!({ "image_url": url });
                if *carousel_item {
                    body["is_carousel_item"] = json!(true);
                }
                with_caption(body, caption)
            }
            ContainerRequest::CarouselVideo { source } => with_video(
                json!({ "media_type": "VIDEO", "is_carousel_item": true }),
                source,
            ),
            ContainerRequest::Reel {
                source,
                caption,
                cover_url,
            } => {
                let mut body = with_video(json!({ "media_type": "REELS" }), source);
                if let Some(cover) = cover_url {
                    body["cover_url"] = json!(cover);
                }
                with_caption(body, caption)
            }
            ContainerRequest::Story { source, video } => {
                let body = json!({ "media_type": "STORIES" });
                match (video, source) {
                    (true, _) => with_video(body, source),
                    (false, Source::Url(url)) => with_field(body, "image_url", url),
                    (false, Source::File(path)) => {
                        with_field(body, "image_url", &path.display().to_string())
                    }
                }
            }
            ContainerRequest::Carousel { children, caption } => with_caption(
                json!({ "media_type": "CAROUSEL", "children": children.join(",") }),
                caption,
            ),
        }
    }
}

/// Vídeo por URL, ou envio do arquivo direto à Meta (`upload_type=resumable`).
fn with_video(body: Value, source: &Source) -> Value {
    match source {
        Source::Url(url) => with_field(body, "video_url", url),
        Source::File(_) => with_field(body, "upload_type", "resumable"),
    }
}

fn with_field(mut body: Value, field: &str, value: &str) -> Value {
    body[field] = json!(value);
    body
}

/// Arquivo a enviar depois de criar o contêiner (vídeo local).
fn upload_file(request: &ContainerRequest) -> Option<&PathBuf> {
    match request {
        ContainerRequest::CarouselVideo {
            source: Source::File(path),
        }
        | ContainerRequest::Reel {
            source: Source::File(path),
            ..
        }
        | ContainerRequest::Story {
            source: Source::File(path),
            video: true,
        } => Some(path),
        _ => None,
    }
}

fn with_caption(mut body: Value, caption: &Option<String>) -> Value {
    if let Some(caption) = caption {
        body["caption"] = json!(caption);
    }
    body
}

/// Codifica um valor para a query da URL (tudo que não é letra ou número ASCII vira `%XX`).
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'_' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Texto de um campo que pode vir como texto ou número.
fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Lê a resposta da Graph API. O erro nunca traz a URL nem o token.
fn read_response(
    result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<Value, AppError> {
    let (status, json, text) = read_raw(result)?;
    if (200..300).contains(&status) && json.get("error").is_none() {
        return Ok(json);
    }
    Err(graph_error(status, &json, &text))
}

/// Status, JSON (ou `Null`) e texto de uma resposta. O erro nunca traz a URL nem o token.
fn read_raw(
    result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<(u16, Value, String), AppError> {
    let mut response =
        result.map_err(|_| AppError::Instagram("a API do Instagram não respondeu".into()))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|_| AppError::Instagram("resposta ilegível da API do Instagram".into()))?;
    let json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok((status, json, text))
}

/// Erro da Meta com o motivo que ela deu. A Graph API usa `{"error": {...}}`; o servidor de
/// upload de vídeo (`rupload`) usa `{"debug_info": {"type", "message"}}` ou `{"message"}`.
/// Sem nenhum desses campos, mostra um trecho do corpo da resposta.
fn graph_error(status: u16, json: &Value, body: &str) -> AppError {
    let error = &json["error"];
    let code = error["code"].as_i64();
    if code == Some(190) || status == 401 {
        return AppError::Instagram(
            "token do Instagram inválido ou vencido: gere outro e salve no painel".into(),
        );
    }
    let debug = &json["debug_info"];
    let mut parts: Vec<String> = Vec::new();
    let mut add = |value: &Value| {
        if let Some(text) = value.as_str().map(str::trim).filter(|t| !t.is_empty())
            && !parts.iter().any(|p| p == text)
        {
            parts.push(text.to_string());
        }
    };
    add(&error["error_user_title"]);
    add(&error["error_user_msg"]);
    add(&error["message"]);
    add(&debug["message"]);
    add(&json["message"]);
    let kind = debug["type"].as_str().filter(|t| !t.is_empty());
    let mut message = if parts.is_empty() {
        match snippet(body) {
            Some(raw) => format!("a Meta não explicou o erro; resposta: {raw}"),
            None => "a Meta não explicou o erro (resposta vazia)".to_string(),
        }
    } else {
        parts.join(" — ")
    };
    if let Some(kind) = kind {
        message = format!("{message} [{kind}]");
    }
    let mut detail = vec![format!("HTTP {status}")];
    if let Some(code) = code {
        detail.push(format!("código {code}"));
    }
    if let Some(sub) = error["error_subcode"].as_i64() {
        detail.push(format!("subcódigo {sub}"));
    }
    AppError::Instagram(format!("{message} ({})", detail.join(", ")))
}

/// Trecho curto do corpo de uma resposta de erro, sem nada que pareça um token.
fn snippet(body: &str) -> Option<String> {
    let clean: Vec<String> = body
        .split_whitespace()
        .map(|word| {
            let long_run = word
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|run| run.len() >= 40);
            if long_run {
                "[omitido]".to_string()
            } else {
                word.to_string()
            }
        })
        .collect();
    let text = clean.join(" ");
    if text.is_empty() {
        return None;
    }
    Some(if text.chars().count() > 200 {
        format!("{}…", text.chars().take(200).collect::<String>())
    } else {
        text
    })
}

/// Se vale tentar o envio do vídeo de novo: falha do servidor ou a Meta disse que pode.
fn retriable_upload(status: u16, json: &Value) -> bool {
    status >= 500 || json["debug_info"]["retriable"].as_bool() == Some(true)
}

#[async_trait]
impl InstagramPort for GraphInstagram {
    fn configured(&self) -> bool {
        self.read_token().is_some()
    }

    async fn account(&self) -> Result<InstagramAccount, AppError> {
        let now = unix_now();
        if let Some((at, account)) = self
            .account_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            && now - at < ACCOUNT_CACHE_SECS
        {
            return Ok(account.clone());
        }
        let (user_id, me) = self.profile().await?;
        *self.lock_user() = Some((self.user_key()?, user_id.clone()));
        // A cota é um extra: sem ela, a conta aparece do mesmo jeito.
        let quota = self
            .call(
                false,
                &format!("{user_id}/content_publishing_limit?fields=quota_usage,config"),
                None,
            )
            .await
            .ok();
        let quota = quota.as_ref().map(|q| &q["data"][0]);
        let account = InstagramAccount {
            user_id,
            username: me["username"].as_str().unwrap_or_default().to_string(),
            account_type: me["account_type"].as_str().map(str::to_string),
            media_count: me["media_count"].as_u64(),
            followers: me["followers_count"].as_u64(),
            quota_used: quota.and_then(|q| q["quota_usage"].as_u64()),
            quota_total: quota.and_then(|q| q["config"]["quota_total"].as_u64()),
        };
        *self.account_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((now, account.clone()));
        Ok(account)
    }

    async fn create_container(&self, request: &ContainerRequest) -> Result<String, AppError> {
        let user = self.user_id().await?;
        let created = self
            .call(
                true,
                &format!("{user}/media"),
                Some(Self::container_body(request)),
            )
            .await?;
        let id = text_of(&created["id"])
            .ok_or_else(|| AppError::Instagram("a API não devolveu o id do contêiner".into()))?;
        if let Some(path) = upload_file(request) {
            let uri = created["uri"].as_str().unwrap_or_default().to_string();
            if let Err(error) = self.upload(&uri, path).await {
                return Err(self.with_container_status(&id, error).await);
            }
        }
        Ok(id)
    }

    async fn container_state(&self, id: &str) -> Result<ContainerState, AppError> {
        let state = self
            .call(false, &format!("{id}?fields=status_code,status"), None)
            .await?;
        Ok(match state["status_code"].as_str().unwrap_or_default() {
            "FINISHED" => ContainerState::Finished,
            "PUBLISHED" => ContainerState::Published,
            "EXPIRED" => ContainerState::Expired,
            "ERROR" => ContainerState::Error(
                state["status"]
                    .as_str()
                    .unwrap_or("a Meta não explicou o erro")
                    .to_string(),
            ),
            _ => ContainerState::InProgress,
        })
    }

    async fn publish(&self, container_id: &str) -> Result<String, AppError> {
        let user = self.user_id().await?;
        let published = match self
            .call(
                true,
                &format!("{user}/media_publish"),
                Some(json!({ "creation_id": container_id })),
            )
            .await
        {
            Ok(published) => published,
            Err(error) => return Err(self.with_container_status(container_id, error).await),
        };
        text_of(&published["id"])
            .ok_or_else(|| AppError::Instagram("a API não devolveu o id do post".into()))
    }

    async fn permalink(&self, media_id: &str) -> Result<Option<String>, AppError> {
        let media = self
            .call(false, &format!("{media_id}?fields=permalink"), None)
            .await?;
        Ok(media["permalink"].as_str().map(str::to_string))
    }

    async fn refresh_token(&self, now: i64) -> Result<(), AppError> {
        let Some(file) = self.read_token() else {
            return Ok(());
        };
        // O token do Facebook só é trocado com a chave secreta do app, que o bridge não tem:
        // quando vencer, gere outro no painel da Meta.
        if is_facebook(&file.token) {
            return Ok(());
        }
        let last = file.refreshed_at.unwrap_or(file.saved_at);
        if now - last < REFRESH_AFTER_SECS {
            return Ok(());
        }
        {
            let mut tried = self
                .last_refresh_try
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if now - *tried < REFRESH_RETRY_SECS {
                return Ok(());
            }
            *tried = now;
        }
        // Este endpoint só aceita o token na URL; ela não vai para o log.
        let url = format!(
            "{}/refresh_access_token?grant_type=ig_refresh_token&access_token={}",
            self.base, file.token
        );
        let agent = self.agent.clone();
        let renewed = tokio::task::spawn_blocking(move || read_response(agent.get(&url).call()))
            .await
            .map_err(|_| AppError::Instagram("renovação do token interrompida".into()))??;
        let token = renewed["access_token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| AppError::Instagram("a renovação não devolveu um token".into()))?;
        let next = TokenFile {
            token: token.to_string(),
            saved_at: file.saved_at,
            refreshed_at: Some(now),
            user_id: file.user_id,
        };
        // Grava por cima, no mesmo arquivo: mantém a permissão só do usuário que o plugin deu.
        let text = serde_json::to_string(&next)
            .map_err(|_| AppError::Instagram("token renovado ilegível".into()))?;
        fs::write(&self.token_file, text).map_err(|e| {
            AppError::Instagram(format!(
                "não foi possível gravar o token renovado: {}",
                e.kind()
            ))
        })?;
        tracing::info!("token do Instagram renovado");
        Ok(())
    }
}

#[async_trait]
impl ChannelPort for GraphInstagram {
    async fn channel_status(&self) -> ChannelStatus {
        let mut status = ChannelStatus {
            id: "instagram",
            kind: ChannelKind::Instagram,
            state: ChannelState::NotConfigured,
            features: vec![Feature::Publish],
            account: None,
            detail: None,
        };
        if !self.configured() {
            status.detail = Some("salve o token da conta no painel".into());
            return status;
        }
        match self.account().await {
            Ok(account) => {
                status.state = ChannelState::Connected;
                status.account = Some(format!("@{}", account.username));
            }
            Err(error) => {
                status.state = ChannelState::Disconnected;
                status.detail = Some(error.to_string());
            }
        }
        status
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};

    use super::*;

    /// Corpos recebidos pelo servidor falso.
    type Seen = Arc<Mutex<Vec<Value>>>;

    fn authorized(headers: &HeaderMap) -> bool {
        headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer T1")
    }

    fn denied() -> (StatusCode, Json<Value>) {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": "Invalid OAuth access token", "code": 190}})),
        )
    }

    async fn fake_graph() -> (String, Seen) {
        let seen: Seen = Arc::default();
        let app = Router::new()
            .route(
                "/v24.0/me",
                get(|headers: HeaderMap| async move {
                    if !authorized(&headers) {
                        return denied();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "user_id": 1784, "username": "loja", "account_type": "BUSINESS",
                            "media_count": 3, "followers_count": 10
                        })),
                    )
                }),
            )
            .route(
                "/v24.0/me/accounts",
                get(|headers: HeaderMap| async move {
                    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
                    Json(if auth == Some("Bearer EAA1") {
                        json!({"data": [{"id": "P1", "name": "Sem IG"}, {"id": "P2", "instagram_business_account": {"id": "1784"}}]})
                    } else {
                        json!({"data": [{"id": "P1", "name": "Sem IG"}]})
                    })
                }),
            )
            .route(
                "/v24.0/1784/content_publishing_limit",
                get(|| async { Json(json!({"data": [{"quota_usage": 2, "config": {"quota_total": 100}}]})) }),
            )
            .route(
                "/v24.0/1784/media",
                post(|State(seen): State<Seen>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    let bad = body["image_url"].as_str().is_some_and(|u| u.contains("bad"));
                    let resumable = body["upload_type"] == "resumable";
                    let elsewhere = body["caption"] == "fora";
                    seen.lock().unwrap().push(body);
                    if bad {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error": {"message": "x", "error_user_msg": "Formato de mídia não suportado", "code": 9004}})),
                        );
                    }
                    if resumable {
                        let host = headers.get("host").and_then(|h| h.to_str().ok()).unwrap_or_default();
                        let uri = if elsewhere {
                            "https://outro.example/upload/C9".to_string()
                        } else {
                            format!("http://{host}/rupload/C9")
                        };
                        return (StatusCode::OK, Json(json!({"id": "C9", "uri": uri})));
                    }
                    (StatusCode::OK, Json(json!({"id": "C9"})))
                }),
            )
            .route(
                "/rupload/{id}",
                post(|State(seen): State<Seen>, headers: HeaderMap, body: axum::body::Bytes| async move {
                    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                    let tries = {
                        let mut seen = seen.lock().unwrap();
                        seen.push(json!({
                            "auth": header("authorization"),
                            "offset": header("offset"),
                            "file_size": header("file_size"),
                            "bytes": body.len(),
                        }));
                        seen.iter().filter(|b| b["bytes"] == body.len()).count()
                    };
                    match &body[..] {
                        b"boom" => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"debug_info": {"retriable": false, "type": "ProcessingFailedError", "message": "Request processing failed"}})),
                        ),
                        b"flaky" if tries == 1 => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"debug_info": {"retriable": true, "type": "TransientError", "message": "try again"}})),
                        ),
                        _ => (
                            StatusCode::OK,
                            Json(json!({"success": body.len() > 3, "message": "vídeo curto demais"})),
                        ),
                    }
                }),
            )
            .route(
                "/v24.0/1784/media_publish",
                post(|State(seen): State<Seen>, Json(body): Json<Value>| async move {
                    seen.lock().unwrap().push(body);
                    Json(json!({"id": "M1"}))
                }),
            )
            .route(
                "/v24.0/{id}",
                get(|Path(id): Path<String>| async move {
                    Json(match id.as_str() {
                        "M1" => json!({"permalink": "https://www.instagram.com/p/abc/"}),
                        "1784" => json!({"id": "1784", "username": "loja_fb", "followers_count": 5, "media_count": 2}),
                        "E1" => json!({"status_code": "ERROR", "status": "Error: vídeo curto"}),
                        "X1" => json!({"status_code": "EXPIRED"}),
                        "P1" => json!({"status_code": "PUBLISHED"}),
                        "I1" => json!({"status_code": "IN_PROGRESS"}),
                        _ => json!({"status_code": "FINISHED"}),
                    })
                }),
            )
            .route(
                "/v24.0/ig_hashtag_search",
                get(|State(seen): State<Seen>, Query(q): Query<HashMap<String, String>>| async move {
                    seen.lock().unwrap().push(json!({"search": q.get("q"), "user": q.get("user_id")}));
                    Json(if q.get("q").map(String::as_str) == Some("promoção") {
                        json!({"data": [{"id": "H1"}]})
                    } else {
                        json!({"data": []})
                    })
                }),
            )
            .route(
                "/v24.0/H1/top_media",
                get(|| async {
                    Json(json!({"data": [
                        {"id": "A", "caption": "dica boa", "media_type": "IMAGE", "permalink": "https://ig/A", "like_count": 120, "comments_count": 4, "timestamp": "2026-12-29T10:00:00+0000"},
                        {"id": "B", "media_type": "VIDEO"}
                    ]}))
                }),
            )
            .route(
                "/refresh_access_token",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    if q.get("access_token").map(String::as_str) == Some("T1") {
                        (StatusCode::OK, Json(json!({"access_token": "T2", "expires_in": 5_184_000})))
                    } else {
                        denied()
                    }
                }),
            )
            .with_state(Arc::clone(&seen));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), seen)
    }

    fn token_path(name: &str, content: Option<&str>) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ig-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("instagram-token.json");
        if let Some(content) = content {
            fs::write(&path, content).unwrap();
        }
        path
    }

    #[tokio::test]
    async fn reads_the_account_with_quota() {
        let (base, _) = fake_graph().await;
        let ig = GraphInstagram::with_base(
            token_path("account", Some(r#"{"token":"T1","savedAt":1}"#)),
            base,
        );
        assert!(ig.configured());
        let account = ig.account().await.unwrap();
        assert_eq!(account.user_id, "1784");
        assert_eq!(account.username, "loja");
        assert_eq!(account.followers, Some(10));
        assert_eq!(account.quota_used, Some(2));
        assert_eq!(account.quota_total, Some(100));
        // Segunda vez vem do cache.
        assert_eq!(ig.account().await.unwrap(), account);
        let status = ig.channel_status().await;
        assert_eq!(status.state, ChannelState::Connected);
        assert_eq!(status.account.as_deref(), Some("@loja"));
    }

    #[tokio::test]
    async fn publishes_through_containers() {
        let (base, seen) = fake_graph().await;
        // Token em texto puro também vale.
        let ig = GraphInstagram::with_base(token_path("publish", Some("T1\n")), base);
        let id = ig
            .create_container(&ContainerRequest::Image {
                url: "https://x/a.jpg".into(),
                caption: Some("oi".into()),
                carousel_item: false,
            })
            .await
            .unwrap();
        assert_eq!(id, "C9");
        assert_eq!(
            ig.container_state("C9").await.unwrap(),
            ContainerState::Finished
        );
        assert_eq!(ig.publish("C9").await.unwrap(), "M1");
        assert_eq!(
            ig.permalink("M1").await.unwrap().as_deref(),
            Some("https://www.instagram.com/p/abc/")
        );
        let bodies = seen.lock().unwrap();
        assert_eq!(
            bodies[0],
            json!({"image_url": "https://x/a.jpg", "caption": "oi"})
        );
        assert_eq!(bodies[1], json!({"creation_id": "C9"}));
    }

    #[tokio::test]
    async fn maps_container_states_and_errors() {
        let (base, _) = fake_graph().await;
        let ig = GraphInstagram::with_base(token_path("states", Some("T1")), base);
        assert_eq!(
            ig.container_state("E1").await.unwrap(),
            ContainerState::Error("Error: vídeo curto".into())
        );
        assert_eq!(
            ig.container_state("X1").await.unwrap(),
            ContainerState::Expired
        );
        assert_eq!(
            ig.container_state("P1").await.unwrap(),
            ContainerState::Published
        );
        assert_eq!(
            ig.container_state("I1").await.unwrap(),
            ContainerState::InProgress
        );
        let error = ig
            .create_container(&ContainerRequest::Image {
                url: "https://x/bad.gif".into(),
                caption: None,
                carousel_item: true,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("Formato de mídia não suportado"), "{error}");
        assert!(error.contains("9004"), "{error}");
    }

    #[tokio::test]
    async fn bad_or_missing_token_gives_clear_errors_without_leaking_it() {
        let (base, _) = fake_graph().await;
        let ig = GraphInstagram::with_base(token_path("bad", Some("SEGREDO")), base.clone());
        let error = ig.account().await.unwrap_err().to_string();
        assert!(error.contains("token do Instagram inválido"), "{error}");
        assert!(!error.contains("SEGREDO"));
        let status = ig.channel_status().await;
        assert_eq!(status.state, ChannelState::Disconnected);

        let missing = GraphInstagram::with_base(token_path("missing", None), base.clone());
        assert!(!missing.configured());
        assert!(missing.publish("C9").await.is_err());
        assert_eq!(
            missing.channel_status().await.state,
            ChannelState::NotConfigured
        );
        assert!(missing.refresh_token(i64::MAX / 2).await.is_ok());

        for content in ["", "{\"token\":\"\"}", "{ quebrado", "dois tokens"] {
            let ig = GraphInstagram::with_base(token_path("empty", Some(content)), base.clone());
            assert!(!ig.configured(), "{content}");
        }

        let offline = GraphInstagram::with_base(
            token_path("offline", Some("T1")),
            "http://127.0.0.1:9".into(),
        );
        assert!(
            offline
                .account()
                .await
                .unwrap_err()
                .to_string()
                .contains("não respondeu")
        );
    }

    #[tokio::test]
    async fn refreshes_the_token_weekly_and_keeps_it_in_the_file() {
        let (base, _) = fake_graph().await;
        let path = token_path("refresh", Some(r#"{"token":"T1","savedAt":1000}"#));
        let ig = GraphInstagram::with_base(path.clone(), base);
        // Antes de 7 dias, nada muda.
        ig.refresh_token(1000 + 86_400).await.unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("\"T1\""));

        let now = 1000 + REFRESH_AFTER_SECS + 1;
        ig.refresh_token(now).await.unwrap();
        let saved: TokenFile = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.token, "T2");
        assert_eq!(saved.saved_at, 1000);
        assert_eq!(saved.refreshed_at, Some(now));

        // O T2 é recusado pelo servidor falso: a falha aparece e só tenta de novo depois de 1 h.
        let later = now + REFRESH_AFTER_SECS + 1;
        assert!(ig.refresh_token(later).await.is_err());
        assert!(ig.refresh_token(later + 60).await.is_ok());
    }

    #[tokio::test]
    async fn facebook_tokens_find_the_instagram_account_through_the_page() {
        let (base, _) = fake_graph().await;
        let path = token_path("fb", Some(r#"{"token":"EAA1","savedAt":1}"#));
        let ig = GraphInstagram::with_base(path.clone(), base.clone());
        let account = ig.account().await.unwrap();
        assert_eq!(account.user_id, "1784");
        assert_eq!(account.username, "loja_fb");
        assert_eq!(account.followers, Some(5));
        assert_eq!(account.account_type, None);
        assert_eq!(account.quota_total, Some(100));
        let image = ContainerRequest::Image {
            url: "https://x/a.jpg".into(),
            caption: None,
            carousel_item: false,
        };
        assert_eq!(ig.create_container(&image).await.unwrap(), "C9");
        // Token do Facebook não é renovado pelo bridge.
        ig.refresh_token(i64::MAX / 4).await.unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("EAA1"));

        let none = GraphInstagram::with_base(token_path("fb-none", Some("EAA2")), base.clone());
        let error = none.account().await.unwrap_err().to_string();
        assert!(error.contains("Página"), "{error}");

        // Com o id no arquivo, não precisa da Página.
        let fixed = GraphInstagram::with_base(
            token_path("fb-id", Some(r#"{"token":"EAA2","userId":"1784"}"#)),
            base.clone(),
        );
        assert_eq!(fixed.publish("C9").await.unwrap(), "M1");
        assert_eq!(fixed.publish("C9").await.unwrap(), "M1");

        // Token do Instagram com o id no arquivo também pergunta o perfil direto pelo id.
        let ig_fixed = GraphInstagram::with_base(
            token_path("ig-id", Some(r#"{"token":"T1","userId":"1784"}"#)),
            base,
        );
        assert_eq!(ig_fixed.account().await.unwrap().username, "loja_fb");

        let real = GraphInstagram::new(token_path("real", None));
        assert_eq!(real.base, GRAPH_BASE);
        assert_eq!(real.facebook_base, FACEBOOK_BASE);
    }

    #[tokio::test]
    async fn local_videos_are_uploaded_straight_to_meta() {
        let (base, seen) = fake_graph().await;
        let path = token_path("upload", Some("T1"));
        let video = path.with_file_name("clipe.mp4");
        fs::write(&video, b"video-bytes").unwrap();
        let ig = GraphInstagram::with_base(path, base);
        let reel = ContainerRequest::Reel {
            source: Source::File(video.clone()),
            caption: Some("oi".into()),
            cover_url: None,
        };
        assert_eq!(ig.create_container(&reel).await.unwrap(), "C9");
        {
            let bodies = seen.lock().unwrap();
            assert_eq!(
                bodies[0],
                json!({"media_type": "REELS", "upload_type": "resumable", "caption": "oi"})
            );
            assert_eq!(
                bodies[1],
                json!({"auth": "OAuth T1", "offset": "0", "file_size": "11", "bytes": 11})
            );
        }

        // O servidor de upload recusou com o formato dele (`debug_info`), sem `error.code`:
        // a mensagem traz o motivo, o passo e o estado do contêiner.
        fs::write(&video, b"boom").unwrap();
        let error = ig.create_container(&reel).await.unwrap_err().to_string();
        assert_eq!(
            error,
            "falha no Instagram: envio do vídeo para a Meta falhou: Request processing failed [ProcessingFailedError] (HTTP 400); contêiner C9: FINISHED"
        );

        // Falha passageira: tenta de novo uma vez e dá certo.
        let mut ig = ig;
        ig.upload_retry_delay = Duration::from_millis(1);
        fs::write(&video, b"flaky").unwrap();
        assert_eq!(ig.create_container(&reel).await.unwrap(), "C9");
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|b| b["bytes"] == 5)
                .count(),
            2
        );

        // A Meta recusou o arquivo.
        fs::write(&video, b"abc").unwrap();
        let error = ig.create_container(&reel).await.unwrap_err().to_string();
        assert!(error.contains("vídeo curto demais"), "{error}");

        // Endereço de upload fora da Meta: o token não vai.
        let elsewhere = ContainerRequest::Reel {
            source: Source::File(video.clone()),
            caption: Some("fora".into()),
            cover_url: None,
        };
        let uploads = |seen: &Seen| {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|b| b.get("auth").is_some())
                .count()
        };
        let before = uploads(&seen);
        let error = ig
            .create_container(&elsewhere)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("endereço de upload"), "{error}");
        assert_eq!(uploads(&seen), before);

        // Arquivo sumiu.
        fs::remove_file(&video).unwrap();
        let error = ig.create_container(&reel).await.unwrap_err().to_string();
        assert!(error.contains("não foi possível abrir"), "{error}");
    }

    #[test]
    fn container_bodies_follow_the_graph_api() {
        let body = GraphInstagram::container_body;
        let url = || Source::Url("u".into());
        let file = || Source::File(PathBuf::from("/v.mp4"));
        assert_eq!(
            body(&ContainerRequest::CarouselVideo { source: url() }),
            json!({"media_type": "VIDEO", "video_url": "u", "is_carousel_item": true})
        );
        assert_eq!(
            body(&ContainerRequest::CarouselVideo { source: file() }),
            json!({"media_type": "VIDEO", "upload_type": "resumable", "is_carousel_item": true})
        );
        assert_eq!(
            body(&ContainerRequest::Reel {
                source: url(),
                caption: None,
                cover_url: None,
            }),
            json!({"media_type": "REELS", "video_url": "u"})
        );
        assert_eq!(
            body(&ContainerRequest::Reel {
                source: url(),
                caption: Some("oi".into()),
                cover_url: Some("https://t/capa.jpg".into()),
            }),
            json!({"media_type": "REELS", "video_url": "u", "cover_url": "https://t/capa.jpg", "caption": "oi"})
        );
        assert_eq!(
            body(&ContainerRequest::Story {
                source: url(),
                video: false
            }),
            json!({"media_type": "STORIES", "image_url": "u"})
        );
        assert_eq!(
            body(&ContainerRequest::Story {
                source: url(),
                video: true
            }),
            json!({"media_type": "STORIES", "video_url": "u"})
        );
        assert_eq!(
            body(&ContainerRequest::Story {
                source: file(),
                video: true
            }),
            json!({"media_type": "STORIES", "upload_type": "resumable"})
        );
        assert!(
            upload_file(&ContainerRequest::Story {
                source: file(),
                video: false
            })
            .is_none()
        );
        assert_eq!(
            body(&ContainerRequest::Carousel {
                children: vec!["a".into(), "b".into()],
                caption: Some("c".into()),
            }),
            json!({"media_type": "CAROUSEL", "children": "a,b", "caption": "c"})
        );
        assert_eq!(
            body(&ContainerRequest::Image {
                url: "u".into(),
                caption: None,
                carousel_item: true
            }),
            json!({"image_url": "u", "is_carousel_item": true})
        );
        assert_eq!(
            graph_error(500, &Value::Null, "").to_string(),
            "falha no Instagram: a Meta não explicou o erro (resposta vazia) (HTTP 500)"
        );
        let graph = json!({"error": {"message": "Invalid parameter", "error_user_title": "Mídia inválida", "error_user_msg": "O vídeo é curto demais", "code": 100, "error_subcode": 2207026}});
        assert_eq!(
            graph_error(400, &graph, "").to_string(),
            "falha no Instagram: Mídia inválida — O vídeo é curto demais — Invalid parameter (HTTP 400, código 100, subcódigo 2207026)"
        );
        let secret = format!("<html>Bad Request {}</html>", "a".repeat(50));
        assert_eq!(
            graph_error(400, &Value::Null, &secret).to_string(),
            "falha no Instagram: a Meta não explicou o erro; resposta: <html>Bad Request [omitido] (HTTP 400)"
        );
    }

    #[tokio::test]
    async fn hashtag_search_needs_a_facebook_token_and_caches_the_id() {
        let (base, seen) = fake_graph().await;
        let ig = GraphInstagram::with_base(
            token_path("tags", Some(r#"{"token":"EAA2","userId":"1784"}"#)),
            base.clone(),
        );
        let top = ig.hashtag_top("promoção", 10).await.unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].hashtag, "promoção");
        assert_eq!(top[0].likes, 120);
        assert_eq!(top[0].score(), 132);
        assert_eq!(top[0].permalink.as_deref(), Some("https://ig/A"));
        assert_eq!(top[1].caption, "");
        ig.hashtag_top("promoção", 10).await.unwrap();
        let searches = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v.get("search").is_some())
            .count();
        assert_eq!(searches, 1, "o id da hashtag fica guardado");
        let missing = ig.hashtag_top("nada", 10).await.unwrap_err().to_string();
        assert!(missing.contains("#nada"), "{missing}");

        let instagram_login = GraphInstagram::with_base(token_path("tags-ig", Some("T1")), base);
        let error = instagram_login
            .hashtag_top("promoção", 10)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("token do Facebook"), "{error}");
        assert_eq!(encode("promoção x"), "promo%C3%A7%C3%A3o%20x");
    }
}
