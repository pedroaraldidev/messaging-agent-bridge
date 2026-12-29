//! Intervalo mínimo entre envios para números diferentes, para reduzir o risco de banimento.
//!
//! Os envios a números novos entram numa fila: cada um espera `min` mais uma variação aleatória
//! de até `jitter` desde o envio anterior a outro número. Respostas a quem já escreveu para o bot
//! (desde que o bridge subiu) e envios seguidos ao mesmo número saem sem espera.

use std::collections::HashSet;
use std::hash::{BuildHasher, Hasher};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use crate::domain::chat::phone_digits;
use crate::domain::message::IncomingMessage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacerConfig {
    /// Espera mínima entre envios a números diferentes. Zero desliga o intervalo.
    pub min: Duration,
    /// Variação aleatória somada à espera mínima (de zero até este valor).
    pub jitter: Duration,
}

impl PacerConfig {
    pub const fn disabled() -> Self {
        Self {
            min: Duration::ZERO,
            jitter: Duration::ZERO,
        }
    }

    fn is_disabled(&self) -> bool {
        self.min.is_zero() && self.jitter.is_zero()
    }
}

/// Onde está a fila: o último número que recebeu um envio pago e quando o próximo pode sair.
#[derive(Debug, Default)]
struct Turn {
    last_chat: Option<String>,
    next_at: Option<Instant>,
}

pub struct SendPacer {
    config: PacerConfig,
    /// Conversas que já escreveram para o bot, em todas as formas conhecidas (JID, LID, telefone).
    contacts: Mutex<HashSet<String>>,
    /// Fila justa (FIFO) dos envios a números novos.
    turn: tokio::sync::Mutex<Turn>,
}

impl SendPacer {
    pub fn new(config: PacerConfig) -> Self {
        Self {
            config,
            contacts: Mutex::new(HashSet::new()),
            turn: tokio::sync::Mutex::new(Turn::default()),
        }
    }

    /// Anota quem escreveu para o bot: respostas a ele não esperam o intervalo.
    pub fn remember(&self, message: &IncomingMessage) {
        let Ok(mut contacts) = self.contacts.lock() else {
            return;
        };
        contacts.insert(key(&message.chat));
        contacts.insert(key(&message.sender));
        if let Some(phone) = &message.sender_phone {
            contacts.insert(phone.clone());
        }
    }

    fn is_contact(&self, chat: &str) -> bool {
        self.contacts
            .lock()
            .map(|contacts| contacts.contains(&key(chat)))
            .unwrap_or(false)
    }

    /// Espera a vez de enviar para `chat` e devolve quanto esperou.
    pub async fn wait_turn(&self, chat: &str) -> Duration {
        if self.config.is_disabled() || self.is_contact(chat) {
            return Duration::ZERO;
        }
        // O lock fica preso durante a espera: é isso que forma a fila.
        let mut turn = self.turn.lock().await;
        let now = Instant::now();
        let until = wait_until(&turn, chat, now);
        let waited = until.map_or(Duration::ZERO, |at| at.saturating_duration_since(now));
        if !waited.is_zero() {
            tracing::info!(
                "envio a um número novo aguarda {} s pelo intervalo entre envios",
                waited.as_secs()
            );
            tokio::time::sleep(waited).await;
        }
        turn.last_chat = Some(key(chat));
        turn.next_at = Some(Instant::now() + gap(self.config, random_fraction()));
        waited
    }
}

/// Até quando o envio para `chat` precisa esperar; `None` se pode sair agora.
fn wait_until(turn: &Turn, chat: &str, now: Instant) -> Option<Instant> {
    if turn.last_chat.as_deref() == Some(key(chat).as_str()) {
        return None;
    }
    turn.next_at.filter(|at| *at > now)
}

/// Intervalo até o próximo envio: `min` mais `fraction` (de 0 a 1) do `jitter`.
fn gap(config: PacerConfig, fraction: f64) -> Duration {
    config.min + config.jitter.mul_f64(fraction.clamp(0.0, 1.0))
}

/// Chave de comparação: os dígitos do usuário (sem servidor nem aparelho), ou o texto como veio.
fn key(chat: &str) -> String {
    let digits = phone_digits(chat);
    if digits.is_empty() {
        chat.to_string()
    } else {
        digits
    }
}

/// Número entre 0 e 1, sem dependência extra: hash com semente aleatória do relógio.
fn random_fraction() -> f64 {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    hasher.write_u128(nanos);
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::message::Content;

    const SECS: fn(u64) -> Duration = Duration::from_secs;

    fn config() -> PacerConfig {
        PacerConfig {
            min: SECS(20),
            jitter: SECS(20),
        }
    }

    #[test]
    fn gap_stays_between_min_and_min_plus_jitter() {
        assert_eq!(gap(config(), 0.0), SECS(20));
        assert_eq!(gap(config(), 1.0), SECS(40));
        assert_eq!(gap(config(), 0.5), SECS(30));
        for _ in 0..100 {
            let fraction = random_fraction();
            assert!((0.0..1.0).contains(&fraction));
        }
    }

    #[test]
    fn a_different_number_waits_but_the_same_one_does_not() {
        let now = Instant::now();
        let turn = Turn {
            last_chat: Some(key("5511999000001@s.whatsapp.net")),
            next_at: Some(now + SECS(25)),
        };
        assert_eq!(
            wait_until(&turn, "5511999000002@s.whatsapp.net", now),
            Some(now + SECS(25))
        );
        assert_eq!(wait_until(&turn, "5511999000001@s.whatsapp.net", now), None);
        // Passado o intervalo, sai na hora.
        assert_eq!(
            wait_until(&turn, "5511999000002@s.whatsapp.net", now + SECS(30)),
            None
        );
    }

    #[test]
    fn keys_ignore_server_and_device() {
        assert_eq!(key("5511999000001:48@s.whatsapp.net"), "5511999000001");
        assert_eq!(key("5511999000001"), "5511999000001");
        assert_eq!(key("225172284010570@lid"), "225172284010570");
    }

    #[tokio::test]
    async fn contacts_and_disabled_pacer_never_wait() {
        let pacer = SendPacer::new(config());
        pacer.remember(&IncomingMessage {
            id: "A".into(),
            chat: "225172284010570@lid".into(),
            sender: "225172284010570@lid".into(),
            sender_phone: Some("555491640185".into()),
            sender_name: None,
            timestamp: 0,
            content: Content::Text("oi".into()),
        });
        // A primeira chamada a um número novo não espera; a seguinte, a outro número, esperaria.
        assert_eq!(
            pacer.wait_turn("5511999000001@s.whatsapp.net").await,
            Duration::ZERO
        );
        // Quem escreveu antes responde na hora, pelo LID ou pelo telefone.
        assert_eq!(pacer.wait_turn("225172284010570@lid").await, Duration::ZERO);
        assert_eq!(
            pacer.wait_turn("555491640185@s.whatsapp.net").await,
            Duration::ZERO
        );

        let off = SendPacer::new(PacerConfig::disabled());
        assert_eq!(
            off.wait_turn("5511999000001@s.whatsapp.net").await,
            Duration::ZERO
        );
        assert_eq!(
            off.wait_turn("5511999000002@s.whatsapp.net").await,
            Duration::ZERO
        );
    }
}
