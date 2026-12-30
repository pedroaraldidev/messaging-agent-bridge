//! Atendimento: o que aconteceu com cada mensagem que casou com a rota de um bot.

/// Resultado da entrega de uma mensagem ao webhook do bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// O webhook aceitou, na tentativa `attempts`.
    Delivered { attempts: u32 },
    /// Todas as tentativas falharam; `error` é o motivo da última (nunca a URL nem o conteúdo).
    Failed { attempts: u32, error: String },
    /// A conversa está pausada no painel: a mensagem ficou só no registro, sem ir ao bot.
    Paused,
}
