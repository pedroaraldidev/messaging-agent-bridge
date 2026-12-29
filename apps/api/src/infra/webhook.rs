//! Adaptador da porta `WebhookPort` com HTTP (ureq). A chamada bloqueante roda fora do runtime.

use std::time::Duration;

use async_trait::async_trait;

use crate::application::error::AppError;
use crate::application::ports::WebhookPort;

/// Quanto esperar o bot responder a uma entrega.
const TIMEOUT: Duration = Duration::from_secs(15);

pub struct HttpWebhook {
    url: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl HttpWebhook {
    pub fn new(url: String, token: Option<String>) -> Self {
        // Sem redirecionamento: a URL configurada é a final, e o token não pode ir para outro lugar.
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .build();
        Self {
            url,
            token,
            agent: config.into(),
        }
    }
}

#[async_trait]
impl WebhookPort for HttpWebhook {
    async fn post(&self, body: &str) -> Result<(), AppError> {
        let agent = self.agent.clone();
        let url = self.url.clone();
        let token = self.token.clone();
        let body = body.to_string();

        tokio::task::spawn_blocking(move || {
            let mut request = agent
                .post(&url)
                .header("Content-Type", "application/json")
                .header("X-Relay-Schema", "1");
            if let Some(token) = &token {
                request = request.header("Authorization", format!("Bearer {token}"));
            }
            // O erro não traz a URL: ela é o segredo do webhook e não vai para o log.
            request
                .send(body)
                .map(|_| ())
                .map_err(|_| AppError::Connector("o webhook recusou ou não respondeu".into()))
        })
        .await
        .map_err(|_| AppError::Connector("entrega ao webhook interrompida".into()))?
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// Receptor de uma requisição: devolve o que recebeu e responde com `status`.
    fn one_shot(status: u16) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("porta livre");
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut received = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
                if complete(&received) {
                    break;
                }
            }
            let reply =
                format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&received).into_owned()
        });
        (url, handle)
    }

    /// Cabeçalhos mais corpo com o tamanho anunciado em `Content-Length`.
    fn complete(received: &[u8]) -> bool {
        let Some(end) = received.windows(4).position(|w| w == b"\r\n\r\n") else {
            return false;
        };
        let head = String::from_utf8_lossy(&received[..end]).to_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        received.len() >= end + 4 + length
    }

    #[tokio::test]
    async fn posts_json_with_token_and_schema_header() {
        let (url, server) = one_shot(200);
        let webhook = HttpWebhook::new(url, Some("segredo".into()));

        webhook
            .post("{\"text\":\"oi\"}")
            .await
            .expect("deve entregar");

        let request = server.join().unwrap();
        let lower = request.to_lowercase();
        assert!(request.starts_with("POST /hook "));
        assert!(lower.contains("authorization: bearer segredo"));
        assert!(lower.contains("x-relay-schema: 1"));
        assert!(lower.contains("content-type: application/json"));
        assert!(request.ends_with("{\"text\":\"oi\"}"));
    }

    #[tokio::test]
    async fn rejected_post_is_an_error() {
        let (url, server) = one_shot(500);
        let webhook = HttpWebhook::new(url, None);

        assert!(webhook.post("{}").await.is_err());
        server.join().unwrap();
    }
}
