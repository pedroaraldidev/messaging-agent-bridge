use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::application::error::AppError;
use crate::application::use_cases::send_pacer::PacerConfig;
use crate::domain::chat::phone_digits;
use crate::infra::instagram::media_host::Tunnel;

const DEFAULT_SESSION_DB: &str = "data/whatsapp-session.db";
/// Só localhost por padrão: quem alcança a API pode mandar mensagens pelo número.
const DEFAULT_HTTP_BIND: &str = "127.0.0.1:8080";
/// Conexão de WhatsApp de sempre: a que atende sem `connection` no pedido.
pub const DEFAULT_CONNECTION: &str = "principal";
/// Padrão do intervalo entre envios a números diferentes: 20 s mais até 20 s aleatórios.
pub const DEFAULT_SEND_INTERVAL_SECS: u64 = 20;
pub const DEFAULT_SEND_JITTER_SECS: u64 = 20;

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
    /// Libera o webhook para qualquer número (`ALLOW_ANYONE=true`). Desligado por padrão.
    pub allow_anyone: bool,
    /// Intervalo entre envios a números diferentes (`SEND_INTERVAL_SECS`, `SEND_JITTER_SECS`).
    pub send_pacing: PacerConfig,
    /// Pasta da base de conhecimento (`KNOWLEDGE_DIR`). Ausente: nada do histórico é gravado.
    pub knowledge_dir: Option<PathBuf>,
    /// Marca como lidas as mensagens recebidas de uma conversa quando o bot responde nela
    /// (`MARK_READ_ON_REPLY`, ligado por padrão; `0` ou `false` desliga).
    pub mark_read_on_reply: bool,
    /// Registro do atendimento para o painel (`CONVERSATION_LOG`, ligado por padrão; `0` ou
    /// `false` desliga): o texto das conversas com os bots, por 30 dias.
    pub conversation_log: bool,
    /// Rotas de webhook (`WEBHOOK_ROUTES`): cada bot com os seus números.
    pub webhook_routes: Vec<RouteConfig>,
    /// Arquivo com o token do Instagram (`INSTAGRAM_TOKEN_FILE`). Presente: o canal do Instagram
    /// fica ligado; o arquivo pode ainda não existir (aí o canal aparece sem configurar).
    pub instagram_token_file: Option<PathBuf>,
    /// Túneis para entregar fotos locais ao Instagram (`INSTAGRAM_MEDIA_TUNNELS`, padrão
    /// `cloudflared,pinggy`; `off` desliga e aí só valem URLs `https://`).
    pub instagram_media_tunnels: Vec<Tunnel>,
    /// Esta conexão de WhatsApp (`CONNECTION_ID`, padrão `principal`) e o nome dela no painel
    /// (`CONNECTION_NAME`).
    pub connection_id: String,
    pub connection_name: String,
    /// As outras conexões de WhatsApp, cada uma num processo do bridge (`WHATSAPP_CONNECTIONS`, lista
    /// JSON de `{"id", "name", "bind"}`). Pedidos com `connection` são repassados a elas.
    pub peers: Vec<Peer>,
    /// Projetos do Orca que cada grupo pode pedir ao bot (`GROUP_PROJECTS`, JSON
    /// `{"<chat>@g.us": [{"id", "name", "path"}]}`). Grupo fora da lista: nenhum projeto.
    pub group_projects: GroupProjects,
}

/// Um projeto (repo) registrado no Orca.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct OrcaProject {
    pub id: String,
    pub name: String,
    pub path: String,
}

/// Projetos liberados por grupo do WhatsApp.
pub type GroupProjects = std::collections::BTreeMap<String, Vec<OrcaProject>>;

/// `GROUP_PROJECTS`: só chaves de grupo (`...@g.us`) e projetos com id, nome e caminho.
pub fn parse_group_projects(json: &str) -> Result<GroupProjects, AppError> {
    let map: GroupProjects = serde_json::from_str(json)
        .map_err(|e| AppError::Config(format!("GROUP_PROJECTS inválido: {e}")))?;
    for (chat, projects) in &map {
        if !chat.ends_with("@g.us") {
            return Err(AppError::Config(format!(
                "GROUP_PROJECTS: {chat} não é um grupo (...@g.us)"
            )));
        }
        if projects.iter().any(|p| p.id.trim().is_empty()) {
            return Err(AppError::Config(format!(
                "GROUP_PROJECTS: projeto sem id em {chat}"
            )));
        }
    }
    Ok(map)
}

/// Outra conexão de WhatsApp: outro processo do bridge, em outro endereço local.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Peer {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub bind: String,
}

/// `WHATSAPP_CONNECTIONS`: só endereços locais (127.0.0.1) e ids válidos.
pub fn parse_peers(json: &str) -> Result<Vec<Peer>, AppError> {
    let peers: Vec<Peer> = serde_json::from_str(json)
        .map_err(|e| AppError::Config(format!("WHATSAPP_CONNECTIONS inválido: {e}")))?;
    for peer in &peers {
        if !valid_connection_id(&peer.id) {
            return Err(AppError::Config(format!(
                "conexão com id inválido: {}",
                peer.id
            )));
        }
        if !peer.bind.starts_with("127.0.0.1:") {
            return Err(AppError::Config(format!(
                "a conexão {} precisa estar em 127.0.0.1",
                peer.id
            )));
        }
    }
    Ok(peers)
}

/// Letras minúsculas, números e `-`, até 40.
pub fn valid_connection_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Um bot e quem ele atende. `anyone` vem de `"*"` na lista de números.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteConfig {
    pub url: String,
    pub numbers: Vec<String>,
    pub anyone: bool,
    /// Grupos (`…@g.us`) atendidos por este bot.
    pub groups: Vec<String>,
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
        config.allow_anyone = non_empty_var("ALLOW_ANYONE").is_some_and(|value| is_on(&value));
        config.webhook_routes = match non_empty_var("WEBHOOK_ROUTES") {
            Some(json) => parse_routes(&json)?,
            None => Vec::new(),
        };
        config.send_pacing = PacerConfig {
            min: Duration::from_secs(seconds_var(
                "SEND_INTERVAL_SECS",
                DEFAULT_SEND_INTERVAL_SECS,
            )?),
            jitter: Duration::from_secs(seconds_var("SEND_JITTER_SECS", DEFAULT_SEND_JITTER_SECS)?),
        };
        config.knowledge_dir = non_empty_var("KNOWLEDGE_DIR").map(PathBuf::from);
        config.mark_read_on_reply =
            non_empty_var("MARK_READ_ON_REPLY").is_none_or(|value| !is_off(&value));
        config.conversation_log =
            non_empty_var("CONVERSATION_LOG").is_none_or(|value| !is_off(&value));
        config.instagram_token_file = non_empty_var("INSTAGRAM_TOKEN_FILE").map(PathBuf::from);
        if let Some(id) = non_empty_var("CONNECTION_ID") {
            if !valid_connection_id(&id) {
                return Err(AppError::Config(format!("CONNECTION_ID inválido: {id}")));
            }
            config.connection_id = id;
        }
        config.connection_name = non_empty_var("CONNECTION_NAME").unwrap_or_default();
        if let Some(json) = non_empty_var("WHATSAPP_CONNECTIONS") {
            config.peers = parse_peers(&json)?;
        }
        if let Some(json) = non_empty_var("GROUP_PROJECTS") {
            config.group_projects = parse_group_projects(&json)?;
        }
        if let Ok(list) = std::env::var("INSTAGRAM_MEDIA_TUNNELS") {
            config.instagram_media_tunnels = Tunnel::parse_list(&list)
                .map_err(|e| AppError::Config(format!("INSTAGRAM_MEDIA_TUNNELS: {e}")))?;
        }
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
            allow_anyone: false,
            send_pacing: PacerConfig {
                min: Duration::from_secs(DEFAULT_SEND_INTERVAL_SECS),
                jitter: Duration::from_secs(DEFAULT_SEND_JITTER_SECS),
            },
            webhook_routes: Vec::new(),
            knowledge_dir: None,
            mark_read_on_reply: true,
            conversation_log: true,
            instagram_token_file: None,
            instagram_media_tunnels: vec![Tunnel::Cloudflared, Tunnel::Pinggy],
            connection_id: DEFAULT_CONNECTION.into(),
            connection_name: String::new(),
            peers: Vec::new(),
            group_projects: GroupProjects::new(),
        })
    }
}

/// Segundos inteiros (zero vale) de uma variável; ausente usa `default`.
fn seconds_var(name: &str, default: u64) -> Result<u64, AppError> {
    match non_empty_var(name) {
        Some(value) => parse_seconds(name, &value),
        None => Ok(default),
    }
}

pub fn parse_seconds(name: &str, value: &str) -> Result<u64, AppError> {
    value
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|secs| *secs <= 24 * 3600)
        .ok_or_else(|| AppError::Config(format!("{name} inválido: use segundos de 0 a 86400")))
}

#[derive(serde::Deserialize)]
struct RouteInput {
    url: String,
    numbers: Vec<String>,
}

/// `WEBHOOK_ROUTES`: lista JSON de `{"url": "...", "numbers": ["5511…", "*"]}`. `"*"` = qualquer número.
/// A URL não aparece nas mensagens de erro: ela dá acesso ao bot.
pub fn parse_routes(json: &str) -> Result<Vec<RouteConfig>, AppError> {
    let inputs: Vec<RouteInput> = serde_json::from_str(json)
        .map_err(|e| AppError::Config(format!("WEBHOOK_ROUTES inválido: {e}")))?;
    inputs
        .into_iter()
        .map(|input| {
            if !(input.url.starts_with("https://") || input.url.starts_with("http://")) {
                return Err(AppError::Config(
                    "cada rota de webhook precisa de uma URL http:// ou https://".into(),
                ));
            }
            let anyone = input.numbers.iter().any(|n| n.trim() == "*");
            let groups = input
                .numbers
                .iter()
                .map(|n| n.trim().to_string())
                .filter(|n| n.ends_with("@g.us"))
                .collect();
            let numbers = input
                .numbers
                .iter()
                .filter(|n| n.trim() != "*" && !n.trim().ends_with("@g.us"))
                .map(|n| phone_digits(n))
                .filter(|digits| !digits.is_empty())
                .collect();
            Ok(RouteConfig {
                url: input.url,
                numbers,
                anyone,
                groups,
            })
        })
        .collect()
}

/// `1` ou `true` (sem diferenciar maiúsculas) liga uma opção booleana.
fn is_on(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true")
}

/// `0` ou `false` (sem diferenciar maiúsculas) desliga uma opção que vem ligada.
fn is_off(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false")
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
        assert_eq!(config.instagram_token_file, None);
        assert_eq!(
            config.instagram_media_tunnels,
            vec![Tunnel::Cloudflared, Tunnel::Pinggy]
        );
        assert_eq!(config.webhook_url, None);
        assert!(config.allowed_numbers.is_empty());
    }

    #[test]
    fn anyone_is_off_by_default_and_only_turned_on_by_1_or_true() {
        assert!(!Config::parse(None).unwrap().allow_anyone);
        assert!(is_on("true"));
        assert!(is_on(" TRUE "));
        assert!(is_on("1"));
        assert!(!is_on("yes"));
        assert!(!is_on("0"));
    }

    #[test]
    fn mark_read_on_reply_is_on_by_default_and_turned_off_by_0_or_false() {
        assert!(Config::parse(None).unwrap().mark_read_on_reply);
        assert!(is_off("false"));
        assert!(is_off(" FALSE "));
        assert!(is_off("0"));
        assert!(!is_off("true"));
        assert!(!is_off("no"));
    }

    #[test]
    fn routes_map_each_bot_to_its_numbers_and_star_to_anyone() {
        let routes = parse_routes(
            r#"[
                {"url": "https://bot-a.example/hook", "numbers": ["+55 11 99900-0002", " 120363@g.us "]},
                {"url": "http://127.0.0.1:7780/hook", "numbers": ["*"]}
            ]"#,
        )
        .unwrap();

        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].numbers, vec!["5511999000002".to_string()]);
        assert!(!routes[0].anyone);
        assert_eq!(routes[0].groups, vec!["120363@g.us".to_string()]);
        assert!(routes[1].numbers.is_empty());
        assert!(routes[1].anyone);
    }

    #[test]
    fn routes_reject_bad_json_and_non_http_urls() {
        assert!(parse_routes("não é json").is_err());
        assert!(parse_routes(r#"[{"url": "ftp://x/hook", "numbers": []}]"#).is_err());
    }

    #[test]
    fn allowed_numbers_list_drops_symbols_and_blanks() {
        assert_eq!(
            parse_numbers("+55 11 99900-0002, 5511999000003,,"),
            vec!["5511999000002".to_string(), "5511999000003".to_string()]
        );
    }

    #[test]
    fn principal_is_the_connection_by_default() {
        let config = Config::parse(None).unwrap();
        assert_eq!(config.connection_id, "principal");
        assert!(config.peers.is_empty());
    }

    #[test]
    fn connection_ids_are_short_lowercase_slugs() {
        assert!(valid_connection_id("loja-2"));
        assert!(!valid_connection_id(""));
        assert!(!valid_connection_id("Loja"));
        assert!(!valid_connection_id("../x"));
        assert!(!valid_connection_id(&"a".repeat(41)));
    }

    #[test]
    fn peers_must_listen_on_localhost() {
        let peers =
            parse_peers(r#"[{"id":"loja","name":"Loja","bind":"127.0.0.1:8081"}]"#).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].name, "Loja");
        assert!(parse_peers(r#"[{"id":"loja","bind":"0.0.0.0:8081"}]"#).is_err());
        assert!(parse_peers(r#"[{"id":"Loja!","bind":"127.0.0.1:8081"}]"#).is_err());
        assert!(parse_peers("nao json").is_err());
    }

    #[test]
    fn group_projects_only_accept_groups() {
        assert!(Config::parse(None).unwrap().group_projects.is_empty());
        let map = parse_group_projects(
            r#"{"1@g.us":[{"id":"a","name":"site","path":"C:/code/site"}],"2@g.us":[]}"#,
        )
        .unwrap();
        assert_eq!(map["1@g.us"][0].name, "site");
        assert!(map["2@g.us"].is_empty());
        assert!(parse_group_projects(r#"{"5511@s.whatsapp.net":[]}"#).is_err());
        assert!(parse_group_projects(r#"{"1@g.us":[{"id":" ","name":"x","path":"y"}]}"#).is_err());
        assert!(parse_group_projects("[]").is_err());
    }
}
