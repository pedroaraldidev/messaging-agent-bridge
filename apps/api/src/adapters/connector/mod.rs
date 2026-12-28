//! Conector do Orca Messenger Relay. O relay inicia `messaging-agent-bridge connector` e conversa
//! por stdin/stdout em JSON-RPC: `initialize` traz `stateDir`, `inboxDir` e os números permitidos;
//! `initialized` liga o WhatsApp; cada mensagem de contato permitido vai como `inbound`.
//! Logs vão para stderr (o relay os copia para o próprio log).

mod protocol;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

use crate::application::error::AppError;
use crate::application::ports::WhatsAppSessionPort;
use crate::domain::message::IncomingMessage;
use crate::domain::session::SessionState;
use crate::infra::whatsapp::WhatsAppRustSession;

/// Quanto esperar a resposta do relay a uma requisição do conector.
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// Tentativas de entrega quando o relay responde `rateLimited`.
const MAX_ATTEMPTS: u32 = 3;

/// Configurações que chegam no `initialize`.
struct Setup {
    allowed: Vec<String>,
    state_dir: PathBuf,
    inbox_dir: PathBuf,
}

struct Connector {
    out: mpsc::UnboundedSender<String>,
    /// Requisições enviadas ao relay à espera de resposta, pelo `id`.
    pending: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    next_id: AtomicU64,
    setup: OnceLock<Setup>,
    session: OnceLock<Arc<WhatsAppRustSession>>,
    shutdown: Notify,
}

/// Entrada do modo conector: lê o relay até ele pedir `shutdown` ou fechar o stdin.
pub async fn bootstrap() -> Result<(), AppError> {
    let (out, rx) = mpsc::unbounded_channel();
    tokio::spawn(write_lines(rx));

    let connector = Arc::new(Connector::new(out));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => connector.receive(&line),
                // Stdin fechado: o relay foi embora.
                Ok(None) => break,
                Err(e) => return Err(AppError::Connector(format!("ler a entrada do relay: {e}"))),
            },
            () = connector.shutdown.notified() => break,
        }
    }

    // Dá tempo para a resposta de `shutdown` sair pelo stdout.
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Sai à força: a leitura do stdin fica presa numa thread do runtime, e o runtime esperaria
    // por ela. O relay pede `shutdown` com prazo de 5 s, então não dá para depender do EOF.
    std::process::exit(0);
}

/// Único escritor do stdout: uma linha por mensagem, sem misturar com os logs.
async fn write_lines(mut rx: mpsc::UnboundedReceiver<String>) {
    let mut stdout = tokio::io::stdout();
    while let Some(line) = rx.recv().await {
        let written = stdout.write_all(line.as_bytes()).await.is_ok()
            && stdout.write_all(b"\n").await.is_ok()
            && stdout.flush().await.is_ok();
        if !written {
            break;
        }
    }
}

impl Connector {
    fn new(out: mpsc::UnboundedSender<String>) -> Self {
        Self {
            out,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            setup: OnceLock::new(),
            session: OnceLock::new(),
            shutdown: Notify::new(),
        }
    }

    fn send(&self, message: Value) {
        let _ = self.out.send(message.to_string());
    }

    /// Trata uma linha vinda do relay. Requisições rodam em tarefas próprias, para o relay
    /// poder mandar outras enquanto um envio espera o WhatsApp.
    fn receive(self: &Arc<Self>, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(e) => {
                tracing::warn!("linha inválida do relay: {e}");
                return;
            }
        };

        let method = message
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let id = message.get("id").cloned();
        match (method, id) {
            // `initialize` responde já, na ordem da leitura: o `initialized` que vem depois
            // depende das configurações que ele guarda.
            (Some(method), Some(id)) if method == "initialize" => {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let reply = self.initialize(&id, &params);
                self.send(reply);
            }
            (Some(method), Some(id)) => {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let me = Arc::clone(self);
                tokio::spawn(async move {
                    let reply = me.handle(&id, &method, params).await;
                    me.send(reply);
                });
            }
            (Some(method), None) if method == "initialized" => {
                let me = Arc::clone(self);
                tokio::spawn(async move { me.start().await });
            }
            // Notificação que este conector não usa.
            (Some(_), None) => {}
            // Resposta a uma requisição nossa (`inbound`).
            (None, Some(id)) => self.resolve(&id, message),
            (None, None) => {}
        }
    }

    async fn handle(&self, id: &Value, method: &str, params: Value) -> Value {
        match method {
            "health" => self.health(id).await,
            "send.text" => self.send_text(id, &params).await,
            "shutdown" => {
                self.shutdown.notify_one();
                protocol::result(id, json!({}))
            }
            _ => protocol::error(
                id,
                protocol::ERR_METHOD_NOT_FOUND,
                "unsupported",
                "método não suportado por este conector",
            ),
        }
    }

    fn initialize(&self, id: &Value, params: &Value) -> Value {
        let state_dir = params.get("stateDir").and_then(Value::as_str);
        let inbox_dir = params.get("inboxDir").and_then(Value::as_str);
        let (Some(state_dir), Some(inbox_dir)) = (state_dir, inbox_dir) else {
            return protocol::error(
                id,
                protocol::ERR_INVALID,
                "invalid",
                "initialize sem stateDir ou inboxDir",
            );
        };

        let _ = self.setup.set(Setup {
            allowed: protocol::allowed_numbers(&params["settings"]["allowed"]),
            state_dir: PathBuf::from(state_dir),
            inbox_dir: PathBuf::from(inbox_dir),
        });
        protocol::result(id, protocol::initialize_result())
    }

    async fn health(&self, id: &Value) -> Value {
        let connected = match self.session.get() {
            Some(session) => session
                .snapshot()
                .await
                .map(|snapshot| snapshot.state == SessionState::Connected)
                .unwrap_or(false),
            None => false,
        };
        protocol::result(id, json!({"connected": connected, "loggedIn": connected}))
    }

    async fn send_text(&self, id: &Value, params: &Value) -> Value {
        let chat = params["chat"].as_str();
        let text = params["text"].as_str();
        let (Some(chat), Some(text)) = (chat, text) else {
            return protocol::error(
                id,
                protocol::ERR_INVALID,
                "invalid",
                "send.text sem chat ou text",
            );
        };

        let Some(session) = self.session.get() else {
            return protocol::error(
                id,
                protocol::ERR_NOT_CONNECTED,
                "notConnected",
                "WhatsApp não conectado",
            );
        };
        let connected = session
            .snapshot()
            .await
            .map(|snapshot| snapshot.state.can_send())
            .unwrap_or(false);
        if !connected {
            return protocol::error(
                id,
                protocol::ERR_NOT_CONNECTED,
                "notConnected",
                "WhatsApp não conectado",
            );
        }

        match session.send_text(chat, text).await {
            Ok(()) => protocol::result(id, json!({})),
            Err(e) => {
                tracing::warn!("envio falhou: {e}");
                protocol::error(id, protocol::ERR_FAILED, "failed", "envio falhou")
            }
        }
    }

    /// `initialized`: abre a sessão do WhatsApp com a `stateDir` do relay.
    async fn start(self: &Arc<Self>) {
        let Some(setup) = self.setup.get() else {
            tracing::error!("initialized recebido antes de initialize");
            return;
        };
        let session = Arc::new(
            WhatsAppRustSession::new(setup.state_dir.join("whatsapp-session.db"))
                .with_media_dir(setup.inbox_dir.clone()),
        );
        let _ = self.session.set(Arc::clone(&session));

        // Assina antes de conectar, para não perder mensagens que chegarem logo no começo.
        let incoming = session.incoming();
        let me = Arc::clone(self);
        tokio::spawn(async move { me.deliver_all(incoming).await });

        self.status("starting", None);
        if let Err(e) = session.connect().await {
            self.status("error", Some(e.to_string()));
            return;
        }
        let me = Arc::clone(self);
        tokio::spawn(async move { me.watch(session).await });
    }

    async fn deliver_all(self: Arc<Self>, mut incoming: broadcast::Receiver<IncomingMessage>) {
        loop {
            match incoming.recv().await {
                Ok(message) => self.deliver(message).await,
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!("{missed} mensagens não foram enviadas ao relay a tempo");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    /// Entrega uma mensagem ao relay. Só reconhece o WhatsApp depois da resposta do relay,
    /// então a mensagem não se perde se o relay cair no meio.
    async fn deliver(&self, message: IncomingMessage) {
        let Some(setup) = self.setup.get() else {
            return;
        };
        let Some(params) = protocol::inbound_params(&message, &setup.allowed) else {
            return;
        };

        for attempt in 1..=MAX_ATTEMPTS {
            let reply = self.call("inbound", params.clone()).await;
            if let Some(accepted) = reply.pointer("/result/accepted").and_then(Value::as_bool) {
                if !accepted {
                    tracing::debug!("relay não encaminhou a mensagem {}", message.id);
                }
                return;
            }

            let code = reply.pointer("/error/code").and_then(Value::as_i64);
            if code == Some(protocol::ERR_RATE_LIMITED) && attempt < MAX_ATTEMPTS {
                let wait = reply
                    .pointer("/error/data/retryAfterMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(1000)
                    .min(10_000);
                tokio::time::sleep(Duration::from_millis(wait)).await;
                continue;
            }

            let reason = reply
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("sem detalhe");
            tracing::warn!("relay recusou a mensagem {}: {reason}", message.id);
            return;
        }
    }

    /// Acompanha a sessão e avisa o relay quando o estado ou o QR mudam.
    async fn watch(self: Arc<Self>, session: Arc<WhatsAppRustSession>) {
        let mut last: Option<(SessionState, Option<String>)> = None;
        loop {
            if let Ok(snapshot) = session.snapshot().await {
                let current = (snapshot.state, snapshot.pairing_code.clone());
                if last.as_ref() != Some(&current) {
                    self.status(protocol::state_name(snapshot.state), None);
                    if let (SessionState::AwaitingPairing, Some(code)) =
                        (snapshot.state, &snapshot.pairing_code)
                    {
                        self.send(protocol::notification(
                            "pairing",
                            json!({"kind": "qr", "value": code}),
                        ));
                    }
                    last = Some(current);
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    fn status(&self, state: &str, detail: Option<String>) {
        let mut params = json!({"state": state});
        if let Some(detail) = detail {
            params["detail"] = json!(detail);
        }
        self.send(protocol::notification("status", params));
    }

    /// Envia uma requisição ao relay e espera a resposta. Em falha, devolve um erro sintético.
    async fn call(&self, method: &str, params: Value) -> Value {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id, tx);
        }
        self.send(protocol::request(id, method, params));

        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(reply)) => reply,
            _ => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                json!({"error": {"code": protocol::ERR_FAILED, "message": "sem resposta do relay"}})
            }
        }
    }

    fn resolve(&self, id: &Value, message: Value) {
        let Some(id) = id.as_u64() else {
            return;
        };
        let waiter = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&id));
        if let Some(waiter) = waiter {
            let _ = waiter.send(message);
        }
    }
}
