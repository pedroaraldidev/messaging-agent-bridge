//! Caso de uso: entregar cada mensagem recebida de um contato permitido ao webhook do bot.
//! O formato segue o do relay do Orca (esquema 1): os campos de uma mensagem, mais `messages`.

use std::collections::HashMap;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::application::ports::{AttendancePort, WebhookPort};
use crate::domain::attendance::Delivery;
use crate::domain::chat::is_private_chat;
use crate::domain::message::{Content, IncomingMessage, Media, MediaKind};

/// Tentativas por mensagem, com pausa dobrando a cada uma (1 s, 2 s, 4 s).
const MAX_ATTEMPTS: u32 = 4;

/// Quem pode falar com o bot. `Numbers` é a lista de números (já sem símbolos); lista vazia não
/// entrega nada. `Anyone` libera qualquer número, e só vale quando o usuário liga `ALLOW_ANYONE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audience {
    Numbers(Vec<String>),
    Anyone,
}

impl Audience {
    fn admits(&self, sender: &str) -> bool {
        match self {
            Self::Numbers(numbers) => numbers.iter().any(|number| number == sender),
            Self::Anyone => true,
        }
    }
}

/// Um destino: o webhook de um bot e os remetentes que ele atende.
pub struct Route<W: WebhookPort> {
    pub webhook: Arc<W>,
    pub audience: Audience,
    /// Grupos do WhatsApp (`…@g.us`) atendidos por este bot: qualquer participante fala com ele
    /// (os grupos de projeto do Instagram).
    pub groups: Vec<String>,
}

pub struct ForwardToWebhookUseCase<W: WebhookPort> {
    routes: Vec<Route<W>>,
    /// Registro do atendimento (painel); `None` quando desligado.
    attendance: Option<Arc<dyn AttendancePort>>,
    /// Conexão de WhatsApp de onde as mensagens vêm (`id`, nome), para o bot saber por qual
    /// número responder.
    origin: Option<(String, String)>,
    /// Nomes dos projetos do Orca liberados por grupo, só como informação no webhook
    /// (`allowedProjects`). A fonte de verdade é `GET /groups/permissions`.
    allowed_projects: HashMap<String, Vec<String>>,
}

impl<W: WebhookPort> ForwardToWebhookUseCase<W> {
    /// As rotas são testadas na ordem; a primeira que admite o remetente recebe a mensagem.
    pub fn new(routes: Vec<Route<W>>) -> Self {
        Self {
            routes,
            attendance: None,
            origin: None,
            allowed_projects: HashMap::new(),
        }
    }

    /// Projetos liberados por grupo (nomes), para o webhook das mensagens desses grupos.
    pub fn with_allowed_projects(mut self, allowed: HashMap<String, Vec<String>>) -> Self {
        self.allowed_projects = allowed;
        self
    }

    /// Marca cada entrega com a conexão de origem: `connection` e `connectionName`.
    pub fn with_origin(mut self, id: &str, name: &str) -> Self {
        self.origin = Some((id.to_string(), name.to_string()));
        self
    }

    /// Anota cada mensagem que vai a um bot e o resultado da entrega, e segura as conversas
    /// pausadas no painel.
    pub fn with_attendance(mut self, attendance: Arc<dyn AttendancePort>) -> Self {
        self.attendance = Some(attendance);
        self
    }

    /// Lê as mensagens até o canal fechar. Cada uma sai sozinha, sem agrupar.
    pub async fn run(self: Arc<Self>, mut incoming: broadcast::Receiver<IncomingMessage>) {
        loop {
            match incoming.recv().await {
                Ok(message) => {
                    self.deliver(&message).await;
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!("{missed} mensagens não foram entregues ao webhook a tempo");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    /// Entrega uma mensagem nova à primeira rota que a admite, anotando-a no atendimento. Numa
    /// conversa pausada, só anota. Devolve `false` se nenhuma rota a admitiu.
    pub async fn deliver(&self, message: &IncomingMessage) -> bool {
        self.deliver_inner(message, true).await
    }

    /// Manda de novo ao bot uma mensagem já anotada (o painel pede depois de uma falha), mesmo
    /// com a conversa pausada. Só o resultado é anotado.
    pub async fn redeliver(&self, message: &IncomingMessage) -> bool {
        self.deliver_inner(message, false).await
    }

    async fn deliver_inner(&self, message: &IncomingMessage, fresh: bool) -> bool {
        for (index, route) in self.routes.iter().enumerate() {
            let payload =
                payload(message, &route.audience).or_else(|| group_payload(message, &route.groups));
            if let Some(mut payload) = payload {
                if let Some((id, name)) = &self.origin {
                    with_origin(&mut payload, id, name);
                }
                if let Some(names) = self.allowed_projects.get(&message.chat)
                    && !names.is_empty()
                {
                    payload["allowedProjects"] = serde_json::json!(names);
                }
                if let (Some(attendance), true) = (&self.attendance, fresh) {
                    attendance.incoming(message);
                    if attendance.is_paused(&message.chat) {
                        tracing::info!(id = %message.id, "conversa pausada no painel: não vai ao bot");
                        attendance.delivery(message, Delivery::Paused);
                        return true;
                    }
                }
                tracing::info!(id = %message.id, route = index + 1, "casou com a rota; enviando ao webhook");
                let outcome = send(route.webhook.as_ref(), message, &payload.to_string()).await;
                if let Some(attendance) = &self.attendance {
                    attendance.delivery(message, outcome);
                }
                return true;
            }
        }
        // O motivo, para quem configura as rotas. Nunca a URL do webhook.
        let reason = if is_private_chat(&message.chat) {
            format!(
                "remetente {} (de {}) não está em nenhuma rota",
                message.sender_number(),
                message.sender
            )
        } else {
            format!("conversa {} não é privada", message.chat)
        };
        tracing::info!(id = %message.id, "nenhuma rota: {reason}");
        false
    }
}

/// Entrega o corpo ao webhook, com novas tentativas. Devolve como terminou.
async fn send<W: WebhookPort>(webhook: &W, message: &IncomingMessage, body: &str) -> Delivery {
    let mut delay = Duration::from_secs(1);
    let mut attempt = 1;
    loop {
        match webhook.post(body).await {
            Ok(()) => {
                tracing::info!(id = %message.id, attempt, "webhook aceitou a mensagem");
                return Delivery::Delivered { attempts: attempt };
            }
            Err(e) if attempt >= MAX_ATTEMPTS => {
                // Sem conteúdo da mensagem no log: só o id e o motivo.
                tracing::warn!("webhook recusou a mensagem {}: {e}", message.id);
                return Delivery::Failed {
                    attempts: attempt,
                    error: e.to_string(),
                };
            }
            Err(e) => {
                tracing::info!("tentativa {attempt} do webhook falhou: {e}");
                tokio::time::sleep(delay).await;
                delay *= 2;
                attempt += 1;
            }
        }
    }
}

/// Monta o corpo do webhook para uma mensagem. `None` quando ela não deve sair daqui:
/// fora de conversa privada ou de um remetente que não é admitido.
/// Põe a conexão no corpo e na mensagem dentro de `messages`.
pub fn with_origin(payload: &mut Value, id: &str, name: &str) {
    payload["connection"] = Value::from(id);
    payload["connectionName"] = Value::from(name);
    if let Some(entries) = payload["messages"].as_array_mut() {
        for entry in entries {
            entry["connection"] = Value::from(id);
            entry["connectionName"] = Value::from(name);
        }
    }
}

pub fn payload(message: &IncomingMessage, audience: &Audience) -> Option<Value> {
    if !is_private_chat(&message.chat) {
        return None;
    }
    let sender = message.sender_number();
    if !audience.admits(&sender) {
        return None;
    }
    Some(body_for(message))
}

/// Corpo para uma mensagem de um grupo atendido pela rota. `None` fora desses grupos.
pub fn group_payload(message: &IncomingMessage, groups: &[String]) -> Option<Value> {
    groups.contains(&message.chat).then(|| body_for(message))
}

fn body_for(message: &IncomingMessage) -> Value {
    let sender = message.sender_number();
    let mut entry = json!({
        "channel": "whatsapp",
        "chatId": message.chat,
        "from": sender,
        "messageId": message.id,
        "text": "",
        "ts": iso_utc(message.timestamp),
    });
    if let Some(name) = &message.sender_name {
        entry["fromName"] = json!(name);
    }
    match &message.content {
        Content::Text(text) => entry["text"] = json!(text),
        Content::Media(media) => apply_media(&mut entry, media),
    }

    // Mensagem única: o corpo traz os próprios campos e `messages` com ela mesma.
    let mut body = entry.clone();
    body["messages"] = json!([entry]);
    body
}

fn apply_media(entry: &mut Value, media: &Media) {
    entry["text"] = json!(media.caption.clone().unwrap_or_default());
    match (media.kind, &media.path) {
        (MediaKind::Video, _) => entry["mediaError"] = json!("video is not supported"),
        (_, Some(path)) => {
            let mut attachment = json!({"path": path.to_string_lossy().into_owned()});
            if let Some(mime) = &media.mime_type {
                attachment["mime"] = json!(mime);
            }
            if let Some(name) = &media.file_name {
                attachment["name"] = json!(name);
            }
            entry["attachments"] = json!([attachment]);
        }
        (_, None) => entry["mediaError"] = json!("download failed"),
    }
}

/// Data e hora UTC no formato ISO 8601 com milissegundos (`2001-09-09T01:46:40.000Z`).
pub fn iso_utc(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let secs_of_day = unix_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        secs_of_day / 3600,
        secs_of_day % 3600 / 60,
        secs_of_day % 60
    )
}

/// Dias desde 1970-01-01 para (ano, mês, dia), no calendário gregoriano.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::application::error::AppError;

    const OWNER: &str = "5511999000002";

    fn allowed() -> Audience {
        Audience::Numbers(vec![OWNER.to_string()])
    }

    fn text(chat: &str, sender: &str, body: &str) -> IncomingMessage {
        IncomingMessage {
            id: "3EB0A1".into(),
            chat: chat.into(),
            sender: sender.into(),
            sender_phone: None,
            sender_name: Some("Ana".into()),
            timestamp: 1_000_000_000,
            content: Content::Text(body.into()),
        }
    }

    #[test]
    fn iso_dates_match_the_calendar() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(1_000_000_000), "2001-09-09T01:46:40.000Z");
        assert_eq!(iso_utc(1_709_164_800), "2024-02-29T00:00:00.000Z");
    }

    #[test]
    fn payload_carries_the_message_and_repeats_it_in_messages() {
        let chat = format!("{OWNER}@s.whatsapp.net");
        let body = payload(&text(&chat, &chat, "oi"), &allowed()).expect("deve sair");

        assert_eq!(body["channel"], "whatsapp");
        assert_eq!(body["chatId"], chat);
        assert_eq!(body["from"], OWNER);
        assert_eq!(body["fromName"], "Ana");
        assert_eq!(body["messageId"], "3EB0A1");
        assert_eq!(body["text"], "oi");
        assert_eq!(body["ts"], "2001-09-09T01:46:40.000Z");
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["messages"][0]["text"], "oi");
        assert!(body["messages"][0].get("messages").is_none());
    }

    #[test]
    fn payload_skips_strangers_groups_and_empty_allowlist() {
        let stranger = "5511888000001@s.whatsapp.net";
        assert!(payload(&text(stranger, stranger, "oi"), &allowed()).is_none());

        let group = "120363@g.us";
        let member = format!("{OWNER}@s.whatsapp.net");
        assert!(payload(&text(group, &member, "oi"), &allowed()).is_none());

        let chat = format!("{OWNER}@s.whatsapp.net");
        assert!(payload(&text(&chat, &chat, "oi"), &Audience::Numbers(Vec::new())).is_none());
    }

    #[test]
    fn project_groups_reach_their_bot_from_any_member() {
        let group = "120363@g.us";
        let stranger = "5511888000001@s.whatsapp.net";
        let groups = vec![group.to_string()];
        let body = group_payload(&text(group, stranger, "story sobre promo"), &groups)
            .expect("grupo do projeto vai ao bot");
        assert_eq!(body["chatId"], group);
        assert_eq!(body["from"], "5511888000001");
        assert_eq!(body["text"], "story sobre promo");
        assert!(group_payload(&text("outro@g.us", stranger, "oi"), &groups).is_none());
        assert!(group_payload(&text(stranger, stranger, "oi"), &groups).is_none());
    }

    #[test]
    fn lid_sender_matches_by_its_phone_number() {
        let lid = "225172284010570@lid";
        let mut message = text(lid, lid, "oi");
        // Sem o telefone, o LID não está na lista.
        assert!(payload(&message, &allowed()).is_none());

        message.sender_phone = Some(OWNER.to_string());
        let body = payload(&message, &allowed()).expect("deve sair pelo telefone");
        assert_eq!(body["from"], OWNER);
        assert_eq!(body["chatId"], lid);
    }

    #[test]
    fn anyone_gets_private_chats_but_not_groups() {
        let stranger = "5511888000001@s.whatsapp.net";
        assert!(payload(&text(stranger, stranger, "oi"), &Audience::Anyone).is_some());

        let group = "120363@g.us";
        assert!(payload(&text(group, stranger, "oi"), &Audience::Anyone).is_none());
    }

    #[test]
    fn media_becomes_an_attachment_or_a_media_error() {
        let chat = format!("{OWNER}@s.whatsapp.net");
        let media = |kind, path: Option<PathBuf>| IncomingMessage {
            content: Content::Media(Media {
                kind,
                mime_type: Some("image/jpeg".into()),
                caption: Some("olha".into()),
                file_name: None,
                path,
            }),
            ..text(&chat, &chat, "")
        };

        let with_file = payload(
            &media(MediaKind::Image, Some(PathBuf::from("data/media/3EB0.jpg"))),
            &allowed(),
        )
        .unwrap();
        assert_eq!(with_file["text"], "olha");
        assert!(
            with_file["attachments"][0]["path"]
                .as_str()
                .unwrap()
                .ends_with("3EB0.jpg")
        );

        let failed = payload(&media(MediaKind::Image, None), &allowed()).unwrap();
        assert_eq!(failed["mediaError"], "download failed");

        let video = payload(
            &media(MediaKind::Video, Some(PathBuf::from("data/media/3EB0.mp4"))),
            &allowed(),
        )
        .unwrap();
        assert_eq!(video["mediaError"], "video is not supported");
        assert!(video.get("attachments").is_none());
    }

    struct FlakyWebhook {
        failures_left: Mutex<u32>,
        bodies: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl WebhookPort for FlakyWebhook {
        async fn post(&self, body: &str) -> Result<(), AppError> {
            self.bodies.lock().unwrap().push(body.to_string());
            let mut left = self.failures_left.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err(AppError::Connector("indisponível".into()));
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn retries_until_the_webhook_accepts() {
        let webhook = Arc::new(FlakyWebhook {
            failures_left: Mutex::new(2),
            bodies: Mutex::new(Vec::new()),
        });
        let (tx, rx) = broadcast::channel(8);
        let chat = format!("{OWNER}@s.whatsapp.net");
        let use_case = ForwardToWebhookUseCase::new(vec![Route {
            webhook: Arc::clone(&webhook),
            audience: allowed(),
            groups: Vec::new(),
        }]);
        let task = tokio::spawn(Arc::new(use_case).run(rx));

        tx.send(text(&chat, &chat, "oi")).unwrap();
        drop(tx);
        task.await.unwrap();

        assert_eq!(webhook.bodies.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn each_message_goes_to_the_first_route_that_admits_its_sender() {
        let bot_a = Arc::new(FlakyWebhook {
            failures_left: Mutex::new(0),
            bodies: Mutex::new(Vec::new()),
        });
        let bot_b = Arc::new(FlakyWebhook {
            failures_left: Mutex::new(0),
            bodies: Mutex::new(Vec::new()),
        });
        let (tx, rx) = broadcast::channel(8);
        let use_case = ForwardToWebhookUseCase::new(vec![
            Route {
                webhook: Arc::clone(&bot_a),
                audience: allowed(),
                groups: Vec::new(),
            },
            Route {
                webhook: Arc::clone(&bot_b),
                audience: Audience::Anyone,
                groups: Vec::new(),
            },
        ]);
        let task = tokio::spawn(Arc::new(use_case).run(rx));

        let owner = format!("{OWNER}@s.whatsapp.net");
        let stranger = "5511888000001@s.whatsapp.net";
        tx.send(text(&owner, &owner, "oi")).unwrap();
        tx.send(text(stranger, stranger, "olá")).unwrap();
        drop(tx);
        task.await.unwrap();

        let a = bot_a.bodies.lock().unwrap().clone();
        let b = bot_b.bodies.lock().unwrap().clone();
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert!(a[0].contains(r#""text":"oi""#));
        assert!(b[0].contains(r#""text":"olá""#));
    }

    /// Registro de atendimento em memória, com a conversa pausada ou não.
    struct FakeAttendance {
        paused: bool,
        events: Mutex<Vec<String>>,
    }

    impl AttendancePort for FakeAttendance {
        fn is_paused(&self, _chat: &str) -> bool {
            self.paused
        }
        fn incoming(&self, message: &IncomingMessage) {
            self.events
                .lock()
                .unwrap()
                .push(format!("in {}", message.id));
        }
        fn delivery(&self, message: &IncomingMessage, outcome: Delivery) {
            self.events
                .lock()
                .unwrap()
                .push(format!("{} {outcome:?}", message.id));
        }
    }

    fn webhook(failures: u32) -> Arc<FlakyWebhook> {
        Arc::new(FlakyWebhook {
            failures_left: Mutex::new(failures),
            bodies: Mutex::new(Vec::new()),
        })
    }

    #[tokio::test]
    async fn notes_the_delivery_and_holds_paused_conversations() {
        let chat = format!("{OWNER}@s.whatsapp.net");
        for paused in [false, true] {
            let bot = webhook(1);
            let attendance = Arc::new(FakeAttendance {
                paused,
                events: Mutex::new(Vec::new()),
            });
            let use_case = ForwardToWebhookUseCase::new(vec![Route {
                webhook: Arc::clone(&bot),
                audience: allowed(),
                groups: Vec::new(),
            }])
            .with_attendance(Arc::clone(&attendance) as Arc<dyn AttendancePort>);

            assert!(use_case.deliver(&text(&chat, &chat, "oi")).await);
            let events = attendance.events.lock().unwrap().clone();
            if paused {
                assert!(bot.bodies.lock().unwrap().is_empty());
                assert_eq!(events, vec!["in 3EB0A1", "3EB0A1 Paused"]);
            } else {
                assert_eq!(bot.bodies.lock().unwrap().len(), 2);
                assert_eq!(
                    events,
                    vec!["in 3EB0A1", "3EB0A1 Delivered { attempts: 2 }"]
                );
            }
        }
    }

    #[tokio::test]
    async fn redelivery_goes_to_the_bot_even_when_paused_and_is_not_noted_again() {
        let chat = format!("{OWNER}@s.whatsapp.net");
        let bot = webhook(0);
        let attendance = Arc::new(FakeAttendance {
            paused: true,
            events: Mutex::new(Vec::new()),
        });
        let use_case = ForwardToWebhookUseCase::new(vec![Route {
            webhook: Arc::clone(&bot),
            audience: allowed(),
            groups: Vec::new(),
        }])
        .with_attendance(Arc::clone(&attendance) as Arc<dyn AttendancePort>);

        assert!(use_case.redeliver(&text(&chat, &chat, "oi")).await);
        assert_eq!(bot.bodies.lock().unwrap().len(), 1);
        assert_eq!(
            *attendance.events.lock().unwrap(),
            vec!["3EB0A1 Delivered { attempts: 1 }"]
        );

        let stranger = "5511888000001@s.whatsapp.net";
        assert!(!use_case.redeliver(&text(stranger, stranger, "oi")).await);
    }

    #[test]
    fn webhook_says_which_connection_received_the_message() {
        let mut body =
            serde_json::json!({ "chat": "1", "messages": [{ "text": "a" }, { "text": "b" }] });
        with_origin(&mut body, "loja", "Loja");
        assert_eq!(body["connection"], "loja");
        assert_eq!(body["connectionName"], "Loja");
        assert_eq!(body["messages"][1]["connection"], "loja");
    }

    #[tokio::test]
    async fn group_webhook_lists_the_allowed_projects_only_as_information() {
        let webhook = Arc::new(FlakyWebhook {
            failures_left: Mutex::new(0),
            bodies: Mutex::new(Vec::new()),
        });
        let (tx, rx) = broadcast::channel(8);
        let chat = format!("{OWNER}@s.whatsapp.net");
        let use_case = ForwardToWebhookUseCase::new(vec![Route {
            webhook: Arc::clone(&webhook),
            audience: allowed(),
            groups: vec!["1@g.us".into(), "2@g.us".into()],
        }])
        .with_allowed_projects(HashMap::from([
            (
                "1@g.us".to_string(),
                vec!["site".to_string(), "api".to_string()],
            ),
            ("2@g.us".to_string(), Vec::new()),
        ]));
        let task = tokio::spawn(Arc::new(use_case).run(rx));
        tx.send(text("1@g.us", &chat, "corrige o bug")).unwrap();
        tx.send(text("2@g.us", &chat, "oi")).unwrap();
        tx.send(text(&chat, &chat, "oi")).unwrap();
        drop(tx);
        task.await.unwrap();

        let bodies: Vec<Value> = webhook
            .bodies
            .lock()
            .unwrap()
            .iter()
            .map(|b| serde_json::from_str(b).unwrap())
            .collect();
        assert_eq!(bodies[0]["allowedProjects"], json!(["site", "api"]));
        assert!(
            bodies[1].get("allowedProjects").is_none(),
            "grupo sem projetos: corpo de sempre"
        );
        assert!(bodies[2].get("allowedProjects").is_none());
    }
}
