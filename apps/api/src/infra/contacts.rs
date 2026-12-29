//! Agenda local de contatos, para buscar pelo nome: nomes da agenda do celular (sincronização de
//! estado do WhatsApp), nomes que as pessoas mostram (push names) e nomes vistos na base de
//! conhecimento. Fica só nesta máquina, em `contacts.json`, ao lado da sessão.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::domain::chat::phone_digits;
use crate::domain::contact::{Contact, ContactSource, name_matches};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    agenda: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    push_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    phone: Option<String>,
}

#[derive(Default)]
struct Book {
    /// Por JID (o de telefone quando conhecido).
    records: HashMap<String, Record>,
    dirty: bool,
}

pub struct ContactBook {
    path: PathBuf,
    book: Mutex<Book>,
}

impl ContactBook {
    /// Abre a agenda salva em `path`, ou começa vazia.
    pub fn open(path: PathBuf) -> Self {
        let records = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            path,
            book: Mutex::new(Book {
                records,
                dirty: false,
            }),
        }
    }

    /// Nome da agenda do celular. `pn_jid` (telefone) vira a chave quando vier.
    pub fn set_agenda(&self, jid: &str, name: &str, pn_jid: Option<&str>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let key = pn_jid.filter(|j| !j.is_empty()).unwrap_or(jid);
        self.update(key, |record| {
            if record.agenda.as_deref() != Some(name) {
                record.agenda = Some(name.to_string());
                return true;
            }
            false
        });
    }

    /// Nome que a pessoa mostra no WhatsApp. Grupos e o status não entram.
    pub fn set_push_name(&self, jid: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() || !is_person(jid) {
            return;
        }
        self.update(jid, |record| {
            if record.push_name.as_deref() != Some(name) {
                record.push_name = Some(name.to_string());
                return true;
            }
            false
        });
    }

    /// Se já há algum nome da agenda do celular salvo.
    pub fn has_agenda(&self) -> bool {
        self.book
            .lock()
            .map(|book| book.records.values().any(|r| r.agenda.is_some()))
            .unwrap_or(false)
    }

    /// Contatos cujo nome (da agenda ou push name) casa com `query`. Agenda primeiro.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Contact> {
        let Ok(book) = self.book.lock() else {
            return Vec::new();
        };
        let mut found: Vec<Contact> = book
            .records
            .iter()
            .filter_map(|(jid, record)| {
                let (name, source) = match (&record.agenda, &record.push_name) {
                    (Some(agenda), _) if name_matches(agenda, query) => {
                        (agenda.clone(), ContactSource::Agenda)
                    }
                    (_, Some(push)) if name_matches(push, query) => {
                        (push.clone(), ContactSource::Pushname)
                    }
                    _ => return None,
                };
                Some(Contact {
                    name,
                    jid: jid.clone(),
                    phone: record.phone.clone(),
                    source,
                })
            })
            .collect();
        found.sort_by(|a, b| a.source.cmp(&b.source).then_with(|| a.name.cmp(&b.name)));
        found.truncate(limit);
        found
    }

    /// Lê os nomes vistos na base de conhecimento (remetentes que não são este número).
    pub fn index_knowledge(&self, dir: &Path) -> io::Result<usize> {
        let mut seen = 0;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            for line in BufReader::new(fs::File::open(&path)?).lines() {
                let Ok(line) = line else { continue };
                let Ok(item) = serde_json::from_str::<KnowledgeName>(&line) else {
                    continue;
                };
                if let (false, Some(name)) = (item.from_me, item.name) {
                    self.set_push_name(&item.sender, &name);
                    seen += 1;
                }
            }
        }
        Ok(seen)
    }

    /// Grava em disco se algo mudou desde a última vez.
    pub fn save_if_dirty(&self) -> io::Result<bool> {
        let json = {
            let mut book = self
                .book
                .lock()
                .map_err(|_| io::Error::other("agenda indisponível"))?;
            if !book.dirty {
                return Ok(false);
            }
            book.dirty = false;
            serde_json::to_string(&book.records).map_err(io::Error::other)?
        };
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        // Grava num arquivo ao lado e troca, para nunca deixar um JSON pela metade.
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)?;
        Ok(true)
    }

    fn update(&self, jid: &str, change: impl FnOnce(&mut Record) -> bool) {
        let Ok(mut book) = self.book.lock() else {
            return;
        };
        let record = book.records.entry(jid.to_string()).or_default();
        if record.phone.is_none() && jid.ends_with("@s.whatsapp.net") {
            record.phone = Some(phone_digits(jid));
        }
        if change(record) {
            book.dirty = true;
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KnowledgeName {
    sender: String,
    #[serde(default)]
    from_me: bool,
    #[serde(default)]
    name: Option<String>,
}

/// Contato de uma pessoa (telefone ou LID), não grupo, canal ou status.
fn is_person(jid: &str) -> bool {
    jid.ends_with("@s.whatsapp.net") || jid.ends_with("@lid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "mab-contacts-{tag}-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn finds_agenda_names_first_and_survives_a_restart() {
        let path = temp_file("search");
        let book = ContactBook::open(path.clone());
        book.set_agenda(
            "225172284010570@lid",
            "João Silva",
            Some("5554991640185@s.whatsapp.net"),
        );
        book.set_push_name("5511999000001@s.whatsapp.net", "Joãozinho");
        book.set_push_name("120363@g.us", "João do grupo");

        let found = book.search("joao", 10);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "João Silva");
        assert_eq!(found[0].jid, "5554991640185@s.whatsapp.net");
        assert_eq!(found[0].phone.as_deref(), Some("5554991640185"));
        assert_eq!(found[0].source, ContactSource::Agenda);
        assert_eq!(found[1].source, ContactSource::Pushname);
        assert!(book.has_agenda());

        assert!(book.save_if_dirty().unwrap());
        assert!(!book.save_if_dirty().unwrap());
        let reopened = ContactBook::open(path.clone());
        assert_eq!(reopened.search("silva", 10).len(), 1);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn indexes_names_from_the_knowledge_base() {
        let dir = temp_file("kb").with_extension("");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("a.jsonl"),
            concat!(
                r#"{"id":"1","chat":"x@lid","sender":"77@lid","fromMe":false,"name":"Maria","text":"oi","ts":1,"source":"history"}"#,
                "\n",
                r#"{"id":"2","chat":"x@lid","sender":"me","fromMe":true,"name":"Eu","text":"oi","ts":2,"source":"history"}"#,
                "\n",
            ),
        )
        .unwrap();
        let book = ContactBook::open(temp_file("kb-book"));
        assert_eq!(book.index_knowledge(&dir).unwrap(), 1);
        assert_eq!(book.search("maria", 5)[0].jid, "77@lid");
        assert!(book.search("eu", 5).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
