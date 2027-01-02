//! Posts do Instagram em `instagram-posts.json`, ao lado da sessão. Sobrevive a reinícios.

use std::fs;
use std::path::PathBuf;

use crate::application::error::AppError;
use crate::application::ports::PostRepository;
use crate::domain::instagram::Post;

pub struct JsonPostStore {
    path: PathBuf,
}

impl JsonPostStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl PostRepository for JsonPostStore {
    /// Arquivo ausente começa vazio. Arquivo corrompido é copiado para `.bak` antes, para a
    /// próxima gravação não apagar os posts sem deixar cópia.
    fn load(&self) -> Vec<Post> {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        match serde_json::from_str(&text) {
            Ok(posts) => posts,
            Err(e) => {
                let backup = self.path.with_extension("json.bak");
                let _ = fs::write(&backup, &text);
                tracing::warn!(
                    "{} ilegível ({e}); cópia em {}",
                    self.path.display(),
                    backup.display()
                );
                Vec::new()
            }
        }
    }

    fn save(&self, posts: &[Post]) -> Result<(), AppError> {
        let io = |e: std::io::Error| AppError::Config(format!("{}: {e}", self.path.display()));
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(io)?;
        }
        let text = serde_json::to_string_pretty(posts)
            .map_err(|e| AppError::Config(format!("posts ilegíveis: {e}")))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(io)?;
        fs::rename(&tmp, &self.path).map_err(io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::instagram::{Approval, MediaItem, PostKind, PostStatus};

    fn path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ig-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("instagram-posts.json")
    }

    #[test]
    fn posts_survive_a_restart() {
        let file = path("restart");
        let store = JsonPostStore::new(file.clone());
        assert!(store.load().is_empty());
        let post = Post {
            id: "p1".into(),
            kind: PostKind::Reel,
            media: vec![MediaItem {
                url: "https://x/v.mp4".into(),
                video: true,
            }],
            caption: "oi".into(),
            scheduled_at: 9,
            created_at: 1,
            status: PostStatus::Failed { error: "x".into() },
            approval: Approval::default(),
            approval_requested_at: None,
            cover: None,
            cover_error: None,
        };
        store.save(std::slice::from_ref(&post)).unwrap();
        assert_eq!(JsonPostStore::new(file).load(), vec![post]);
    }

    #[test]
    fn corrupt_files_are_backed_up() {
        let file = path("corrupt");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "não é json").unwrap();
        assert!(JsonPostStore::new(file.clone()).load().is_empty());
        assert_eq!(
            fs::read_to_string(file.with_extension("json.bak")).unwrap(),
            "não é json"
        );
    }
}
