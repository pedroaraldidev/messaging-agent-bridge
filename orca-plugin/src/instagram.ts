// Canal Instagram no plugin: arquivo do token e ids de post vindos do painel. Funções puras.
import path from 'node:path'

/**
 * Arquivo do token do Instagram, na pasta de dados. O bridge o lê a cada chamada e grava ali o
 * token renovado; só o usuário tem acesso.
 */
export function instagramTokenFileFor(dataDir: string): string {
  return path.join(dataDir, 'instagram-token.json')
}

/**
 * Conteúdo do arquivo do token. `savedAt` diz ao bridge quando renovar. `userId` é o ID da conta
 * do Instagram, necessário com token do Facebook (`EAA…`) sem Página ligada.
 */
export function tokenFileContent(token: string, nowSecs: number, userId: string | null = null): string {
  const content: Record<string, unknown> = { token, savedAt: nowSecs }
  if (userId !== null) content.userId = userId
  return `${JSON.stringify(content)}\n`
}

/** Lê token e ID da conta de um arquivo do token, ou `null` se não der. */
export function parseTokenFile(text: string): { token: string; userId: string | null } | null {
  try {
    const data = JSON.parse(text) as Record<string, unknown>
    if (typeof data.token !== 'string' || data.token === '') return null
    return { token: data.token, userId: typeof data.userId === 'string' ? data.userId : null }
  } catch {
    return null
  }
}

/** ID da conta do Instagram vindo do painel: só números. Vazio ou ausente é `null`. */
export function instagramUserId(input: unknown): string | null {
  const raw = objectOf(input).userId
  if (raw === undefined || raw === null) return null
  const id = String(raw).trim()
  if (id === '') return null
  if (!/^\d{5,30}$/.test(id)) throw new Error('o ID da conta do Instagram tem só números')
  return id
}

/** Id de post vindo do painel. Só letras, números, `_` e `-`: vai na URL da API. */
export function postId(input: unknown): string {
  const id = objectOf(input).id
  if (typeof id !== 'string' || !/^[A-Za-z0-9_-]{1,64}$/.test(id)) throw new Error('id de post inválido')
  return id
}

function objectOf(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : {}
}
