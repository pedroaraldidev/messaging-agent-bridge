//! Registro de atividade do WhatsApp para o painel: só o tipo, a hora e a conversa de cada evento
//! (nunca o conteúdo), em `activity.jsonl` ao lado da sessão. Guarda 90 dias.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Quanto tempo os eventos ficam no arquivo.
const KEEP_SECS: i64 = 90 * 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Received,
    SentText,
    SentImage,
    SentVideo,
    SentButtons,
    Read,
    Edited,
    Deleted,
    ButtonClick,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEvent {
    pub ts: i64,
    pub kind: ActivityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
}

pub struct ActivityLog {
    path: PathBuf,
    write: Mutex<()>,
}

impl ActivityLog {
    /// Abre o registro e já tira o que passou de 90 dias.
    pub fn open(path: PathBuf, now: i64) -> Self {
        let log = Self {
            path,
            write: Mutex::new(()),
        };
        log.prune(now);
        log
    }

    pub fn record(&self, kind: ActivityKind, chat: Option<&str>, ts: i64) {
        let event = ActivityEvent {
            ts,
            kind,
            chat: chat.map(str::to_string),
        };
        let Ok(line) = serde_json::to_string(&event) else {
            return;
        };
        let _guard = self.write.lock();
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(e) = appended {
            tracing::warn!("não foi possível gravar {}: {e}", self.path.display());
        }
    }

    /// Eventos a partir de `since` (segundos Unix), do mais antigo ao mais novo, até `limit`
    /// (os mais recentes ficam).
    pub fn since(&self, since: i64, limit: usize) -> Vec<ActivityEvent> {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let mut events: Vec<ActivityEvent> = text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|e: &ActivityEvent| e.ts >= since)
            .collect();
        if events.len() > limit {
            events.drain(..events.len() - limit);
        }
        events
    }

    fn prune(&self, now: i64) {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        let kept: Vec<&str> = text
            .lines()
            .filter(|line| {
                serde_json::from_str::<ActivityEvent>(line).is_ok_and(|e| now - e.ts <= KEEP_SECS)
            })
            .collect();
        if kept.len() == text.lines().count() {
            return;
        }
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        let _guard = self.write.lock();
        if let Err(e) = fs::write(&self.path, out) {
            tracing::warn!("não foi possível limpar {}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_reads_by_period_and_prunes_old_events() {
        let dir = std::env::temp_dir().join(format!("activity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("activity.jsonl");
        let log = ActivityLog::open(path.clone(), 0);
        assert!(log.since(0, 10).is_empty());
        log.record(ActivityKind::Received, Some("5511@s.whatsapp.net"), 100);
        log.record(ActivityKind::SentText, None, 200);
        log.record(ActivityKind::ButtonClick, Some("g@g.us"), 300);
        let all = log.since(0, 10);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].kind, ActivityKind::Received);
        assert_eq!(all[1].chat, None);
        assert_eq!(log.since(150, 10).len(), 2);
        // Com limite, ficam os mais recentes.
        assert_eq!(log.since(0, 1)[0].ts, 300);

        // Linha quebrada é ignorada; o que passou de 90 dias sai ao abrir de novo.
        fs::write(
            &path,
            format!("{}\nquebrado\n", fs::read_to_string(&path).unwrap()),
        )
        .unwrap();
        let reopened = ActivityLog::open(path.clone(), 300 + KEEP_SECS - 150);
        let left = reopened.since(0, 10);
        assert_eq!(
            left.iter().map(|e| e.ts).collect::<Vec<_>>(),
            vec![200, 300]
        );
        let json = serde_json::to_string(&left[1]).unwrap();
        assert!(json.contains("\"kind\":\"button_click\""), "{json}");
    }
}
