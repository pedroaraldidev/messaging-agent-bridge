//! Base de conhecimento local: as mensagens do WhatsApp (histórico e novas) gravadas só nesta
//! máquina, um arquivo JSONL por conversa. Nada daqui vai ao webhook nem dispara o bot.
//!
//! Cada linha: `{"id","chat","sender","fromMe","name","text","ts","source"}`, com `ts` em segundos
//! Unix e `source` = `history` (sincronização) ou `live` (recebida com o bridge rodando).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeEntry {
    pub id: String,
    pub chat: String,
    pub sender: String,
    pub from_me: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
    pub text: String,
    pub ts: i64,
    pub source: Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    History,
    Live,
}

pub struct KnowledgeStore {
    dir: PathBuf,
    /// Ids já gravados, por arquivo, lidos na primeira escrita: o histórico chega repetido.
    seen: Mutex<HashMap<PathBuf, HashSet<String>>>,
}

impl KnowledgeStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            seen: Mutex::new(HashMap::new()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A mensagem `id` gravada no arquivo de uma das conversas `chats`.
    pub fn find(&self, chats: &[String], id: &str) -> Option<KnowledgeEntry> {
        chats.iter().find_map(|chat| {
            let file = File::open(self.dir.join(file_name(chat))).ok()?;
            BufReader::new(file)
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| serde_json::from_str::<KnowledgeEntry>(&line).ok())
                .find(|entry| entry.id == id)
        })
    }

    /// Acrescenta as mensagens que ainda não estão na base. Devolve quantas gravou.
    pub fn record(&self, entries: &[KnowledgeEntry]) -> io::Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        fs::create_dir_all(&self.dir)?;
        let mut by_file: HashMap<PathBuf, Vec<&KnowledgeEntry>> = HashMap::new();
        for entry in entries {
            by_file
                .entry(self.dir.join(file_name(&entry.chat)))
                .or_default()
                .push(entry);
        }

        let mut seen = self
            .seen
            .lock()
            .map_err(|_| io::Error::other("base de conhecimento indisponível"))?;
        let mut written = 0;
        for (path, entries) in by_file {
            if !seen.contains_key(&path) {
                let ids = read_ids(&path)?;
                seen.insert(path.clone(), ids);
            }
            let ids = seen.get_mut(&path).expect("acabou de ser inserido");
            let mut out = String::new();
            for entry in entries {
                if entry.id.is_empty() || !ids.insert(entry.id.clone()) {
                    continue;
                }
                out.push_str(&serde_json::to_string(entry).map_err(io::Error::other)?);
                out.push('\n');
                written += 1;
            }
            if !out.is_empty() {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)?
                    .write_all(out.as_bytes())?;
            }
        }
        Ok(written)
    }
}

/// Nome do arquivo de uma conversa: o JID com tudo que não é letra, dígito, `.` ou `-` trocado
/// por `_` (`5511…@s.whatsapp.net` vira `5511…_s.whatsapp.net.jsonl`).
pub fn file_name(chat: &str) -> String {
    let safe: String = chat
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.is_empty() {
        "_".to_string()
    } else {
        safe
    };
    format!("{safe}.jsonl")
}

fn read_ids(path: &Path) -> io::Result<HashSet<String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(e),
    };
    let mut ids = HashSet::new();
    for line in BufReader::new(file).lines() {
        // Linha corrompida (por exemplo, gravação interrompida) é ignorada, não derruba a base.
        if let Ok(entry) = serde_json::from_str::<KnowledgeEntry>(&line?) {
            ids.insert(entry.id);
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, chat: &str, source: Source) -> KnowledgeEntry {
        KnowledgeEntry {
            id: id.into(),
            chat: chat.into(),
            sender: chat.into(),
            from_me: false,
            name: Some("Ana".into()),
            text: "oi".into(),
            ts: 1_000_000_000,
            source,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mab-knowledge-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn finds_an_entry_by_id_in_any_of_the_chats() {
        let dir = temp_dir("find");
        let store = KnowledgeStore::new(dir);
        let a = "5511999000001@s.whatsapp.net";
        let b = "225172284010570@lid";
        store
            .record(&[entry("1", a, Source::History), entry("2", b, Source::Live)])
            .unwrap();
        let chats = vec![b.to_string(), a.to_string()];
        assert_eq!(store.find(&chats, "1").unwrap().chat, a);
        assert_eq!(store.find(&chats, "2").unwrap().chat, b);
        assert!(store.find(&chats, "3").is_none());
        assert!(store.find(&["nada@lid".to_string()], "1").is_none());
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(
            file_name("5511999000001@s.whatsapp.net"),
            "5511999000001_s.whatsapp.net.jsonl"
        );
        assert_eq!(file_name("120363@g.us"), "120363_g.us.jsonl");
        assert_eq!(file_name("../x"), ".._x.jsonl");
    }

    #[test]
    fn records_one_file_per_chat_without_duplicates() {
        let dir = temp_dir("dedup");
        let store = KnowledgeStore::new(dir.clone());
        let a = "5511999000001@s.whatsapp.net";
        let b = "225172284010570@lid";

        let first = store
            .record(&[
                entry("1", a, Source::History),
                entry("2", a, Source::History),
                entry("3", b, Source::Live),
                entry("1", a, Source::History),
            ])
            .unwrap();
        assert_eq!(first, 3);

        // Outro processo (nova instância) também não duplica: lê os ids do arquivo.
        let again = KnowledgeStore::new(dir.clone());
        assert_eq!(again.record(&[entry("2", a, Source::Live)]).unwrap(), 0);

        let text = fs::read_to_string(dir.join(file_name(a))).unwrap();
        let lines: Vec<KnowledgeEntry> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].source, Source::History);
        assert!(text.contains(r#""fromMe":false"#));
        assert!(dir.join(file_name(b)).exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
