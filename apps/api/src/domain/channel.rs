//! Canais do bridge (WhatsApp, Instagram e os que vierem). Cada canal diz o próprio estado e o
//! que dá para fazer nele.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Whatsapp,
    Instagram,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelState {
    Connected,
    Disconnected,
    AwaitingPairing,
    /// Ligado, mas falta configurar (ex.: token do Instagram não salvo).
    NotConfigured,
}

/// O que um canal faz.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Feature {
    /// Recebe e envia mensagens.
    Messages,
    /// Publica e agenda posts.
    Publish,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelStatus {
    /// Identificador usado nas rotas da API (`/instagram/...`).
    pub id: &'static str,
    pub kind: ChannelKind,
    pub state: ChannelState,
    pub features: Vec<Feature>,
    /// Conta ligada (ex.: usuário do Instagram), quando se sabe.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Motivo do estado, quando não está conectado.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
