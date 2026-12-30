//! Contatos e imagens: regras puras, sem I/O.

use serde::Serialize;

/// Um contato encontrado pela busca.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Contact {
    /// Nome na agenda do celular, ou o nome que a pessoa mostra no WhatsApp.
    pub name: String,
    /// JID para usar em `chat` ao enviar.
    pub jid: String,
    /// Telefone (só dígitos), quando conhecido.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    pub source: ContactSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ContactSource {
    /// Nome salvo na agenda do celular.
    Agenda,
    /// Nome que a pessoa escolheu no WhatsApp (push name).
    Pushname,
}

/// Texto para comparar nomes: minúsculo e sem acentos.
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            other => other,
        })
        .collect()
}

/// O nome casa com a busca quando contém cada palavra dela, em qualquer ordem.
pub fn name_matches(name: &str, query: &str) -> bool {
    let name = fold(name);
    let words: Vec<String> = fold(query).split_whitespace().map(str::to_string).collect();
    !words.is_empty() && words.iter().all(|word| name.contains(word.as_str()))
}

/// Tipo de imagem aceito no envio, pelo conteúdo do arquivo (não pela extensão).
pub fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else {
        None
    }
}

/// Largura e altura de um PNG ou JPEG, quando dá para ler do cabeçalho.
pub fn image_size(bytes: &[u8]) -> Option<(u32, u32)> {
    match image_mime(bytes)? {
        "image/png" => {
            let be = |at: usize| {
                bytes
                    .get(at..at + 4)
                    .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            };
            Some((be(16)?, be(20)?))
        }
        _ => jpeg_size(bytes),
    }
}

/// Procura o marcador SOF do JPEG, que traz as dimensões.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    while at + 9 < bytes.len() {
        if bytes[at] != 0xFF {
            return None;
        }
        let marker = bytes[at + 1];
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            let height = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]);
            let width = u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]);
            return Some((u32::from(width), u32::from(height)));
        }
        at += 2 + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_ignores_case_accents_and_word_order() {
        assert!(name_matches("João Silva", "joao"));
        assert!(name_matches("João Silva", "SILVA joão"));
        assert!(name_matches("Conceição", "conceicao"));
        assert!(!name_matches("João Silva", "maria"));
        assert!(!name_matches("João Silva", "   "));
    }

    #[test]
    fn images_are_recognized_by_content() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(image_mime(&png), Some("image/png"));
        assert_eq!(image_size(&png), Some((640, 480)));

        // JPEG mínimo: SOI, APP0 curto e SOF0 com 300x200.
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00,
            0xC8, 0x01, 0x2C, 0x03, 0x00, 0x00,
        ];
        assert_eq!(image_mime(&jpeg), Some("image/jpeg"));
        assert_eq!(image_size(&jpeg), Some((300, 200)));

        assert_eq!(image_mime(b"GIF89a"), None);
        assert_eq!(image_mime(b"%PDF-1.7"), None);
    }
}

/// Um grupo de que este número participa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    pub name: String,
    /// JID do grupo (`...@g.us`), para usar em `chat` ao enviar.
    pub jid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members: Option<u32>,
}
