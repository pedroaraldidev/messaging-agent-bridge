// Item da barra de status do plugin: texto e cor para o estado do bridge. Sem I/O.

export type StatusLook = { text: string; tone: 'neutral' | 'success' | 'warning' | 'danger'; tooltip: string }

/** Texto e cor do item da barra de status para o estado do bridge. */
export function statusLook(running: boolean, session: string | null): StatusLook {
  if (!running) return { text: 'WhatsApp: parado', tone: 'danger', tooltip: 'O bridge não está rodando.' }
  switch (session) {
    case 'connected':
      return { text: 'WhatsApp: conectado', tone: 'success', tooltip: 'Bridge rodando e conectado ao WhatsApp.' }
    case 'awaiting_pairing':
      return { text: 'WhatsApp: parear', tone: 'warning', tooltip: 'Abra o painel e leia o QR com o celular.' }
    case null:
      return { text: 'WhatsApp: iniciando', tone: 'neutral', tooltip: 'O bridge está subindo; a API local ainda não respondeu.' }
    default:
      return { text: 'WhatsApp: desconectado', tone: 'warning', tooltip: `Sessão: ${session}.` }
  }
}
