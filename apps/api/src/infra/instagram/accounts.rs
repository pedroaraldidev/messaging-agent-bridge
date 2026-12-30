//! Contas do Instagram ligadas ao bridge, em `instagram-accounts.json` ao lado do arquivo do
//! token principal (o painel do plugin grava):
//!
//! ```json
//! {"accounts": [
//!   {"id": "principal", "name": "Digital", "niche": "marketing digital",
//!    "hashtags": ["marketingdigital"], "groups": ["1203…@g.us"], "botUrl": "https://…"},
//!   {"id": "loja", "name": "Loja", "groups": ["1203…@g.us"]}
//! ]}
//! ```
//!
//! A conta `principal` usa os arquivos de sempre (`instagram-token.json` e
//! `instagram-posts.json`, ao lado). As outras ficam em `instagram/<id>/`, com os mesmos nomes.
//! Sem o arquivo, há só a `principal`, com o grupo de `instagram-approval.json`, como antes.
//!
//! `groups` são os grupos do WhatsApp do projeto: lá chegam os pedidos e as prévias para aprovar.
//! `botUrl` é o webhook do bot do Orca que atende esses grupos (cria temas, textos e mídias).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAIN_ACCOUNT: &str = "principal";
/// Nomes que já são rotas em `/instagram/...` e não podem ser id de conta.
const RESERVED: [&str; 4] = ["account", "accounts", "posts", "trends"];
const MAX_HASHTAGS: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountConfig {
    pub id: String,
    /// Nome para mostrar (no painel e no grupo). Vazio: o id.
    pub name: String,
    #[serde(skip)]
    pub token_file: PathBuf,
    /// Nicho do perfil, para o bot sugerir temas.
    pub niche: String,
    /// Hashtags do nicho, sem `#`, para a pesquisa do que está em alta.
    pub hashtags: Vec<String>,
    /// Grupos do WhatsApp (`…@g.us`) do projeto.
    pub groups: Vec<String>,
    /// Webhook do bot que atende os grupos. Não sai na API: dá acesso ao bot.
    #[serde(skip)]
    pub bot_url: Option<String>,
}

impl AccountConfig {
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    pub fn posts_file(&self) -> PathBuf {
        self.token_file.with_file_name("instagram-posts.json")
    }

    fn main(token_file: &Path) -> Self {
        Self {
            id: MAIN_ACCOUNT.into(),
            name: String::new(),
            token_file: token_file.to_path_buf(),
            niche: String::new(),
            hashtags: Vec::new(),
            groups: Vec::new(),
            bot_url: None,
        }
    }
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    accounts: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    niche: String,
    #[serde(default)]
    hashtags: Vec<String>,
    #[serde(default)]
    groups: Vec<String>,
    bot_url: Option<String>,
}

/// Arquivo das contas, ao lado do token principal.
pub fn accounts_file(main_token_file: &Path) -> PathBuf {
    main_token_file.with_file_name("instagram-accounts.json")
}

/// Contas configuradas, a principal primeiro. Sempre há pelo menos a principal. Entradas
/// inválidas (id ruim ou repetido) ficam de fora, com aviso no log.
pub fn load(main_token_file: &Path) -> Vec<AccountConfig> {
    let path = accounts_file(main_token_file);
    let entries = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<File>(&text) {
            Ok(file) => file.accounts,
            Err(e) => {
                tracing::warn!("{} ilegível: {e}; só a conta principal", path.display());
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    };
    from_entries(main_token_file, entries)
}

fn from_entries(main_token_file: &Path, entries: Vec<Entry>) -> Vec<AccountConfig> {
    let dir = main_token_file.parent().unwrap_or(Path::new("."));
    let mut accounts = vec![AccountConfig::main(main_token_file)];
    for entry in entries {
        let id = entry.id.trim().to_lowercase();
        if !valid_id(&id) {
            tracing::warn!(
                "conta do Instagram com id inválido ({id:?}): use letras, números, _ ou -"
            );
            continue;
        }
        let token_file = if id == MAIN_ACCOUNT {
            main_token_file.to_path_buf()
        } else {
            dir.join("instagram").join(&id).join("instagram-token.json")
        };
        let account = AccountConfig {
            name: entry.name.trim().to_string(),
            token_file,
            niche: entry.niche.trim().to_string(),
            hashtags: clean_hashtags(&entry.hashtags),
            groups: entry
                .groups
                .iter()
                .map(|g| g.trim().to_string())
                .filter(|g| g.ends_with("@g.us"))
                .collect(),
            bot_url: entry
                .bot_url
                .map(|u| u.trim().to_string())
                .filter(|u| u.starts_with("https://") || u.starts_with("http://")),
            id,
        };
        if account.id == MAIN_ACCOUNT {
            accounts[0] = account;
        } else if accounts.iter().any(|a| a.id == account.id) {
            tracing::warn!("conta do Instagram repetida: {}", account.id);
        } else {
            accounts.push(account);
        }
    }
    accounts
}

fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && !RESERVED.contains(&id)
}

/// Sem `#`, sem espaços, sem repetidas; letras com acento valem (o Instagram aceita).
pub fn clean_hashtags(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in list {
        let tag: String = tag
            .trim()
            .trim_start_matches('#')
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_')
            .collect::<String>()
            .to_lowercase();
        if !tag.is_empty() && !out.contains(&tag) && out.len() < MAX_HASHTAGS {
            out.push(tag);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(json: &str) -> Vec<Entry> {
        serde_json::from_str::<File>(json).unwrap().accounts
    }

    #[test]
    fn main_account_always_exists_and_others_get_their_own_folder() {
        let main = Path::new("/dados/instagram-token.json");
        let none = from_entries(main, Vec::new());
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].id, MAIN_ACCOUNT);
        assert_eq!(
            none[0].posts_file(),
            Path::new("/dados/instagram-posts.json")
        );

        let list = from_entries(
            main,
            entry(
                r##"{"accounts":[
                {"id":"loja","name":" Loja ","hashtags":["#Moda","moda","look do dia"],"groups":["1@g.us","5511@s.whatsapp.net"],"botUrl":"https://bot"},
                {"id":"Principal","name":"Digital","niche":"marketing"},
                {"id":"posts"},{"id":"a b"},{"id":"loja"}
            ]}"##,
            ),
        );
        assert_eq!(
            list.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["principal", "loja"]
        );
        assert_eq!(list[0].label(), "Digital");
        assert_eq!(list[0].niche, "marketing");
        assert_eq!(list[0].token_file, main);
        let loja = &list[1];
        assert_eq!(loja.name, "Loja");
        assert_eq!(loja.hashtags, ["moda", "lookdodia"]);
        assert_eq!(loja.groups, ["1@g.us"]);
        assert_eq!(loja.bot_url.as_deref(), Some("https://bot"));
        assert_eq!(
            loja.token_file,
            Path::new("/dados/instagram/loja/instagram-token.json")
        );
    }

    #[test]
    fn hashtags_keep_accents_and_drop_symbols() {
        let tags = clean_hashtags(&["#Promoção!".into(), " ".into(), "café_da_manhã".into()]);
        assert_eq!(tags, ["promoção", "café_da_manhã"]);
    }
}
