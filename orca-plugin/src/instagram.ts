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

/** Conta que usa os arquivos de sempre (`instagram-token.json`, `instagram-posts.json`). */
export const MAIN_ACCOUNT = 'principal'
/** Já são rotas em `/instagram/...` no bridge. */
const RESERVED_IDS = ['account', 'accounts', 'posts', 'trends']
const MAX_HASHTAGS = 30

/**
 * Uma conta do Instagram ligada ao bridge, como fica em `instagram-accounts.json`. `groups` são
 * os grupos do WhatsApp do projeto (pedidos e aprovação); `botUrl` é o webhook do bot que atende
 * esses grupos (vem das rotas do painel).
 */
export type IgAccount = {
  id: string
  name: string
  niche: string
  hashtags: string[]
  groups: string[]
  botUrl: string | null
}

/** Arquivo das contas, ao lado do token principal. */
export function accountsFileFor(dataDir: string): string {
  return path.join(dataDir, 'instagram-accounts.json')
}

/** Arquivo do token de uma conta: a principal usa o de sempre; as outras, `instagram/<id>/`. */
export function accountTokenFileFor(dataDir: string, id: string): string {
  return id === MAIN_ACCOUNT
    ? instagramTokenFileFor(dataDir)
    : path.join(dataDir, 'instagram', id, 'instagram-token.json')
}

/** Lê `instagram-accounts.json`. Sempre devolve a principal primeiro; entradas ruins saem. */
export function parseAccounts(text: string): IgAccount[] {
  let raw: unknown[] = []
  try {
    const data = JSON.parse(text) as Record<string, unknown>
    if (Array.isArray(data.accounts)) raw = data.accounts
  } catch {
    raw = []
  }
  const list: IgAccount[] = [emptyAccount(MAIN_ACCOUNT)]
  for (const item of raw) {
    const entry = objectOf(item)
    const id = typeof entry.id === 'string' ? entry.id.trim().toLowerCase() : ''
    if (!validId(id)) continue
    const account: IgAccount = {
      id,
      name: typeof entry.name === 'string' ? entry.name.trim() : '',
      niche: typeof entry.niche === 'string' ? entry.niche.trim() : '',
      hashtags: cleanHashtags(Array.isArray(entry.hashtags) ? entry.hashtags.map(String) : []),
      groups: cleanGroups(Array.isArray(entry.groups) ? entry.groups : []),
      botUrl: typeof entry.botUrl === 'string' && /^https?:\/\//.test(entry.botUrl) ? entry.botUrl : null,
    }
    if (id === MAIN_ACCOUNT) list[0] = account
    else if (!list.some((a) => a.id === id)) list.push(account)
  }
  return list
}

/**
 * Conta vinda do painel: `id` (vazio numa conta nova: vem do nome), `name`, `niche`, `hashtags`
 * (texto com vírgulas ou espaços), `groups` (ids `…@g.us`) e `bot` (posição da rota em
 * `routes`, ou vazio para nenhum).
 */
export function accountFromPanel(input: unknown, routes: { webhookUrl: string }[]): IgAccount {
  const body = objectOf(input)
  const name = typeof body.name === 'string' ? body.name.trim().slice(0, 40) : ''
  const given = typeof body.id === 'string' ? body.id.trim().toLowerCase() : ''
  const id = given !== '' ? given : slug(name)
  if (!validId(id)) {
    throw new Error('dê um nome à conta (letras e números; não use account, accounts, posts ou trends)')
  }
  const hashtags = cleanHashtags(typeof body.hashtags === 'string' ? body.hashtags.split(/[\s,;]+/) : [])
  const groups = cleanGroups(Array.isArray(body.groups) ? body.groups : [])
  let botUrl: string | null = null
  if (body.bot !== undefined && body.bot !== null && body.bot !== '') {
    const index = Number(body.bot)
    const route = Number.isInteger(index) ? routes[index] : undefined
    if (route === undefined) throw new Error('bot desconhecido: escolha um dos bots das rotas do WhatsApp')
    botUrl = route.webhookUrl
  }
  if (botUrl !== null && groups.length === 0) throw new Error('para ligar um bot, escolha pelo menos um grupo')
  return {
    id,
    name,
    niche: typeof body.niche === 'string' ? body.niche.trim().slice(0, 300) : '',
    hashtags,
    groups,
    botUrl,
  }
}

/** Troca a conta de mesmo id, ou acrescenta no fim. */
export function upsertAccount(list: IgAccount[], account: IgAccount): IgAccount[] {
  return list.some((a) => a.id === account.id)
    ? list.map((a) => (a.id === account.id ? account : a))
    : [...list, account]
}

/** Tira uma conta. A principal não sai. */
export function removeAccount(list: IgAccount[], id: string): IgAccount[] {
  if (id === MAIN_ACCOUNT) throw new Error('a conta principal não pode ser removida: troque o token dela')
  return list.filter((a) => a.id !== id)
}

export function accountsFileContent(list: IgAccount[]): string {
  return `${JSON.stringify({ accounts: list }, null, 2)}\n`
}

/** Id de conta vindo do painel. */
export function accountId(input: unknown): string {
  const id = objectOf(input).id
  if (typeof id !== 'string' || !validId(id.trim().toLowerCase())) throw new Error('conta inválida')
  return id.trim().toLowerCase()
}

/** Sem `#`, só letras (com acento), números e `_`; sem repetidas; até 30. */
export function cleanHashtags(values: string[]): string[] {
  const out: string[] = []
  for (const value of values) {
    const tag = value.trim().replace(/^#+/, '').replace(/[^\p{L}\p{N}_]/gu, '').toLowerCase()
    if (tag !== '' && !out.includes(tag) && out.length < MAX_HASHTAGS) out.push(tag)
  }
  return out
}

function cleanGroups(values: unknown[]): string[] {
  const groups = values
    .filter((v): v is string => typeof v === 'string')
    .map((v) => v.trim())
    .filter((v) => /^[\d-]+@g\.us$/.test(v))
  return [...new Set(groups)]
}

function validId(id: string): boolean {
  return /^[a-z0-9_-]{1,32}$/.test(id) && !RESERVED_IDS.includes(id)
}

/** "Loja da Ana" → "loja-da-ana". */
export function slug(name: string): string {
  return name
    .normalize('NFD')
    .replace(/[̀-ͯ]/g, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 32)
}

function emptyAccount(id: string): IgAccount {
  return { id, name: '', niche: '', hashtags: [], groups: [], botUrl: null }
}

/**
 * Prefixo das rotas do bridge para a conta pedida pelo painel (`account`): a principal (ou nenhuma)
 * usa `/instagram`, como sempre; as outras, `/instagram/<id>`.
 */
export function accountRoute(input: unknown): string {
  const raw = objectOf(input).account
  if (raw === undefined || raw === null || raw === '' || raw === MAIN_ACCOUNT) return '/instagram'
  const id = typeof raw === 'string' ? raw.trim().toLowerCase() : ''
  if (!validId(id)) throw new Error('conta inválida')
  return `/instagram/${id}`
}
