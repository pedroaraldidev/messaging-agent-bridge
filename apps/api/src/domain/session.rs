/// Estado da sessão do WhatsApp. Regra pura, sem I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Disconnected,
    AwaitingPairing,
    Connected,
}

impl SessionState {
    /// Só uma sessão conectada consegue enviar mensagens.
    pub fn can_send(self) -> bool {
        self == SessionState::Connected
    }
}

/// Retrato da sessão em um instante: o estado e, enquanto pareia, o código QR a mostrar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub state: SessionState,
    pub pairing_code: Option<String>,
}

impl SessionSnapshot {
    pub fn disconnected() -> Self {
        Self {
            state: SessionState::Disconnected,
            pairing_code: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_connected_session_can_send() {
        assert!(SessionState::Connected.can_send());
        assert!(!SessionState::AwaitingPairing.can_send());
        assert!(!SessionState::Disconnected.can_send());
    }
}
