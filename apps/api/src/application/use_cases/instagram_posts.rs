//! Posts do Instagram: agenda, edita, cancela e publica na hora marcada.
//!
//! Publicar é um fluxo de três passos na API da Meta: criar o contêiner da mídia, esperar o
//! Instagram processar (vídeos demoram) e publicar o contêiner. O agendador roda no bridge: a
//! API do Instagram não agenda sozinha.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::application::ports::{
    ApprovalPort, InstagramPort, MediaShare, PostRepository, PublicMediaPort,
};
use crate::domain::instagram::{
    Approval, ContainerRequest, ContainerState, InstagramAccount, MediaItem, Post, PostKind,
    PostStatus, Source, validate, validate_cover,
};

/// De quanto em quanto tempo o agendador olha a fila, se nada o acordar antes.
pub const TICK: Duration = Duration::from_secs(30);
/// Quantas vezes perguntar se a mídia terminou de processar antes de desistir.
const MAX_POLLS: u32 = 60;
/// Uma data até este tanto no passado vale como "agora" (relógios um pouco fora).
const PAST_TOLERANCE_SECS: i64 = 120;
/// Quantos posts terminados (publicados, com falha ou cancelados) ficam no histórico.
const KEEP_FINISHED: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostError {
    Invalid(String),
    /// O canal está ligado, mas falta o token.
    NotConfigured,
    NotFound,
    /// O post não está num estado que permita a ação.
    Conflict(String),
    Storage(String),
    /// A API do Instagram recusou ou não respondeu.
    Remote(String),
}

impl fmt::Display for PostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message)
            | Self::Conflict(message)
            | Self::Storage(message)
            | Self::Remote(message) => {
                write!(f, "{message}")
            }
            Self::NotConfigured => write!(
                f,
                "Instagram sem token: salve o token da conta no painel do plugin"
            ),
            Self::NotFound => write!(f, "post não encontrado"),
        }
    }
}

/// Um post novo.
#[derive(Debug, Clone)]
pub struct NewPost {
    pub kind: PostKind,
    pub media: Vec<MediaItem>,
    pub caption: String,
    /// Ausente: publicar agora.
    pub scheduled_at: Option<i64>,
    /// Capa do reel: caminho completo de um JPEG 1080x1920 nesta máquina.
    pub cover: Option<String>,
}

/// Mudanças num post ainda agendado. Campo ausente fica como está.
#[derive(Debug, Clone, Default)]
pub struct PostChanges {
    pub caption: Option<String>,
    pub scheduled_at: Option<i64>,
    pub media: Option<Vec<MediaItem>>,
    /// Nova capa do reel; texto vazio tira a capa.
    pub cover: Option<String>,
}

pub struct InstagramPostsUseCase<P: InstagramPort, R: PostRepository> {
    api: Arc<P>,
    repo: R,
    posts: Mutex<Vec<Post>>,
    /// Pausa entre as perguntas de "a mídia já está pronta?".
    poll: Duration,
    /// Acorda o agendador quando entra um post para agora.
    wake: Notify,
    /// Uma rodada de publicação por vez.
    running: tokio::sync::Mutex<()>,
    seq: AtomicU64,
    /// Entrega fotos locais numa URL pública na hora de publicar. Sem ele, foto local falha.
    media_host: Option<Arc<dyn PublicMediaPort>>,
    /// Pedido de permissão antes de publicar e com quanta antecedência (segundos). Ligado, só
    /// sai post aprovado.
    approval: Option<(Arc<dyn ApprovalPort>, i64)>,
}

impl<P: InstagramPort, R: PostRepository> InstagramPostsUseCase<P, R> {
    /// Carrega os posts salvos. Um post que estava publicando quando o bridge parou vira falha:
    /// pode ter saído ou não, e publicar de novo sozinho poderia duplicar.
    pub fn new(api: Arc<P>, repo: R, poll: Duration) -> Self {
        let mut posts = repo.load();
        let mut interrupted = false;
        for post in &mut posts {
            if post.status == PostStatus::Publishing {
                post.status = PostStatus::Failed {
                    error: "o bridge parou no meio da publicação: confira no Instagram antes de publicar de novo".into(),
                };
                interrupted = true;
            }
        }
        if interrupted && let Err(e) = repo.save(&posts) {
            tracing::warn!("não foi possível gravar os posts: {e}");
        }
        Self {
            api,
            repo,
            posts: Mutex::new(posts),
            poll,
            wake: Notify::new(),
            running: tokio::sync::Mutex::new(()),
            seq: AtomicU64::new(0),
            media_host: None,
            approval: None,
        }
    }

    /// Liga a aprovação: `lead_secs` antes do horário, pede permissão; sem ela, não publica.
    pub fn with_approval(mut self, port: Arc<dyn ApprovalPort>, lead_secs: i64) -> Self {
        self.approval = Some((port, lead_secs));
        self
    }

    pub fn requires_approval(&self) -> bool {
        self.approval.is_some()
    }

    /// Liga a entrega de fotos locais (arquivo desta máquina) por URL pública temporária.
    pub fn with_media_host(mut self, host: Arc<dyn PublicMediaPort>) -> Self {
        self.media_host = Some(host);
        self
    }

    pub fn configured(&self) -> bool {
        self.api.configured()
    }

    /// Conta ligada ao token e a cota de publicação.
    pub async fn account(&self) -> Result<InstagramAccount, PostError> {
        if !self.api.configured() {
            return Err(PostError::NotConfigured);
        }
        self.api
            .account()
            .await
            .map_err(|e| PostError::Remote(e.to_string()))
    }

    /// Todos os posts, do mais novo para o mais antigo.
    pub fn list(&self) -> Vec<Post> {
        let mut posts = self.lock().clone();
        posts.sort_by(|a, b| b.scheduled_at.cmp(&a.scheduled_at).then(b.id.cmp(&a.id)));
        posts
    }

    pub fn get(&self, id: &str) -> Result<Post, PostError> {
        self.lock()
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or(PostError::NotFound)
    }

    /// Agenda um post (ou põe para agora). `now` em segundos Unix.
    pub fn create(&self, new: NewPost, now: i64) -> Result<Post, PostError> {
        if !self.api.configured() {
            return Err(PostError::NotConfigured);
        }
        let caption = new.caption.trim().to_string();
        validate(new.kind, &new.media, &caption).map_err(PostError::Invalid)?;
        let cover = clean_cover(new.cover);
        validate_cover(new.kind, cover.as_deref()).map_err(PostError::Invalid)?;
        let scheduled_at = when(new.scheduled_at, now)?;
        let post = Post {
            id: self.next_id(now),
            kind: new.kind,
            media: new.media,
            caption,
            scheduled_at,
            created_at: now,
            status: PostStatus::Scheduled,
            approval: Approval::default(),
            approval_requested_at: None,
            cover,
            cover_error: None,
        };
        let mut posts = self.lock();
        posts.push(post.clone());
        if let Err(e) = self.persist(&mut posts) {
            // Não gravou: o post não pode sair depois como se tivesse sido aceito.
            posts.retain(|p| p.id != post.id);
            return Err(e);
        }
        drop(posts);
        if scheduled_at <= now {
            self.wake.notify_one();
        }
        Ok(post)
    }

    /// Muda legenda, mídia ou data de um post ainda agendado.
    pub fn update(&self, id: &str, changes: PostChanges, now: i64) -> Result<Post, PostError> {
        let mut posts = self.lock();
        let post = posts
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(PostError::NotFound)?;
        if post.status != PostStatus::Scheduled {
            return Err(PostError::Conflict(
                "só dá para mudar um post que ainda está agendado".into(),
            ));
        }
        let caption = changes
            .caption
            .map(|c| c.trim().to_string())
            .unwrap_or_else(|| post.caption.clone());
        let media = changes.media.unwrap_or_else(|| post.media.clone());
        validate(post.kind, &media, &caption).map_err(PostError::Invalid)?;
        let cover = match changes.cover {
            Some(cover) => clean_cover(Some(cover)),
            None => post.cover.clone(),
        };
        validate_cover(post.kind, cover.as_deref()).map_err(PostError::Invalid)?;
        let scheduled_at = match changes.scheduled_at {
            Some(at) => when(Some(at), now)?,
            None => post.scheduled_at,
        };
        post.caption = caption;
        post.media = media;
        post.cover = cover;
        post.scheduled_at = scheduled_at;
        // Mudou depois de aprovado: precisa de nova permissão.
        post.approval = Approval::Pending;
        post.approval_requested_at = None;
        let updated = post.clone();
        self.persist(&mut posts)?;
        drop(posts);
        if scheduled_at <= now {
            self.wake.notify_one();
        }
        Ok(updated)
    }

    /// Cancela um post agendado. Publicado não volta: apague pelo Instagram.
    pub fn cancel(&self, id: &str) -> Result<Post, PostError> {
        self.transition(id, |status| match status {
            PostStatus::Scheduled => Ok(PostStatus::Cancelled),
            _ => Err("só dá para cancelar um post agendado".into()),
        })
    }

    /// Publica já um post agendado, ou tenta de novo um que falhou.
    pub fn publish_now(&self, id: &str, now: i64) -> Result<Post, PostError> {
        if !self.api.configured() {
            return Err(PostError::NotConfigured);
        }
        let post = self.transition(id, |status| match status {
            PostStatus::Scheduled | PostStatus::Failed { .. } => Ok(PostStatus::Scheduled),
            _ => Err("só dá para publicar um post agendado ou que falhou".into()),
        })?;
        let mut posts = self.lock();
        if let Some(p) = posts.iter_mut().find(|p| p.id == id) {
            p.scheduled_at = p.scheduled_at.min(now);
            // Clicar em "publicar já" no painel é a permissão.
            if !matches!(p.approval, Approval::Approved { .. }) {
                p.approval = Approval::Approved {
                    by: "painel".into(),
                    at: now,
                };
            }
        }
        self.persist(&mut posts)?;
        let updated = posts.iter().find(|p| p.id == id).cloned().unwrap_or(post);
        drop(posts);
        self.wake.notify_one();
        Ok(updated)
    }

    /// Dá permissão para publicar. Se o horário já passou, sai em seguida.
    pub fn approve(&self, id: &str, by: &str, now: i64) -> Result<Post, PostError> {
        let mut posts = self.lock();
        let post = posts
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(PostError::NotFound)?;
        if post.status != PostStatus::Scheduled {
            return Err(PostError::Conflict(
                "esse post não está mais esperando aprovação".into(),
            ));
        }
        if let Approval::Approved { .. } = post.approval {
            return Ok(post.clone());
        }
        post.approval = Approval::Approved {
            by: by.to_string(),
            at: now,
        };
        let updated = post.clone();
        self.persist(&mut posts)?;
        drop(posts);
        tracing::info!(id, by, "post do Instagram aprovado");
        self.wake.notify_one();
        Ok(updated)
    }

    /// Recusa a publicação: o post é cancelado. O motivo pode vir depois, com `reject_reason`.
    pub fn reject(&self, id: &str, by: &str, now: i64) -> Result<Post, PostError> {
        let mut posts = self.lock();
        let post = posts
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(PostError::NotFound)?;
        if post.status != PostStatus::Scheduled {
            return Err(PostError::Conflict(
                "esse post não está mais esperando aprovação".into(),
            ));
        }
        post.status = PostStatus::Cancelled;
        post.approval = Approval::Rejected {
            by: by.to_string(),
            at: now,
            reason: None,
        };
        let updated = post.clone();
        self.persist(&mut posts)?;
        tracing::info!(id, by, "post do Instagram recusado");
        Ok(updated)
    }

    /// Anota o motivo de uma recusa.
    pub fn reject_reason(&self, id: &str, text: &str) -> Result<Post, PostError> {
        let mut posts = self.lock();
        let post = posts
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(PostError::NotFound)?;
        let Approval::Rejected { reason, .. } = &mut post.approval else {
            return Err(PostError::Conflict("esse post não foi recusado".into()));
        };
        *reason = Some(text.trim().to_string());
        let updated = post.clone();
        self.persist(&mut posts)?;
        Ok(updated)
    }

    /// Pede a aprovação já, sem esperar a antecedência configurada (o post foi pedido agora,
    /// e quem pediu quer ver a prévia). Sem aprovação ligada, não faz nada. Se o envio falhar,
    /// o agendador tenta de novo na hora de sempre.
    pub async fn request_approval_now(&self, id: &str, now: i64) -> Result<(), PostError> {
        let Some((port, _)) = &self.approval else {
            return Ok(());
        };
        let post = {
            let mut posts = self.lock();
            let post = posts
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or(PostError::NotFound)?;
            if post.status != PostStatus::Scheduled
                || post.approval != Approval::Pending
                || post.approval_requested_at.is_some()
            {
                return Ok(());
            }
            post.approval_requested_at = Some(now);
            let post = post.clone();
            self.persist(&mut posts)?;
            post
        };
        if let Err(e) = port.request(&post).await {
            tracing::warn!(id, "pedido de aprovação falhou: {e}");
            let mut posts = self.lock();
            if let Some(p) = posts.iter_mut().find(|p| p.id == id) {
                p.approval_requested_at = None;
            }
            return Err(PostError::Remote(e.to_string()));
        }
        tracing::info!(id, "pedido de aprovação enviado");
        Ok(())
    }

    /// Manda o pedido de aprovação dos posts que vão sair em breve (uma vez por post). Uma falha
    /// no envio tenta de novo na próxima volta do agendador.
    pub async fn request_approvals(&self, now: i64) {
        let Some((port, lead)) = &self.approval else {
            return;
        };
        let due: Vec<Post> = {
            let mut posts = self.lock();
            let mut due = Vec::new();
            for post in posts.iter_mut() {
                if post.status == PostStatus::Scheduled
                    && post.approval == Approval::Pending
                    && post.approval_requested_at.is_none()
                    && post.scheduled_at - lead <= now
                {
                    post.approval_requested_at = Some(now);
                    due.push(post.clone());
                }
            }
            if !due.is_empty()
                && let Err(e) = self.persist(&mut posts)
            {
                tracing::warn!("{e}");
            }
            due
        };
        for post in due {
            match port.request(&post).await {
                Ok(()) => tracing::info!(id = %post.id, "pedido de aprovação enviado"),
                Err(e) => {
                    tracing::warn!(id = %post.id, "pedido de aprovação falhou: {e}");
                    let mut posts = self.lock();
                    if let Some(p) = posts.iter_mut().find(|p| p.id == post.id) {
                        p.approval_requested_at = None;
                    }
                }
            }
        }
    }

    /// Publica os posts cuja hora chegou, em ordem. Devolve quantos foram tentados.
    pub async fn run_due(&self, now: i64) -> usize {
        let _turn = self.running.lock().await;
        if !self.api.configured() {
            return 0;
        }
        let mut due: Vec<Post> = self
            .lock()
            .iter()
            .filter(|p| p.status == PostStatus::Scheduled && p.scheduled_at <= now)
            .filter(|p| self.approval.is_none() || matches!(p.approval, Approval::Approved { .. }))
            .cloned()
            .collect();
        due.sort_by_key(|p| p.scheduled_at);
        for post in &due {
            self.set_status(&post.id, PostStatus::Publishing);
            let status = match self.publish(post).await {
                Ok((media_id, permalink)) => {
                    tracing::info!(id = %post.id, media_id = %media_id, "post publicado no Instagram");
                    PostStatus::Published {
                        media_id,
                        permalink,
                        published_at: now,
                    }
                }
                Err(error) => {
                    tracing::warn!(id = %post.id, "post do Instagram falhou: {error}");
                    PostStatus::Failed { error }
                }
            };
            self.set_status(&post.id, status);
        }
        due.len()
    }

    /// Agendador: publica o que venceu a cada `TICK` ou quando um post entra para agora, e
    /// renova o token quando estiver na hora. `clock` dá a hora em segundos Unix.
    pub async fn run(self: Arc<Self>, clock: fn() -> i64) {
        loop {
            let now = clock();
            if self.api.configured()
                && let Err(e) = self.api.refresh_token(now).await
            {
                tracing::warn!("não foi possível renovar o token do Instagram: {e}");
            }
            self.request_approvals(now).await;
            self.run_due(now).await;
            tokio::select! {
                () = tokio::time::sleep(TICK) => {}
                () = self.wake.notified() => {}
            }
        }
    }

    async fn publish(&self, post: &Post) -> Result<(String, Option<String>), String> {
        let caption = (!post.caption.is_empty()).then(|| post.caption.clone());
        // Arquivos locais vão por URL pública; o acesso fica aberto até o fim desta publicação.
        let (share, cover_error) = self.share_local_media(post).await?;
        if let Some(reason) = &cover_error {
            tracing::warn!(id = %post.id, "reel vai sem capa: {reason}");
        }
        self.set_cover_error(&post.id, cover_error);
        let first = &post.media[0];
        let request = match post.kind {
            PostKind::Image => ContainerRequest::Image {
                url: photo_url(first, share.as_ref())?,
                caption,
                carousel_item: false,
            },
            PostKind::Reel => ContainerRequest::Reel {
                source: video_source(first, share.as_ref()),
                caption,
                cover_url: cover_path(post)
                    .and_then(|path| share.as_ref()?.url_for(&path))
                    .map(str::to_string),
            },
            PostKind::Story => ContainerRequest::Story {
                source: if first.video {
                    video_source(first, share.as_ref())
                } else {
                    Source::Url(photo_url(first, share.as_ref())?)
                },
                video: first.video,
            },
            PostKind::Carousel => {
                let mut children = Vec::with_capacity(post.media.len());
                for item in &post.media {
                    let child = if item.video {
                        ContainerRequest::CarouselVideo {
                            source: video_source(item, share.as_ref()),
                        }
                    } else {
                        ContainerRequest::Image {
                            url: photo_url(item, share.as_ref())?,
                            caption: None,
                            carousel_item: true,
                        }
                    };
                    let id = self.container(&child).await?;
                    self.wait_ready(&id).await?;
                    children.push(id);
                }
                ContainerRequest::Carousel { children, caption }
            }
        };
        let container = self.container(&request).await?;
        self.wait_ready(&container).await?;
        let media_id = self
            .api
            .publish(&container)
            .await
            .map_err(|e| e.to_string())?;
        drop(share);
        // Sem o link, o post já saiu: não é falha.
        let permalink = self.api.permalink(&media_id).await.ok().flatten();
        Ok((media_id, permalink))
    }

    /// Abre o acesso público aos arquivos locais do post (fotos e vídeos). `None` quando todos
    /// são URLs. Foto local só sai por URL pública: sem ela, é erro. Vídeo local prefere a URL
    /// (`video_url`), porque o envio direto à Meta (`rupload`) recusa vídeos com
    /// `ProcessingFailedError` sem guardar nenhum byte; sem link, o vídeo vai pelo envio direto.
    ///
    /// A capa do reel vai no mesmo túnel, com a mesma conferência do link. Sem link para ela, o
    /// reel sai sem capa: o segundo valor diz por quê, e o vídeo tenta o túnel de novo sozinho.
    async fn share_local_media(
        &self,
        post: &Post,
    ) -> Result<(Option<MediaShare>, Option<String>), String> {
        let local = |video: bool| -> Vec<PathBuf> {
            post.media
                .iter()
                .filter(|item| item.video == video)
                .filter_map(|item| item.local_path().map(Path::to_path_buf))
                .collect()
        };
        let photos = local(false);
        let videos = local(true);
        let cover = cover_path(post);
        let media: Vec<PathBuf> = photos.iter().chain(&videos).cloned().collect();
        if media.is_empty() && cover.is_none() {
            return Ok((None, None));
        }
        let Some(host) = self.media_host.as_ref() else {
            if !photos.is_empty() {
                return Err(
                    "foto local precisa de URL pública, e a entrega de arquivos locais está desligada"
                        .into(),
                );
            }
            let cover_error = cover.map(|_| {
                "a capa precisa de link público, e a entrega de arquivos locais está desligada"
                    .to_string()
            });
            return Ok((None, cover_error));
        };
        let mut cover_error = None;
        if let Some(cover) = cover {
            let mut files = media.clone();
            files.push(cover);
            match host.share(&files).await {
                Ok(share) => return Ok((Some(share), None)),
                Err(e) => cover_error = Some(format!("sem link público para a capa: {e}")),
            }
            if media.is_empty() {
                return Ok((None, cover_error));
            }
        }
        match host.share(&media).await {
            Ok(share) => Ok((Some(share), cover_error)),
            Err(e) if photos.is_empty() => {
                tracing::warn!("sem link público para o vídeo; vai pelo envio direto à Meta: {e}");
                Ok((None, cover_error))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Anota no post por que a capa não foi (ou limpa, numa nova tentativa que deu certo).
    fn set_cover_error(&self, id: &str, cover_error: Option<String>) {
        let mut posts = self.lock();
        let Some(post) = posts.iter_mut().find(|p| p.id == id) else {
            return;
        };
        if post.cover_error == cover_error {
            return;
        }
        post.cover_error = cover_error;
        if let Err(e) = self.persist(&mut posts) {
            tracing::warn!("{e}");
        }
    }

    async fn container(&self, request: &ContainerRequest) -> Result<String, String> {
        self.api
            .create_container(request)
            .await
            .map_err(|e| e.to_string())
    }

    /// Espera o Instagram terminar de processar a mídia.
    async fn wait_ready(&self, id: &str) -> Result<(), String> {
        for _ in 0..MAX_POLLS {
            match self
                .api
                .container_state(id)
                .await
                .map_err(|e| e.to_string())?
            {
                ContainerState::Finished | ContainerState::Published => return Ok(()),
                ContainerState::InProgress => tokio::time::sleep(self.poll).await,
                ContainerState::Expired => {
                    return Err("o Instagram descartou a mídia antes de publicar (expirou)".into());
                }
                ContainerState::Error(detail) => {
                    return Err(format!("o Instagram recusou a mídia: {detail}"));
                }
            }
        }
        Err("o Instagram não terminou de processar a mídia a tempo".into())
    }

    fn transition(
        &self,
        id: &str,
        next: impl FnOnce(&PostStatus) -> Result<PostStatus, String>,
    ) -> Result<Post, PostError> {
        let mut posts = self.lock();
        let post = posts
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(PostError::NotFound)?;
        post.status = next(&post.status).map_err(PostError::Conflict)?;
        let updated = post.clone();
        self.persist(&mut posts)?;
        Ok(updated)
    }

    fn set_status(&self, id: &str, status: PostStatus) {
        let mut posts = self.lock();
        if let Some(post) = posts.iter_mut().find(|p| p.id == id) {
            post.status = status;
        }
        if let Err(e) = self.persist(&mut posts) {
            tracing::warn!("{e}");
        }
    }

    /// Grava a lista, deixando só os `KEEP_FINISHED` terminados mais recentes.
    fn persist(&self, posts: &mut Vec<Post>) -> Result<(), PostError> {
        let finished = posts.iter().filter(|p| is_finished(&p.status)).count();
        if finished > KEEP_FINISHED {
            let mut drop_ids: Vec<(i64, String)> = posts
                .iter()
                .filter(|p| is_finished(&p.status))
                .map(|p| (p.scheduled_at, p.id.clone()))
                .collect();
            drop_ids.sort();
            drop_ids.truncate(finished - KEEP_FINISHED);
            posts.retain(|p| !drop_ids.iter().any(|(_, id)| *id == p.id));
        }
        self.repo
            .save(posts)
            .map_err(|e| PostError::Storage(format!("não foi possível gravar os posts: {e}")))
    }

    fn next_id(&self, now: i64) -> String {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        format!("ig{now:x}{seq:03x}")
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Post>> {
        self.posts.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// URL de uma foto: a própria, ou o link público do arquivo local.
fn photo_url(item: &MediaItem, share: Option<&MediaShare>) -> Result<String, String> {
    match item.local_path() {
        None => Ok(item.url.clone()),
        Some(path) => share
            .and_then(|s| s.url_for(path))
            .map(str::to_string)
            .ok_or_else(|| format!("sem link público para {}", path.display())),
    }
}

/// Vídeo com URL vai pela URL; vídeo local, pelo link público quando houver, senão direto
/// para a Meta.
fn video_source(item: &MediaItem, share: Option<&MediaShare>) -> Source {
    match item.local_path() {
        Some(path) => match share.and_then(|s| s.url_for(path)) {
            Some(url) => Source::Url(url.to_string()),
            None => Source::File(path.to_path_buf()),
        },
        None => Source::Url(item.url.clone()),
    }
}

/// Arquivo da capa, quando o post é reel e tem capa.
fn cover_path(post: &Post) -> Option<PathBuf> {
    (post.kind == PostKind::Reel)
        .then_some(post.cover.as_deref())
        .flatten()
        .map(PathBuf::from)
}

/// Capa sem espaços nas pontas; texto vazio é sem capa.
fn clean_cover(cover: Option<String>) -> Option<String> {
    cover
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
}

fn is_finished(status: &PostStatus) -> bool {
    matches!(
        status,
        PostStatus::Published { .. } | PostStatus::Failed { .. } | PostStatus::Cancelled
    )
}

/// Hora de publicar: ausente é agora; muito no passado é erro.
fn when(at: Option<i64>, now: i64) -> Result<i64, PostError> {
    match at {
        None => Ok(now),
        Some(at) if at < now - PAST_TOLERANCE_SECS => {
            Err(PostError::Invalid("a data de publicação já passou".into()))
        }
        Some(at) => Ok(at.max(now)),
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::application::error::AppError;

    #[derive(Default)]
    struct FakeApi {
        unconfigured: bool,
        /// Estados devolvidos em ordem para cada pergunta; vazio = pronto.
        states: Mutex<Vec<ContainerState>>,
        fail_publish: bool,
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl InstagramPort for FakeApi {
        fn configured(&self) -> bool {
            !self.unconfigured
        }

        async fn account(&self) -> Result<InstagramAccount, AppError> {
            Err(AppError::Instagram("não usado".into()))
        }

        async fn create_container(&self, request: &ContainerRequest) -> Result<String, AppError> {
            let mut calls = self.calls.lock().unwrap();
            calls.push(format!("{request:?}"));
            Ok(format!("C{}", calls.len()))
        }

        async fn container_state(&self, _id: &str) -> Result<ContainerState, AppError> {
            let mut states = self.states.lock().unwrap();
            Ok(if states.is_empty() {
                ContainerState::Finished
            } else {
                states.remove(0)
            })
        }

        async fn publish(&self, container_id: &str) -> Result<String, AppError> {
            if self.fail_publish {
                return Err(AppError::Instagram("limite de publicação".into()));
            }
            self.calls
                .lock()
                .unwrap()
                .push(format!("publish {container_id}"));
            Ok("MEDIA".into())
        }

        async fn permalink(&self, _media_id: &str) -> Result<Option<String>, AppError> {
            Ok(Some("https://instagram.com/p/x".into()))
        }
    }

    #[derive(Default)]
    struct MemoryRepo {
        saved: Mutex<Vec<Post>>,
        fail: bool,
    }

    impl PostRepository for Arc<MemoryRepo> {
        fn load(&self) -> Vec<Post> {
            self.saved.lock().unwrap().clone()
        }

        fn save(&self, posts: &[Post]) -> Result<(), AppError> {
            if self.fail {
                return Err(AppError::Config("disco cheio".into()));
            }
            *self.saved.lock().unwrap() = posts.to_vec();
            Ok(())
        }
    }

    fn photo() -> Vec<MediaItem> {
        vec![MediaItem {
            url: "https://x/a.jpg".into(),
            video: false,
        }]
    }

    fn new_post(scheduled_at: Option<i64>) -> NewPost {
        NewPost {
            kind: PostKind::Image,
            media: photo(),
            caption: " oi ".into(),
            scheduled_at,
            cover: None,
        }
    }

    fn setup(
        api: FakeApi,
    ) -> (
        Arc<FakeApi>,
        Arc<MemoryRepo>,
        InstagramPostsUseCase<FakeApi, Arc<MemoryRepo>>,
    ) {
        let api = Arc::new(api);
        let repo = Arc::new(MemoryRepo::default());
        let posts = InstagramPostsUseCase::new(Arc::clone(&api), Arc::clone(&repo), Duration::ZERO);
        (api, repo, posts)
    }

    #[tokio::test]
    async fn schedules_and_publishes_when_due() {
        let (api, repo, posts) = setup(FakeApi::default());
        let post = posts.create(new_post(Some(1000)), 100).unwrap();
        assert_eq!(post.caption, "oi");
        assert_eq!(post.status, PostStatus::Scheduled);
        assert_eq!(repo.saved.lock().unwrap().len(), 1);

        assert_eq!(posts.run_due(999).await, 0);
        assert_eq!(posts.run_due(1000).await, 1);
        let done = posts.get(&post.id).unwrap();
        assert_eq!(
            done.status,
            PostStatus::Published {
                media_id: "MEDIA".into(),
                permalink: Some("https://instagram.com/p/x".into()),
                published_at: 1000,
            }
        );
        let calls = api.calls.lock().unwrap();
        assert!(calls[0].contains("caption: Some(\"oi\")"), "{calls:?}");
        assert_eq!(calls[1], "publish C1");
    }

    #[tokio::test]
    async fn carousel_creates_children_then_the_parent() {
        let (api, _repo, posts) = setup(FakeApi::default());
        let media = vec![
            MediaItem {
                url: "https://x/a.jpg".into(),
                video: false,
            },
            MediaItem {
                url: "https://x/v.mp4".into(),
                video: true,
            },
        ];
        posts
            .create(
                NewPost {
                    kind: PostKind::Carousel,
                    media,
                    caption: "álbum".into(),
                    scheduled_at: None,
                    cover: None,
                },
                50,
            )
            .unwrap();
        posts.run_due(50).await;
        let calls = api.calls.lock().unwrap();
        assert!(calls[0].contains("carousel_item: true"));
        assert!(calls[1].starts_with("CarouselVideo"));
        assert!(calls[2].contains("children: [\"C1\", \"C2\"]"), "{calls:?}");
        assert_eq!(calls[3], "publish C3");
    }

    #[tokio::test]
    async fn reels_and_stories_use_their_own_containers() {
        let (api, _repo, posts) = setup(FakeApi::default());
        let video = vec![MediaItem {
            url: "https://x/v.mp4".into(),
            video: true,
        }];
        posts
            .create(
                NewPost {
                    kind: PostKind::Reel,
                    media: video.clone(),
                    caption: String::new(),
                    scheduled_at: None,
                    cover: None,
                },
                10,
            )
            .unwrap();
        posts
            .create(
                NewPost {
                    kind: PostKind::Story,
                    media: video,
                    caption: String::new(),
                    scheduled_at: Some(11),
                    cover: None,
                },
                10,
            )
            .unwrap();
        assert_eq!(posts.run_due(11).await, 2);
        let calls = api.calls.lock().unwrap();
        assert!(calls[0].starts_with("Reel") && calls[0].contains("caption: None"));
        assert!(calls[2].starts_with("Story") && calls[2].contains("video: true"));
    }

    #[tokio::test]
    async fn waits_for_processing_and_reports_failures() {
        let (_api, _repo, posts) = setup(FakeApi {
            states: Mutex::new(vec![
                ContainerState::InProgress,
                ContainerState::Error("formato não suportado".into()),
            ]),
            ..FakeApi::default()
        });
        let post = posts.create(new_post(None), 5).unwrap();
        posts.run_due(5).await;
        match posts.get(&post.id).unwrap().status {
            PostStatus::Failed { error } => assert!(error.contains("formato não suportado")),
            other => panic!("{other:?}"),
        }

        let (_api, _repo, expired) = setup(FakeApi {
            states: Mutex::new(vec![ContainerState::Expired]),
            ..FakeApi::default()
        });
        let post = expired.create(new_post(None), 5).unwrap();
        expired.run_due(5).await;
        assert!(matches!(
            expired.get(&post.id).unwrap().status,
            PostStatus::Failed { error } if error.contains("expirou")
        ));

        let (_api, _repo, slow) = setup(FakeApi {
            states: Mutex::new(vec![ContainerState::InProgress; MAX_POLLS as usize]),
            ..FakeApi::default()
        });
        let post = slow.create(new_post(None), 5).unwrap();
        slow.run_due(5).await;
        assert!(matches!(
            slow.get(&post.id).unwrap().status,
            PostStatus::Failed { error } if error.contains("a tempo")
        ));

        let (_api, _repo, refused) = setup(FakeApi {
            fail_publish: true,
            ..FakeApi::default()
        });
        let post = refused.create(new_post(None), 5).unwrap();
        refused.run_due(5).await;
        assert!(matches!(
            refused.get(&post.id).unwrap().status,
            PostStatus::Failed { error } if error.contains("limite de publicação")
        ));
        // Falhou: dá para tentar de novo.
        let again = refused.publish_now(&post.id, 6).unwrap();
        assert_eq!(again.status, PostStatus::Scheduled);
        assert_eq!(again.scheduled_at, 5);
    }

    #[tokio::test]
    async fn edits_and_cancels_only_scheduled_posts() {
        let (_api, _repo, posts) = setup(FakeApi::default());
        let post = posts.create(new_post(Some(500)), 100).unwrap();
        let changed = posts
            .update(
                &post.id,
                PostChanges {
                    caption: Some("nova".into()),
                    scheduled_at: Some(600),
                    media: None,
                    cover: None,
                },
                100,
            )
            .unwrap();
        assert_eq!(changed.caption, "nova");
        assert_eq!(changed.scheduled_at, 600);
        let kept = posts.update(&post.id, PostChanges::default(), 100).unwrap();
        assert_eq!(kept.scheduled_at, 600);
        assert!(matches!(
            posts.update(
                &post.id,
                PostChanges {
                    scheduled_at: Some(1),
                    ..PostChanges::default()
                },
                1000
            ),
            Err(PostError::Invalid(_))
        ));
        assert!(matches!(
            posts.update(
                &post.id,
                PostChanges {
                    media: Some(Vec::new()),
                    ..PostChanges::default()
                },
                100
            ),
            Err(PostError::Invalid(_))
        ));
        // Mudar a data para agora acorda o agendador.
        posts
            .update(
                &post.id,
                PostChanges {
                    scheduled_at: Some(100),
                    ..PostChanges::default()
                },
                100,
            )
            .unwrap();

        let cancelled = posts.cancel(&post.id).unwrap();
        assert_eq!(cancelled.status, PostStatus::Cancelled);
        assert!(matches!(
            posts.cancel(&post.id),
            Err(PostError::Conflict(_))
        ));
        assert!(matches!(
            posts.update(&post.id, PostChanges::default(), 100),
            Err(PostError::Conflict(_))
        ));
        assert!(matches!(
            posts.publish_now(&post.id, 100),
            Err(PostError::Conflict(_))
        ));
        assert_eq!(posts.cancel("nada"), Err(PostError::NotFound));
        assert!(matches!(
            posts.update("nada", PostChanges::default(), 1),
            Err(PostError::NotFound)
        ));
        assert_eq!(posts.get("nada"), Err(PostError::NotFound));
        assert_eq!(posts.run_due(10_000).await, 0);
    }

    #[tokio::test]
    async fn refuses_without_token_bad_posts_and_past_dates() {
        let (_api, _repo, offline) = setup(FakeApi {
            unconfigured: true,
            ..FakeApi::default()
        });
        assert!(!offline.configured());
        assert_eq!(
            offline.create(new_post(None), 1).unwrap_err(),
            PostError::NotConfigured
        );
        assert_eq!(
            offline.publish_now("x", 1).unwrap_err(),
            PostError::NotConfigured
        );
        assert_eq!(offline.run_due(1).await, 0);
        assert_eq!(
            offline.account().await.unwrap_err(),
            PostError::NotConfigured
        );
        assert!(
            offline
                .create(new_post(None), 1)
                .unwrap_err()
                .to_string()
                .contains("token")
        );

        let (_api, _repo, posts) = setup(FakeApi::default());
        assert!(posts.configured());
        assert!(
            matches!(posts.account().await, Err(PostError::Remote(m)) if m.contains("não usado"))
        );
        let error = posts.create(new_post(Some(0)), 1000).unwrap_err();
        assert_eq!(error.to_string(), "a data de publicação já passou");
        // Um pouco no passado vale como agora.
        let post = posts.create(new_post(Some(950)), 1000).unwrap();
        assert_eq!(post.scheduled_at, 1000);
        let bad = NewPost {
            media: Vec::new(),
            ..new_post(None)
        };
        assert!(matches!(
            posts.create(bad, 1000),
            Err(PostError::Invalid(_))
        ));
        assert_eq!(PostError::NotFound.to_string(), "post não encontrado");
    }

    #[tokio::test]
    async fn interrupted_posts_become_failures_and_history_is_trimmed() {
        let repo = Arc::new(MemoryRepo::default());
        let stuck = Post {
            id: "a".into(),
            kind: PostKind::Image,
            media: photo(),
            caption: String::new(),
            scheduled_at: 1,
            created_at: 1,
            status: PostStatus::Publishing,
            approval: Approval::default(),
            approval_requested_at: None,
            cover: None,
            cover_error: None,
        };
        repo.saved.lock().unwrap().push(stuck);
        let posts = InstagramPostsUseCase::new(
            Arc::new(FakeApi::default()),
            Arc::clone(&repo),
            Duration::ZERO,
        );
        assert!(matches!(
            &repo.saved.lock().unwrap()[0].status,
            PostStatus::Failed { error } if error.contains("confira no Instagram")
        ));

        for i in 0..KEEP_FINISHED + 2 {
            let post = posts
                .create(new_post(Some(10_000 + i as i64)), 10_000)
                .unwrap();
            posts.cancel(&post.id).unwrap();
        }
        let list = posts.list();
        assert_eq!(list.len(), KEEP_FINISHED);
        assert!(list[0].scheduled_at >= list[1].scheduled_at);
        assert!(list.iter().all(|p| p.id != "a"));
    }

    #[tokio::test]
    async fn storage_errors_reach_the_caller() {
        let api = Arc::new(FakeApi::default());
        let repo = Arc::new(MemoryRepo {
            fail: true,
            ..MemoryRepo::default()
        });
        repo.saved.lock().unwrap().push(Post {
            id: "a".into(),
            kind: PostKind::Image,
            media: photo(),
            caption: String::new(),
            scheduled_at: 1,
            created_at: 1,
            status: PostStatus::Publishing,
            approval: Approval::default(),
            approval_requested_at: None,
            cover: None,
            cover_error: None,
        });
        let posts = InstagramPostsUseCase::new(api, Arc::clone(&repo), Duration::ZERO);
        let error = posts.create(new_post(None), 1).unwrap_err();
        assert!(matches!(error, PostError::Storage(_)));
        assert!(error.to_string().contains("disco cheio"));
        // O post recusado não fica na fila.
        assert_eq!(posts.run_due(1).await, 0);
        assert_eq!(posts.list().len(), 1);
    }

    /// Host de mídia falso: devolve `https://tunel/<nome>` e conta quantos acessos ficaram abertos.
    struct FakeHost {
        open: Arc<std::sync::atomic::AtomicUsize>,
        fail: bool,
        /// Recusa qualquer pedido que traga este arquivo (o link dele não abriu).
        refuse: Option<&'static str>,
    }

    struct Closer(Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for Closer {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl PublicMediaPort for FakeHost {
        async fn share(&self, files: &[PathBuf]) -> Result<MediaShare, AppError> {
            if self.fail {
                return Err(AppError::Instagram("nenhum túnel abriu".into()));
            }
            if let Some(refused) = self.refuse
                && files.iter().any(|f| f.ends_with(refused))
            {
                return Err(AppError::Instagram(format!(
                    "o link de {refused} não abriu"
                )));
            }
            self.open.fetch_add(1, Ordering::SeqCst);
            let urls = files
                .iter()
                .map(|f| {
                    let name = f.file_name().unwrap().to_string_lossy();
                    (f.clone(), format!("https://tunel/{name}"))
                })
                .collect();
            Ok(MediaShare::new(
                urls,
                Box::new(Closer(Arc::clone(&self.open))),
            ))
        }
    }

    fn local(name: &str, video: bool) -> MediaItem {
        MediaItem {
            url: std::env::temp_dir()
                .join(name)
                .to_string_lossy()
                .into_owned(),
            video,
        }
    }

    #[tokio::test]
    async fn local_files_use_a_temporary_public_link() {
        let api = Arc::new(FakeApi::default());
        let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let posts = InstagramPostsUseCase::new(
            Arc::clone(&api),
            Arc::new(MemoryRepo::default()),
            Duration::ZERO,
        )
        .with_media_host(Arc::new(FakeHost {
            open: Arc::clone(&open),
            fail: false,
            refuse: None,
        }));
        posts
            .create(
                NewPost {
                    kind: PostKind::Carousel,
                    media: vec![local("arte.jpg", false), local("clipe.mp4", true)],
                    caption: "oi".into(),
                    scheduled_at: None,
                    cover: None,
                },
                1,
            )
            .unwrap();
        posts
            .create(
                NewPost {
                    kind: PostKind::Story,
                    media: vec![local("story.jpg", false)],
                    caption: String::new(),
                    scheduled_at: None,
                    cover: None,
                },
                1,
            )
            .unwrap();
        assert_eq!(posts.run_due(1).await, 2);
        let calls = api.calls.lock().unwrap();
        assert!(
            calls[0].contains("url: \"https://tunel/arte.jpg\""),
            "{calls:?}"
        );
        assert!(
            calls[1].contains("source: Url(\"https://tunel/clipe.mp4\")"),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c.contains("Url(\"https://tunel/story.jpg\")")),
            "{calls:?}"
        );
        // O acesso público fecha ao fim de cada publicação.
        assert_eq!(open.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn local_reel_goes_by_link_and_falls_back_to_direct_upload_without_one() {
        let reel = NewPost {
            kind: PostKind::Reel,
            media: vec![local("reel.mp4", true)],
            caption: String::new(),
            scheduled_at: None,
            cover: None,
        };
        for (fail, expected) in [(false, "Url(\"https://tunel/reel.mp4\")"), (true, "File(")] {
            let api = Arc::new(FakeApi::default());
            let posts = InstagramPostsUseCase::new(
                Arc::clone(&api),
                Arc::new(MemoryRepo::default()),
                Duration::ZERO,
            )
            .with_media_host(Arc::new(FakeHost {
                open: Arc::default(),
                fail,
                refuse: None,
            }));
            let post = posts.create(reel.clone(), 1).unwrap();
            assert_eq!(posts.run_due(1).await, 1);
            assert!(matches!(
                posts.get(&post.id).unwrap().status,
                PostStatus::Published { .. }
            ));
            let calls = api.calls.lock().unwrap();
            assert!(calls[0].starts_with("Reel"), "{calls:?}");
            assert!(calls[0].contains(expected), "{calls:?}");
            assert!(calls[0].contains("cover_url: None"), "{calls:?}");
        }
    }

    fn reel_with_cover() -> NewPost {
        NewPost {
            kind: PostKind::Reel,
            media: vec![local("reel.mp4", true)],
            caption: "oi".into(),
            scheduled_at: None,
            cover: Some(local("capa.jpg", false).url),
        }
    }

    fn with_host(
        fail: bool,
        refuse: Option<&'static str>,
    ) -> (
        Arc<FakeApi>,
        Arc<std::sync::atomic::AtomicUsize>,
        InstagramPostsUseCase<FakeApi, Arc<MemoryRepo>>,
    ) {
        let api = Arc::new(FakeApi::default());
        let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let posts = InstagramPostsUseCase::new(
            Arc::clone(&api),
            Arc::new(MemoryRepo::default()),
            Duration::ZERO,
        )
        .with_media_host(Arc::new(FakeHost {
            open: Arc::clone(&open),
            fail,
            refuse,
        }));
        (api, open, posts)
    }

    #[tokio::test]
    async fn reel_cover_goes_by_the_same_link_as_the_video() {
        let (api, open, posts) = with_host(false, None);
        let post = posts.create(reel_with_cover(), 1).unwrap();
        assert_eq!(post.cover.as_deref(), Some(&*local("capa.jpg", false).url));
        assert_eq!(posts.run_due(1).await, 1);
        let done = posts.get(&post.id).unwrap();
        assert!(matches!(done.status, PostStatus::Published { .. }));
        assert_eq!(done.cover_error, None);
        let calls = api.calls.lock().unwrap();
        assert!(
            calls[0].contains("source: Url(\"https://tunel/reel.mp4\")"),
            "{calls:?}"
        );
        assert!(
            calls[0].contains("cover_url: Some(\"https://tunel/capa.jpg\")"),
            "{calls:?}"
        );
        assert_eq!(open.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn reel_goes_without_cover_when_its_link_fails() {
        // Só a capa não abriu: o vídeo vai pelo túnel sozinho, sem capa.
        let (api, _open, posts) = with_host(false, Some("capa.jpg"));
        let post = posts.create(reel_with_cover(), 1).unwrap();
        posts.run_due(1).await;
        let done = posts.get(&post.id).unwrap();
        assert!(matches!(done.status, PostStatus::Published { .. }));
        let reason = done.cover_error.unwrap();
        assert!(reason.contains("capa.jpg não abriu"), "{reason}");
        let calls = api.calls.lock().unwrap().clone();
        assert!(
            calls[0].contains("Url(\"https://tunel/reel.mp4\")")
                && calls[0].contains("cover_url: None"),
            "{calls:?}"
        );

        // Nenhum túnel: o vídeo vai direto à Meta, também sem capa, e o post sai.
        let (api, _open, posts) = with_host(true, None);
        let post = posts.create(reel_with_cover(), 1).unwrap();
        posts.run_due(1).await;
        let done = posts.get(&post.id).unwrap();
        assert!(matches!(done.status, PostStatus::Published { .. }));
        assert!(done.cover_error.unwrap().contains("nenhum túnel abriu"));
        let calls = api.calls.lock().unwrap().clone();
        assert!(
            calls[0].contains("File(") && calls[0].contains("cover_url: None"),
            "{calls:?}"
        );

        // Entrega de arquivos locais desligada: o mesmo, com o motivo.
        let (api, _repo, posts) = setup(FakeApi::default());
        let post = posts.create(reel_with_cover(), 1).unwrap();
        posts.run_due(1).await;
        let done = posts.get(&post.id).unwrap();
        assert!(matches!(done.status, PostStatus::Published { .. }));
        assert!(done.cover_error.unwrap().contains("desligada"));
        assert!(api.calls.lock().unwrap()[0].contains("cover_url: None"));
    }

    #[tokio::test]
    async fn cover_is_only_for_reels_and_can_be_changed_or_removed() {
        let (_api, _repo, posts) = setup(FakeApi::default());
        let mut story = reel_with_cover();
        story.kind = PostKind::Story;
        story.caption = String::new();
        assert!(matches!(
            posts.create(story, 1),
            Err(PostError::Invalid(e)) if e.contains("só reel")
        ));
        let mut relative = reel_with_cover();
        relative.cover = Some("capa.jpg".into());
        assert!(matches!(
            posts.create(relative, 1),
            Err(PostError::Invalid(_))
        ));
        // Capa em branco é sem capa.
        let mut blank = reel_with_cover();
        blank.cover = Some("  ".into());
        blank.scheduled_at = Some(100);
        let post = posts.create(blank, 1).unwrap();
        assert_eq!(post.cover, None);

        let other = local("outra.jpeg", false).url;
        let changes = PostChanges {
            cover: Some(other.clone()),
            ..PostChanges::default()
        };
        let post = posts.update(&post.id, changes, 1).unwrap();
        assert_eq!(post.cover.as_deref(), Some(other.as_str()));
        // Mudar só a legenda mantém a capa.
        let changes = PostChanges {
            caption: Some("nova".into()),
            ..PostChanges::default()
        };
        assert_eq!(
            posts.update(&post.id, changes, 1).unwrap().cover,
            Some(other)
        );
        let changes = PostChanges {
            cover: Some(String::new()),
            ..PostChanges::default()
        };
        assert_eq!(posts.update(&post.id, changes, 1).unwrap().cover, None);
    }

    #[tokio::test]
    async fn local_photo_fails_clearly_without_a_media_host_or_tunnel() {
        let (_api, _repo, posts) = setup(FakeApi::default());
        let post = posts
            .create(
                NewPost {
                    kind: PostKind::Image,
                    media: vec![local("arte.jpg", false)],
                    caption: String::new(),
                    scheduled_at: None,
                    cover: None,
                },
                1,
            )
            .unwrap();
        posts.run_due(1).await;
        assert!(matches!(
            posts.get(&post.id).unwrap().status,
            PostStatus::Failed { error } if error.contains("arquivos locais está desligada")
        ));

        let posts = InstagramPostsUseCase::new(
            Arc::new(FakeApi::default()),
            Arc::new(MemoryRepo::default()),
            Duration::ZERO,
        )
        .with_media_host(Arc::new(FakeHost {
            open: Arc::default(),
            fail: true,
            refuse: None,
        }));
        let post = posts
            .create(
                NewPost {
                    kind: PostKind::Image,
                    media: vec![local("arte.jpg", false)],
                    caption: String::new(),
                    scheduled_at: None,
                    cover: None,
                },
                1,
            )
            .unwrap();
        posts.run_due(1).await;
        assert!(matches!(
            posts.get(&post.id).unwrap().status,
            PostStatus::Failed { error } if error.contains("nenhum túnel abriu")
        ));
        let share = MediaShare::new(Vec::new(), Box::new(()));
        assert!(photo_url(&local("x.jpg", false), Some(&share)).is_err());
    }

    #[derive(Default)]
    struct FakeApproval {
        asked: Mutex<Vec<String>>,
        fail: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl ApprovalPort for FakeApproval {
        async fn request(&self, post: &Post) -> Result<(), AppError> {
            if self.fail.swap(false, Ordering::SeqCst) {
                return Err(AppError::Whatsapp("sem conexão".into()));
            }
            self.asked.lock().unwrap().push(post.id.clone());
            Ok(())
        }
    }

    fn with_approval() -> (
        Arc<FakeApi>,
        Arc<FakeApproval>,
        InstagramPostsUseCase<FakeApi, Arc<MemoryRepo>>,
    ) {
        let api = Arc::new(FakeApi::default());
        let gate = Arc::new(FakeApproval::default());
        let posts = InstagramPostsUseCase::new(
            Arc::clone(&api),
            Arc::new(MemoryRepo::default()),
            Duration::ZERO,
        )
        .with_approval(Arc::clone(&gate) as Arc<dyn ApprovalPort>, 300);
        (api, gate, posts)
    }

    #[tokio::test]
    async fn asks_once_before_the_time_and_only_publishes_when_approved() {
        let (api, gate, posts) = with_approval();
        assert!(posts.requires_approval());
        let post = posts.create(new_post(Some(1000)), 100).unwrap();

        posts.request_approvals(699).await; // ainda longe
        assert!(gate.asked.lock().unwrap().is_empty());
        posts.request_approvals(700).await; // 5 min antes
        posts.request_approvals(800).await; // não repete
        assert_eq!(*gate.asked.lock().unwrap(), vec![post.id.clone()]);

        // Sem aprovação, a hora passa e nada sai.
        assert_eq!(posts.run_due(1000).await, 0);
        assert!(api.calls.lock().unwrap().is_empty());

        // Aprovado depois do horário: sai na hora.
        let approved = posts.approve(&post.id, "Nicole", 1200).unwrap();
        assert_eq!(
            approved.approval,
            Approval::Approved {
                by: "Nicole".into(),
                at: 1200
            }
        );
        assert!(posts.approve(&post.id, "você", 1201).is_ok()); // repetir não muda nada
        assert_eq!(posts.run_due(1200).await, 1);
        assert!(matches!(
            posts.get(&post.id).unwrap().status,
            PostStatus::Published { .. }
        ));
        assert!(matches!(
            posts.approve(&post.id, "x", 1300),
            Err(PostError::Conflict(_))
        ));
        assert_eq!(posts.approve("nada", "x", 1), Err(PostError::NotFound));
    }

    #[tokio::test]
    async fn changes_reset_approval_and_rejection_keeps_the_reason() {
        let (_api, gate, posts) = with_approval();
        let post = posts.create(new_post(Some(1000)), 100).unwrap();
        posts.approve(&post.id, "você", 200).unwrap();
        let changed = posts
            .update(
                &post.id,
                PostChanges {
                    caption: Some("nova".into()),
                    ..PostChanges::default()
                },
                300,
            )
            .unwrap();
        assert_eq!(changed.approval, Approval::Pending);
        posts.request_approvals(800).await;
        assert_eq!(gate.asked.lock().unwrap().len(), 1);

        assert!(matches!(
            posts.reject_reason(&post.id, "x"),
            Err(PostError::Conflict(_))
        ));
        let rejected = posts.reject(&post.id, "Nicole", 900).unwrap();
        assert_eq!(rejected.status, PostStatus::Cancelled);
        let with_reason = posts.reject_reason(&post.id, "  troca o gancho  ").unwrap();
        assert_eq!(
            with_reason.approval,
            Approval::Rejected {
                by: "Nicole".into(),
                at: 900,
                reason: Some("troca o gancho".into())
            }
        );
        assert!(matches!(
            posts.reject(&post.id, "x", 1),
            Err(PostError::Conflict(_))
        ));
        assert_eq!(posts.reject("nada", "x", 1), Err(PostError::NotFound));
        assert_eq!(posts.reject_reason("nada", "x"), Err(PostError::NotFound));
    }

    #[tokio::test]
    async fn panel_publish_counts_as_permission_and_failed_requests_retry() {
        let (_api, gate, posts) = with_approval();
        let post = posts.create(new_post(Some(5000)), 100).unwrap();
        let now = posts.publish_now(&post.id, 200).unwrap();
        assert_eq!(
            now.approval,
            Approval::Approved {
                by: "painel".into(),
                at: 200
            }
        );
        assert_eq!(posts.run_due(200).await, 1);

        let other = posts.create(new_post(Some(1000)), 100).unwrap();
        gate.fail.store(true, Ordering::SeqCst);
        posts.request_approvals(700).await; // falhou: tenta de novo
        assert!(
            posts
                .get(&other.id)
                .unwrap()
                .approval_requested_at
                .is_none()
        );
        posts.request_approvals(710).await;
        assert_eq!(*gate.asked.lock().unwrap(), vec![other.id.clone()]);

        // Sem aprovação ligada, pedir aprovação não faz nada.
        let (_a, _r, plain) = setup(FakeApi::default());
        plain.request_approvals(0).await;
        assert!(!plain.requires_approval());
    }

    #[tokio::test]
    async fn scheduler_publishes_on_wake_up() {
        let api = Arc::new(FakeApi::default());
        let repo = Arc::new(MemoryRepo::default());
        let posts = Arc::new(InstagramPostsUseCase::new(
            Arc::clone(&api),
            repo,
            Duration::ZERO,
        ));
        let post = posts.create(new_post(None), 7).unwrap();
        let runner = tokio::spawn(Arc::clone(&posts).run(|| 7));
        for _ in 0..100 {
            if matches!(
                posts.get(&post.id).unwrap().status,
                PostStatus::Published { .. }
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        runner.abort();
        assert!(matches!(
            posts.get(&post.id).unwrap().status,
            PostStatus::Published { .. }
        ));
    }

    #[tokio::test]
    async fn approval_can_be_asked_right_away_and_only_once() {
        let (_api, gate, posts) = with_approval();
        let post = posts.create(new_post(Some(50_000)), 100).unwrap();
        posts.request_approval_now(&post.id, 100).await.unwrap();
        posts.request_approval_now(&post.id, 101).await.unwrap();
        posts.request_approvals(49_900).await;
        assert_eq!(*gate.asked.lock().unwrap(), vec![post.id.clone()]);

        let other = posts.create(new_post(Some(50_000)), 100).unwrap();
        gate.fail.store(true, Ordering::SeqCst);
        assert!(posts.request_approval_now(&other.id, 100).await.is_err());
        posts.request_approvals(49_900).await; // na hora de sempre, tenta de novo
        assert_eq!(gate.asked.lock().unwrap().len(), 2);
    }
}
