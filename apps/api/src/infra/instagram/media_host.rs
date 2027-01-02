//! Entrega fotos desta máquina numa URL pública temporária, sem conta nem configuração.
//!
//! Um servidor interno, só em `127.0.0.1`, serve os arquivos registrados por um link aleatório
//! (`/m/<token>/<nome>`); nada mais responde nele. Na hora de publicar, o bridge abre um túnel
//! público até esse servidor, testa o link e entrega a URL ao Instagram. Ao terminar, o túnel é
//! fechado e o link some.
//!
//! Túneis tentados, em ordem (todos sem cadastro):
//! - `cloudflared` (túnel rápido da Cloudflare), se estiver instalado;
//! - pinggy, pelo `ssh` que já vem no Windows 10/11, macOS e Linux.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use crate::application::error::AppError;
use crate::application::ports::{MediaShare, PublicMediaPort};

/// Quanto esperar o túnel mostrar o endereço.
const TUNNEL_START: Duration = Duration::from_secs(30);
/// Testes do link antes de desistir de um túnel, e a pausa entre eles (o DNS demora um pouco).
const VERIFY_ATTEMPTS: u32 = 6;
/// Cada conferência baixa o arquivo inteiro pelo túnel; vídeos levam mais que fotos.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(120);
const VERIFY_PAUSE: Duration = Duration::from_secs(5);

/// Um serviço de túnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tunnel {
    Cloudflared,
    Pinggy,
}

impl Tunnel {
    pub fn name(self) -> &'static str {
        match self {
            Self::Cloudflared => "cloudflared",
            Self::Pinggy => "pinggy",
        }
    }

    /// Lista separada por vírgula (`cloudflared,pinggy`). `off` ou vazio: nenhum.
    pub fn parse_list(text: &str) -> Result<Vec<Self>, String> {
        let mut list = Vec::new();
        for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let tunnel = match part.to_ascii_lowercase().as_str() {
                "off" | "none" => return Ok(Vec::new()),
                "cloudflared" => Self::Cloudflared,
                "pinggy" => Self::Pinggy,
                other => return Err(format!("túnel desconhecido: {other}")),
            };
            if !list.contains(&tunnel) {
                list.push(tunnel);
            }
        }
        Ok(list)
    }

    /// Endereço público na linha de saída do túnel, se houver.
    fn find_url(self, line: &str) -> Option<String> {
        line.match_indices("https://").find_map(|(start, _)| {
            let url: String = line[start..]
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '|' | '"' | '\'' | '>' | ')'))
                .collect();
            let url = url.trim_end_matches(['.', ',', ';']);
            let host = url["https://".len()..]
                .split('/')
                .next()
                .unwrap_or_default();
            let ok = match self {
                Self::Cloudflared => {
                    host.ends_with(".trycloudflare.com") && host != "api.trycloudflare.com"
                }
                Self::Pinggy => [".pinggy.net", ".pinggy.link", ".pinggy-free.link"]
                    .iter()
                    .any(|suffix| host.ends_with(suffix)),
            };
            ok.then(|| format!("https://{host}"))
        })
    }
}

type Files = Arc<Mutex<HashMap<String, PathBuf>>>;

pub struct TunnelMediaHost {
    files: Files,
    port: u16,
    tunnels: Vec<Tunnel>,
    /// `known_hosts` próprio do bridge, para o ssh não mexer no do usuário.
    known_hosts: PathBuf,
    verify_agent: ureq::Agent,
}

impl TunnelMediaHost {
    /// Sobe o servidor interno em `127.0.0.1`, numa porta livre.
    pub async fn start(data_dir: &Path, tunnels: Vec<Tunnel>) -> Result<Arc<Self>, AppError> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| AppError::Config(format!("servidor de mídia: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| AppError::Config(format!("servidor de mídia: {e}")))?
            .port();
        let files: Files = Arc::default();
        let app = Router::new()
            .route("/m/{token}/{name}", get(serve))
            .with_state(Arc::clone(&files));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let verify_agent = ureq::Agent::config_builder()
            .timeout_global(Some(VERIFY_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        Ok(Arc::new(Self {
            files,
            port,
            tunnels,
            known_hosts: data_dir.join("tunnel-known-hosts"),
            verify_agent,
        }))
    }

    /// Registra os arquivos e devolve o caminho de cada um no servidor interno.
    fn register(&self, files: &[PathBuf]) -> Result<Registration, AppError> {
        let mut paths = Vec::with_capacity(files.len());
        let mut keys = Vec::with_capacity(files.len());
        let mut map = self.files.lock().unwrap_or_else(|e| e.into_inner());
        for file in files {
            let key = format!("{}/{}", random_token()?, safe_name(file));
            map.insert(key.clone(), file.clone());
            paths.push((file.clone(), format!("/m/{key}")));
            keys.push(key);
        }
        Ok(Registration {
            files: Arc::clone(&self.files),
            keys,
            paths,
        })
    }

    async fn open(&self, tunnel: Tunnel) -> Result<(Child, String), String> {
        let target = format!("127.0.0.1:{}", self.port);
        let mut command = match tunnel {
            Tunnel::Cloudflared => {
                let mut command = Command::new(find_cloudflared().ok_or("não está instalado")?);
                command.args([
                    "tunnel",
                    "--no-autoupdate",
                    "--url",
                    &format!("http://{target}"),
                ]);
                command
            }
            Tunnel::Pinggy => {
                let mut command = Command::new(ssh_program());
                command.args([
                    "-T",
                    "-p",
                    "443",
                    "-o",
                    "StrictHostKeyChecking=accept-new",
                    "-o",
                    &format!("UserKnownHostsFile={}", self.known_hosts.display()),
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ServerAliveInterval=30",
                    "-o",
                    "ExitOnForwardFailure=yes",
                    "-R",
                    &format!("0:{target}"),
                    "a.pinggy.io",
                ]);
                command
            }
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // O OpenSSH do Windows trava sem ProgramData, que o Orca não repassa ao bridge.
        if cfg!(windows) && std::env::var_os("ProgramData").is_none() {
            let data = std::env::var_os("ALLUSERSPROFILE")
                .unwrap_or_else(|| std::ffi::OsString::from(r"C:ProgramData"));
            command.env("ProgramData", data);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // sem janela de console
        let mut child = command
            .spawn()
            .map_err(|e| format!("não iniciou ({})", e.kind()))?;
        let (lines, mut rx) = mpsc::unbounded_channel();
        if let Some(out) = child.stdout.take() {
            tokio::spawn(forward_lines(out, lines.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(forward_lines(err, lines));
        }
        let mut last = String::new();
        let found = tokio::time::timeout(TUNNEL_START, async {
            while let Some(line) = rx.recv().await {
                if let Some(url) = tunnel.find_url(&line) {
                    return Some(url);
                }
                if !line.trim().is_empty() {
                    last = line.chars().take(160).collect();
                }
            }
            None
        })
        .await;
        let said = if last.is_empty() {
            String::new()
        } else {
            format!(" (última linha: {last})")
        };
        match found {
            Ok(Some(url)) => Ok((child, url)),
            Ok(None) => Err(format!("encerrou sem mostrar o endereço{said}")),
            Err(_) => Err(format!("não mostrou o endereço a tempo{said}")),
        }
    }

    /// Confere que cada link abre de fora e entrega o arquivo inteiro. O erro diz o que falhou
    /// na última tentativa.
    async fn verify(&self, urls: &[(PathBuf, String)]) -> Result<(), String> {
        let mut last = String::from("sem tentativa");
        for attempt in 0..VERIFY_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(VERIFY_PAUSE).await;
            }
            let agent = self.verify_agent.clone();
            let urls = urls.to_vec();
            let result = tokio::task::spawn_blocking(move || {
                urls.iter()
                    .try_for_each(|(file, url)| check_link(&agent, file, url))
            })
            .await
            .unwrap_or_else(|_| Err("conferência interrompida".into()));
            match result {
                Ok(()) => return Ok(()),
                Err(reason) => last = reason,
            }
        }
        Err(last)
    }
}

#[async_trait]
impl PublicMediaPort for TunnelMediaHost {
    async fn share(&self, files: &[PathBuf]) -> Result<MediaShare, AppError> {
        let registration = self.register(files)?;
        let mut tried = Vec::new();
        for tunnel in &self.tunnels {
            match self.open(*tunnel).await {
                Ok((child, base)) => {
                    let urls: Vec<(PathBuf, String)> = registration
                        .paths
                        .iter()
                        .map(|(file, path)| (file.clone(), format!("{base}{path}")))
                        .collect();
                    let checked = self.verify(&urls).await;
                    if checked.is_ok() {
                        tracing::info!(
                            tunnel = tunnel.name(),
                            files = urls.len(),
                            "arquivo local disponível por link público temporário"
                        );
                        return Ok(MediaShare::new(
                            urls,
                            Box::new((Mutex::new(child), registration)),
                        ));
                    }
                    if let Err(reason) = checked {
                        tried.push(format!("{}: o link não abriu ({reason})", tunnel.name()));
                    }
                }
                Err(reason) => tried.push(format!("{}: {reason}", tunnel.name())),
            }
        }
        let detail = if tried.is_empty() {
            "nenhum túnel ligado".to_string()
        } else {
            tried.join("; ")
        };
        Err(AppError::Instagram(format!(
            "não foi possível criar um link público para o arquivo local ({detail}). Tente de novo ou use uma URL https://"
        )))
    }
}

/// Baixa o link e confere que veio o arquivo inteiro. Conta os bytes sem guardar o corpo, e sem
/// o limite de 10 MB do `read_to_vec` do ureq, que reprovava todo vídeo maior que isso.
fn check_link(agent: &ureq::Agent, file: &Path, url: &str) -> Result<(), String> {
    let expected = std::fs::metadata(file)
        .map(|m| m.len())
        .map_err(|e| format!("não foi possível ler o arquivo: {}", e.kind()))?;
    let mut response = agent
        .get(url)
        .call()
        .map_err(|_| "não respondeu".to_string())?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let got = std::io::copy(&mut response.body_mut().as_reader(), &mut std::io::sink())
        .map_err(|_| "a resposta parou no meio".to_string())?;
    if got != expected {
        return Err(format!("entregou {got} de {expected} bytes"));
    }
    Ok(())
}

/// Arquivos registrados no servidor interno. Ao ser descartado, os links deixam de existir.
struct Registration {
    files: Files,
    keys: Vec<String>,
    paths: Vec<(PathBuf, String)>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut map = self.files.lock().unwrap_or_else(|e| e.into_inner());
        for key in &self.keys {
            map.remove(key);
        }
    }
}

async fn serve(
    State(files): State<Files>,
    UrlPath((token, name)): UrlPath<(String, String)>,
) -> Response {
    let path = files
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&format!("{token}/{name}"))
        .cloned();
    let Some(path) = path else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(CONTENT_TYPE, mime(&path))], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Repassa as linhas de saída do túnel. Continua lendo depois, para o processo não travar.
async fn forward_lines(stream: impl AsyncRead + Unpin, lines: mpsc::UnboundedSender<String>) {
    let mut reader = BufReader::new(stream).lines();
    while let Ok(Some(line)) = reader.next_line().await {
        let _ = lines.send(line);
    }
}

fn mime(path: &Path) -> &'static str {
    match extension(path).as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Nome do arquivo só com letras, números, `.`, `_` e `-` (vai na URL).
fn safe_name(path: &Path) -> String {
    let name: String = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        "arquivo".into()
    } else {
        name
    }
}

/// 128 bits aleatórios em hexadecimal: o link não dá para adivinhar.
fn random_token() -> Result<String, AppError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| AppError::Config("sem fonte de números aleatórios".into()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// `CLOUDFLARED_PATH`, o PATH ou as pastas de instalação padrão.
fn find_cloudflared() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CLOUDFLARED_PATH").map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    let exe = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(exe))
                .collect()
        })
        .unwrap_or_default();
    if cfg!(windows) {
        candidates.push(PathBuf::from(
            r"C:\Program Files (x86)\cloudflared\cloudflared.exe",
        ));
        candidates.push(PathBuf::from(
            r"C:\Program Files\cloudflared\cloudflared.exe",
        ));
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// O `ssh` do sistema (no Windows, o OpenSSH que vem com ele).
fn ssh_program() -> PathBuf {
    let windows = PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh.exe");
    if cfg!(windows) && windows.is_file() {
        windows
    } else {
        PathBuf::from("ssh")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_public_address_in_tunnel_output() {
        let cf = Tunnel::Cloudflared;
        assert_eq!(
            cf.find_url("INF |  https://besides-throw-dee.trycloudflare.com                |"),
            Some("https://besides-throw-dee.trycloudflare.com".into())
        );
        assert_eq!(cf.find_url("see https://api.trycloudflare.com/x"), None);
        assert_eq!(cf.find_url("https://developers.cloudflare.com/x"), None);

        let pg = Tunnel::Pinggy;
        assert_eq!(
            pg.find_url("https://avzds-2804-108c.free.pinggy.net"),
            Some("https://avzds-2804-108c.free.pinggy.net".into())
        );
        assert_eq!(
            pg.find_url("x https://bvvkx.run.pinggy-free.link."),
            Some("https://bvvkx.run.pinggy-free.link".into())
        );
        assert_eq!(pg.find_url("Upgrade: https://dashboard.pinggy.io"), None);
        assert_eq!(pg.find_url("sem endereço"), None);
    }

    #[test]
    fn tunnel_list_is_parsed_in_order_without_repeats() {
        assert_eq!(
            Tunnel::parse_list(" pinggy , cloudflared,pinggy").unwrap(),
            vec![Tunnel::Pinggy, Tunnel::Cloudflared]
        );
        assert!(Tunnel::parse_list("off").unwrap().is_empty());
        assert!(Tunnel::parse_list("").unwrap().is_empty());
        assert!(Tunnel::parse_list("ngrok").is_err());
        assert_eq!(Tunnel::Pinggy.name(), "pinggy");
    }

    #[test]
    fn names_tokens_and_types_are_safe() {
        assert_eq!(
            safe_name(Path::new("/x/Arte Final (1).JPG")),
            "Arte_Final__1_.JPG"
        );
        assert_eq!(safe_name(Path::new("/")), "arquivo");
        assert_eq!(mime(Path::new("a.JPG")), "image/jpeg");
        assert_eq!(mime(Path::new("a.png")), "image/png");
        assert_eq!(mime(Path::new("a.mp4")), "video/mp4");
        assert_eq!(mime(Path::new("a.mov")), "video/quicktime");
        assert_eq!(mime(Path::new("a")), "application/octet-stream");
        let a = random_token().unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, random_token().unwrap());
    }

    // Várias threads: o teste faz GETs bloqueantes enquanto o servidor responde no runtime.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn serves_only_registered_files_until_released() {
        let dir = std::env::temp_dir().join(format!("media-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("arte.jpg");
        std::fs::write(&file, b"\xFF\xD8\xFFjpeg").unwrap();
        let host = TunnelMediaHost::start(&dir, Vec::new()).await.unwrap();
        let registration = host.register(std::slice::from_ref(&file)).unwrap();
        let local = format!("http://127.0.0.1:{}{}", host.port, registration.paths[0].1);
        let urls = vec![(file.clone(), local.clone())];
        assert_eq!(host.verify(&urls).await, Ok(()));

        // Vídeo maior que 10 MB (o limite padrão do ureq para ler o corpo inteiro).
        let video = dir.join("reel.mp4");
        std::fs::write(&video, vec![7u8; 12 * 1024 * 1024 + 3]).unwrap();
        let big = host.register(std::slice::from_ref(&video)).unwrap();
        let big_url = format!("http://127.0.0.1:{}{}", host.port, big.paths[0].1);
        assert_eq!(host.verify(&[(video.clone(), big_url)]).await, Ok(()));
        drop(big);

        let body = reqwest_like_get(&local);
        assert_eq!(body.as_deref(), Some(&b"\xFF\xD8\xFFjpeg"[..]));
        let other = format!("http://127.0.0.1:{}/m/abc/arte.jpg", host.port);
        assert_eq!(reqwest_like_get(&other), None);

        drop(registration);
        assert_eq!(reqwest_like_get(&local), None);

        // Sem túnel ligado, compartilhar falha com motivo claro.
        let error = match host.share(&[file]).await {
            Ok(_) => panic!("não devia compartilhar sem túnel"),
            Err(e) => e.to_string(),
        };
        assert!(error.contains("nenhum túnel ligado"), "{error}");
    }

    fn reqwest_like_get(url: &str) -> Option<Vec<u8>> {
        let url = url.to_string();
        std::thread::spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build()
                .into();
            let mut response = agent.get(&url).call().ok()?;
            (response.status() == 200).then(|| response.body_mut().read_to_vec().ok())?
        })
        .join()
        .unwrap()
    }

    /// Abre um túnel de verdade (rede). Rode com `cargo test -- --ignored live_tunnel`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "abre um túnel público de verdade"]
    async fn live_tunnel_shares_a_local_file() {
        let dir = std::env::temp_dir().join(format!("media-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("teste.jpg");
        std::fs::write(&file, vec![0xFFu8; 50_000]).unwrap();
        let host = TunnelMediaHost::start(&dir, vec![Tunnel::Cloudflared, Tunnel::Pinggy])
            .await
            .unwrap();
        let share = match host.share(std::slice::from_ref(&file)).await {
            Ok(share) => share,
            Err(e) => panic!("{e}"),
        };
        let url = share.url_for(&file).unwrap().to_string();
        eprintln!("link público: {}", url.split("/m/").next().unwrap());
        assert_eq!(reqwest_like_get(&url).map(|b| b.len()), Some(50_000));
        drop(share);
        assert_eq!(reqwest_like_get(&url), None);
    }
}
