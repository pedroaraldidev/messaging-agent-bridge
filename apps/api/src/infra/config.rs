use std::net::SocketAddr;
use std::path::PathBuf;

use crate::application::error::AppError;
use crate::domain::chat::phone_digits;

const DEFAULT_SESSION_DB: &str = "data/whatsapp-session.db";
/// Só localhost por padrão: quem alcança a API pode mandar mensagens pelo número.
const DEFAULT_HTTP_BIND: &str = "127.0.0.1:8080";

/// Modo de execução, escolhido por `MODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Http,
    Worker,
    Cli,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    /// Banco SQLite com as chaves da sessão do WhatsApp. Nunca versionar.
    pub whatsapp_session_db: PathBuf,
    /// Endereço da API local (modo `http`).
    pub http_bind: SocketAddr,
    /// Token que os agentes mandam em `Authorization: Bearer`. Obrigatório no modo `http`.
    pub api_token: Option<String>,
    /// Webhook do bot (Orca) que recebe as mensagens permitidas. Opcional, só no modo `http`.
    pub webhook_url: Option<String>,
    /// Token enviado ao webhook em `Authorization: Bearer`, se houver.
    pub webhook_token: Option<String>,
    /// Números (só dígitos) cujas conversas privadas vão ao webhook. Vazio: nada sai.
    pub allowed_numbers: Vec<String>,
}

impl Config {
    /// Lê `MODE`, `WHATSAPP_SESSION_DB`, `HTTP_BIND`, `API_TOKEN`, `WEBHOOK_URL`,
    /// `WEBHOOK_TOKEN` e `ALLOWED_NUMBERS` do ambiente.
    pub fn from_env() -> Result<Self, AppError> {
        let mut config = Self::parse(std::env::var("MODE").ok().as_deref())?;
        if let Some(path) = non_empty_var("WHATSAPP_SESSION_DB") {
            config.whatsapp_session_db = PathBuf::from(path);
        }
        if let Some(bind) = non_empty_var("HTTP_BIND") {
            config.http_bind = bind
                .parse()
                .map_err(|_| AppError::Config(format!("HTTP_BIND inválido: {bind}")))?;
        }
        config.api_token = non_empty_var("API_TOKEN");
        config.webhook_url = match non_empty_var("WEBHOOK_URL") {
            Some(url) if url.starts_with("https://") || url.starts_with("http://") => Some(url),
            Some(_) => {
                return Err(AppError::Config(
                    "WEBHOOK_URL precisa começar com http:// ou https://".into(),
                ));
            }
            None => None,
        };
        config.webhook_token = non_empty_var("WEBHOOK_TOKEN");
        config.allowed_numbers = non_empty_var("ALLOWED_NUMBERS")
            .map(|list| parse_numbers(&list))
            .unwrap_or_default();
        Ok(config)
    }

    /// Valida o valor de `MODE`. Ausente vale `http`; valor desconhecido é erro no boot.
    pub fn parse(raw_mode: Option<&str>) -> Result<Self, AppError> {
        let mode = match raw_mode.map(|m| m.trim().to_ascii_lowercase()).as_deref() {
            None | Some("http") => Mode::Http,
            Some("worker") => Mode::Worker,
            Some("cli") => Mode::Cli,
            Some(other) => return Err(AppError::Config(format!("MODE desconhecido: {other}"))),
        };
        Ok(Self {
            mode,
            whatsapp_session_db: PathBuf::from(DEFAULT_SESSION_DB),
            http_bind: DEFAULT_HTTP_BIND
                .parse()
                .map_err(|_| AppError::Config("endereço padrão inválido".into()))?,
            api_token: None,
            webhook_url: None,
            webhook_token: None,
            allowed_numbers: Vec::new(),
        })
    }
}

/// Lista separada por vírgula, com símbolos tirados de cada número (`+55 11 9...`).
fn parse_numbers(list: &str) -> Vec<String> {
    list.split(',')
        .map(phone_digits)
        .filter(|digits| !digits.is_empty())
        .collect()
}

/// Valor da variável, sem espaços nas pontas; vazio ou ausente vira `None`.
fn non_empty_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_http() {
        assert_eq!(Config::parse(None).unwrap().mode, Mode::Http);
    }

    #[test]
    fn accepts_the_three_modes_ignoring_case_and_spaces() {
        assert_eq!(Config::parse(Some(" Worker ")).unwrap().mode, Mode::Worker);
        assert_eq!(Config::parse(Some("CLI")).unwrap().mode, Mode::Cli);
    }

    #[test]
    fn rejects_unknown_mode() {
        assert!(Config::parse(Some("gui")).is_err());
    }

    #[test]
    fn api_listens_on_localhost_without_token_by_default() {
        let config = Config::parse(None).unwrap();
        assert_eq!(config.http_bind.to_string(), "127.0.0.1:8080");
        assert_eq!(config.api_token, None);
    }

    #[test]
    fn session_db_has_a_default_path() {
        assert_eq!(
            Config::parse(None).unwrap().whatsapp_session_db,
            PathBuf::from("data/whatsapp-session.db")
        );
    }

    #[test]
    fn webhook_is_off_and_nothing_is_allowed_by_default() {
        let config = Config::parse(None).unwrap();
        assert_eq!(config.webhook_url, None);
        assert!(config.allowed_numbers.is_empty());
    }

    #[test]
    fn allowed_numbers_list_drops_symbols_and_blanks() {
        assert_eq!(
            parse_numbers("+55 11 99900-0002, 5511999000003,,"),
            vec!["5511999000002".to_string(), "5511999000003".to_string()]
        );
    }
}
