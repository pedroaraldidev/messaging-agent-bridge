// Atendimentos no painel: valida o que vem da tela antes de ir à API do bridge. Sem I/O.

/** Conversa vinda do painel: um JID do WhatsApp (`<número>@s.whatsapp.net`, `<id>@lid`...). */
export function chatOf(input: unknown): string {
  const chat = objectOf(input).chat
  if (typeof chat !== 'string' || !/^[\w.:-]{1,80}@[\w.-]{1,40}$/.test(chat.trim())) {
    throw new Error('conversa inválida')
  }
  return chat.trim()
}

/** Resposta digitada no painel. Vazia é erro. */
export function replyOf(input: unknown): { chat: string; text: string; origin: 'panel' } {
  const text = objectOf(input).text
  if (typeof text !== 'string' || text.trim() === '') throw new Error('escreva a mensagem antes de enviar')
  return { chat: chatOf(input), text, origin: 'panel' }
}

/** Reenvio ao bot: a conversa e, opcionalmente, o id da mensagem do cliente. */
export function redeliverOf(input: unknown): { chat: string; id?: string } {
  const chat = chatOf(input)
  const id = objectOf(input).id
  if (id === undefined || id === null || id === '') return { chat }
  if (typeof id !== 'string' || !/^[A-Za-z0-9_-]{1,80}$/.test(id)) throw new Error('id de mensagem inválido')
  return { chat, id }
}

/** Rota da conversa inteira na API do bridge. */
export function messagesRoute(input: unknown): string {
  return `/conversations/messages?chat=${encodeURIComponent(chatOf(input))}&limit=300`
}

function objectOf(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : {}
}
