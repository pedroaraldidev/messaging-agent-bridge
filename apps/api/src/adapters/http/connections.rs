//! Várias conexões de WhatsApp: cada número roda num processo do bridge, com a sua sessão, rotas,
//! base de conhecimento e atendimentos. A API de todos fica em `127.0.0.1:8080` (a conexão
//! principal): um pedido com `connection` (parâmetro `?connection=`, cabeçalho `X-Connection` ou
//! campo `"connection"` no JSON) é repassado ao processo daquele número. Sem `connection`, ou com o
//! id desta conexão, o pedido é atendido aqui, como sempre.

use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header::CONTENT_TYPE};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Value, json};

use super::AppState;
use crate::domain::session::SessionState;
use crate::infra::config::{DEFAULT_CONNECTION, Peer};

/// Maior corpo repassado (os envios de mídia mandam o caminho do arquivo, não o arquivo).
const MAX_BODY: usize = 2 * 1024 * 1024;
const PEER_TIMEOUT: Duration = Duration::from_secs(120);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Quem é esta conexão e onde estão as outras.
pub(super) struct ConnectionInfo {
    pub id: String,
    pub name: String,
    pub peers: Vec<Peer>,
    agent: ureq::Agent,
    probe: ureq::Agent,
}

impl ConnectionInfo {
    pub fn new(id: String, name: String, peers: Vec<Peer>) -> Self {
        let build = |timeout| {
            ureq::Agent::config_builder()
                .timeout_global(Some(timeout))
                .http_status_as_error(false)
                .max_redirects(0)
                .build()
                .into()
        };
        Self {
            id,
            name,
            peers,
            agent: build(PEER_TIMEOUT),
            probe: build(PROBE_TIMEOUT),
        }
    }

    fn peer(&self, id: &str) -> Option<&Peer> {
        self.peers.iter().find(|p| p.id == id)
    }
}

/// `connection` da query string, se houver.
fn query_connection(query: Option<&str>) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "connection")
            .then(|| value.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// `connection` do corpo JSON, se houver.
fn body_connection(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    value["connection"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Atende aqui os pedidos desta conexão; repassa os das outras ao processo delas.
pub(super) async fn route_to_connection(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    // A lista de conexões é sempre daqui.
    if request.uri().path() == "/connections" {
        return next.run(request).await;
    }
    let mut target = query_connection(request.uri().query()).or_else(|| {
        request
            .headers()
            .get("x-connection")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    let (parts, body) = request.into_parts();
    let is_json = parts
        .headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    let bytes = match to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "corpo grande demais"),
    };
    if target.is_none() && is_json {
        target = body_connection(&bytes);
    }
    let here = match &target {
        None => true,
        Some(id) => *id == state.connection.id,
    };
    if here {
        return next
            .run(Request::from_parts(parts, Body::from(bytes)))
            .await;
    }
    let id = target.unwrap_or_default();
    let Some(peer) = state.connection.peer(&id).cloned() else {
        return error(
            StatusCode::NOT_FOUND,
            &format!("conexão desconhecida: {id}. Veja as conexões em GET /connections"),
        );
    };
    forward(
        &state.connection,
        &peer,
        &parts.method,
        &parts.uri,
        &parts.headers,
        bytes,
    )
    .await
}

/// Repassa o pedido ao processo da outra conexão e devolve a resposta dele.
async fn forward(
    info: &ConnectionInfo,
    peer: &Peer,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    let url = format!(
        "http://{}{}",
        peer.bind,
        uri.path_and_query().map(|p| p.as_str()).unwrap_or("/")
    );
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let agent = info.agent.clone();
    let method = method.clone();
    let name = peer.id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let response = match method {
            Method::GET => agent.get(&url).header("Authorization", &auth).call(),
            Method::DELETE => agent.delete(&url).header("Authorization", &auth).call(),
            Method::POST | Method::PUT | Method::PATCH => {
                let mut request = match method {
                    Method::POST => agent.post(&url),
                    Method::PUT => agent.put(&url),
                    _ => agent.patch(&url),
                }
                .header("Authorization", &auth);
                if let Some(content_type) = &content_type {
                    request = request.header("Content-Type", content_type);
                }
                request.send(&body[..])
            }
            _ => return Err("método não suportado no repasse".to_string()),
        };
        let mut response = response.map_err(|_| "a conexão não respondeu".to_string())?;
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = response
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_vec()
            .map_err(|_| "resposta ilegível da conexão".to_string())?;
        Ok((status, kind, bytes))
    })
    .await;
    match result {
        Ok(Ok((status, kind, bytes))) => {
            let mut response = (
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                bytes,
            )
                .into_response();
            if let Some(kind) = kind.and_then(|k| HeaderValue::from_str(&k).ok()) {
                response.headers_mut().insert(CONTENT_TYPE, kind);
            }
            response
        }
        Ok(Err(reason)) => error(
            StatusCode::BAD_GATEWAY,
            &format!("conexão {name}: {reason} (ela está rodando?)"),
        ),
        Err(_) => error(StatusCode::BAD_GATEWAY, "repasse interrompido"),
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[derive(Serialize)]
pub(super) struct ConnectionBody {
    id: String,
    name: String,
    /// `connected`, `awaiting_pairing`, `disconnected`, ou `offline` (o processo não respondeu).
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    phone: Option<String>,
    main: bool,
}

/// `GET /connections`: esta conexão e as outras, com o estado e o número de cada uma.
pub(super) async fn list(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Json<Vec<ConnectionBody>> {
    let snapshot = state.status.execute().await.ok();
    let label = match snapshot.map(|s| s.state) {
        Some(SessionState::Connected) => "connected",
        Some(SessionState::AwaitingPairing) => "awaiting_pairing",
        _ => "disconnected",
    };
    let mut list = vec![ConnectionBody {
        id: state.connection.id.clone(),
        name: state.connection.name.clone(),
        state: label.into(),
        phone: state.session.own_phone(),
        main: state.connection.id == DEFAULT_CONNECTION,
    }];
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    for peer in &state.connection.peers {
        let agent = state.connection.probe.clone();
        let url = format!("http://{}/session", peer.bind);
        let auth = auth.clone();
        let probed = tokio::task::spawn_blocking(move || {
            let mut response = agent.get(&url).header("Authorization", &auth).call().ok()?;
            if response.status() != 200 {
                return None;
            }
            let text = response.body_mut().read_to_string().ok()?;
            serde_json::from_str::<Value>(&text).ok()
        })
        .await
        .ok()
        .flatten();
        list.push(ConnectionBody {
            id: peer.id.clone(),
            name: peer.name.clone(),
            state: probed
                .as_ref()
                .and_then(|v| v["state"].as_str())
                .unwrap_or("offline")
                .to_string(),
            phone: probed
                .as_ref()
                .and_then(|v| v["phone"].as_str())
                .map(str::to_string),
            main: false,
        });
    }
    Json(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::routing::{get, post};

    /// Sobe um "processo" de outra conexão que ecoa o pedido.
    async fn fake_peer() -> String {
        async fn echo(
            headers: axum::http::HeaderMap,
            uri: axum::http::Uri,
            body: String,
        ) -> Json<Value> {
            Json(json!({
                "uri": uri.to_string(),
                "auth": headers.get("authorization").and_then(|v| v.to_str().ok()),
                "body": body,
            }))
        }
        let app = Router::new()
            .route("/messages", post(echo))
            .route("/session", get(echo))
            .route(
                "/missing",
                get(|| async { (StatusCode::NOT_FOUND, "nada") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bind = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        bind
    }

    fn info(bind: &str) -> ConnectionInfo {
        ConnectionInfo::new(
            "principal".into(),
            String::new(),
            vec![Peer {
                id: "loja".into(),
                name: "Loja".into(),
                bind: bind.into(),
            }],
        )
    }

    async fn body_json(response: Response) -> Value {
        let bytes = to_bytes(response.into_body(), MAX_BODY).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn forwards_method_path_token_and_body_to_the_other_connection() {
        let bind = fake_peer().await;
        let info = info(&bind);
        let peer = info.peer("loja").unwrap().clone();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("authorization", HeaderValue::from_static("Bearer t"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let uri: axum::http::Uri = "/messages?connection=loja".parse().unwrap();
        let body = Bytes::from_static(br#"{"chat":"1","text":"oi","connection":"loja"}"#);
        let response = forward(&info, &peer, &Method::POST, &uri, &headers, body).await;
        assert_eq!(response.status(), StatusCode::OK);
        let echoed = body_json(response).await;
        assert_eq!(echoed["uri"], "/messages?connection=loja");
        assert_eq!(echoed["auth"], "Bearer t");
        assert_eq!(
            echoed["body"],
            r#"{"chat":"1","text":"oi","connection":"loja"}"#
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn keeps_the_status_of_the_other_connection_and_reports_when_it_is_down() {
        let bind = fake_peer().await;
        let info = info(&bind);
        let peer = info.peer("loja").unwrap().clone();
        let headers = axum::http::HeaderMap::new();
        let uri: axum::http::Uri = "/missing".parse().unwrap();
        let response = forward(&info, &peer, &Method::GET, &uri, &headers, Bytes::new()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let down = Peer {
            id: "x".into(),
            name: String::new(),
            bind: "127.0.0.1:1".into(),
        };
        let response = forward(&info, &down, &Method::GET, &uri, &headers, Bytes::new()).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(
            body_json(response).await["error"]
                .as_str()
                .unwrap()
                .contains("conexão x")
        );
    }

    #[test]
    fn connection_comes_from_query_or_json_body() {
        assert_eq!(
            query_connection(Some("a=1&connection=loja")),
            Some("loja".into())
        );
        assert_eq!(query_connection(Some("connection=")), None);
        assert_eq!(query_connection(Some("limit=5")), None);
        assert_eq!(query_connection(None), None);
        assert_eq!(
            body_connection(br#"{"chat":"x","connection":" vendas "}"#),
            Some("vendas".into())
        );
        assert_eq!(body_connection(br#"{"chat":"x"}"#), None);
        assert_eq!(body_connection(b"nao json"), None);
    }
}
