//! Regras de conversa e de número. Puras, sem I/O.

/// Conversas privadas: contato (`@s.whatsapp.net`) ou identificador oculto (`@lid`).
/// Grupos, status, canais e listas de transmissão ficam de fora.
pub fn is_private_chat(chat: &str) -> bool {
    chat.ends_with("@s.whatsapp.net") || chat.ends_with("@lid")
}

/// Só os dígitos do usuário (antes do `@` e do `:` do aparelho), como na lista de permitidos.
pub fn phone_digits(value: &str) -> String {
    let user = value.split('@').next().unwrap_or("");
    // Em um JID, `:48` é o aparelho (`5511…:48@s.whatsapp.net`), não parte do número.
    let user = if value.contains('@') {
        user.split(':').next().unwrap_or("")
    } else {
        user
    };
    user.chars().filter(char::is_ascii_digit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_chats_are_private() {
        assert!(is_private_chat("5511999000002@s.whatsapp.net"));
        assert!(is_private_chat("123456@lid"));
        assert!(!is_private_chat("120363000000000000@g.us"));
        assert!(!is_private_chat("status@broadcast"));
    }

    #[test]
    fn digits_drop_symbols_and_domain() {
        assert_eq!(phone_digits("+55 (11) 99900-0002"), "5511999000002");
        assert_eq!(
            phone_digits("5511999000002@s.whatsapp.net"),
            "5511999000002"
        );
        assert_eq!(
            phone_digits("5511999000002:48@s.whatsapp.net"),
            "5511999000002"
        );
    }
}
