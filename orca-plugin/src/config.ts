// Configuração do bridge: lida de settings.json na pasta de dados do plugin e validada aqui.
// Funções puras, sem I/O.
import path from 'node:path'

/**
 * Um bot do Orca e quem ele atende. `numbers` tem números só com dígitos, e `*` quer dizer
 * qualquer número. A URL é a do webhook do bot, copiada do Orca: ela dá acesso ao bot.
 */
export type Route = {
  webhookUrl: string
  numbers: string[]
}

/** Canais além do WhatsApp (que está sempre ligado). Cada um liga e desliga sozinho. */
export type Channels = {
  /** Publicar e agendar posts no Instagram (conta profissional, API oficial da Meta). */
  instagram: { enabled: boolean }
}

export type Settings = {
  /** Programa do bridge: nome no PATH ou caminho absoluto. */
  binary: string
  /** Endereço da API local. Só loopback. */
  bind: string
  /** Bots e os números que cada um atende. Sem rotas, nada chega a bot nenhum. */
  routes: Route[]
  /** Pausa mínima, em segundos, entre envios pela API a números diferentes. Zero desliga. */
  sendIntervalSecs: number
  /** Variação aleatória, em segundos, somada à pausa (de zero até este valor). */
  sendJitterSecs: number
  /**
   * Usar as mensagens do WhatsApp como base de conhecimento local. Ligado, o bridge grava o
   * histórico e as mensagens novas em `<pasta de dados>/knowledge`; nada disso vai ao webhook.
   */
  knowledgeBase: boolean
  /** Quando o bot responde numa conversa, marcar como lidas (tiques azuis) as mensagens dela. */
  markReadOnReply: boolean
  /**
   * Registro de atendimentos para o painel: o texto das conversas com os bots, por 30 dias, só
   * nesta máquina (`conversations.jsonl` ao lado da sessão).
   */
  conversationLog: boolean
  channels: Channels
}

export const DEFAULT_SETTINGS: Settings = {
  binary: 'messaging-agent-bridge',
  bind: '127.0.0.1:8080',
  routes: [],
  sendIntervalSecs: 20,
  sendJitterSecs: 20,
  knowledgeBase: false,
  markReadOnReply: true,
  conversationLog: true,
  channels: { instagram: { enabled: false } },
}

/** Valida o conteúdo de settings.json. Lança erro com uma mensagem para o usuário. */
export function normalizeSettings(input: unknown): Settings {
  const raw: Record<string, unknown> =
    typeof input === 'object' && input !== null ? (input as Record<string, unknown>) : {}

  const bind = text(raw.bind) ?? DEFAULT_SETTINGS.bind
  if (!/^127\.0\.0\.1:\d+$/.test(bind)) {
    throw new Error('bind precisa ser 127.0.0.1 com uma porta')
  }

  return {
    binary: text(raw.binary) ?? DEFAULT_SETTINGS.binary,
    bind,
    routes: Array.isArray(raw.routes) ? routesFrom(raw.routes) : legacyRoutes(raw),
    sendIntervalSecs: seconds(raw.sendIntervalSecs, 'sendIntervalSecs', DEFAULT_SETTINGS.sendIntervalSecs),
    sendJitterSecs: seconds(raw.sendJitterSecs, 'sendJitterSecs', DEFAULT_SETTINGS.sendJitterSecs),
    knowledgeBase: raw.knowledgeBase === true,
    markReadOnReply: raw.markReadOnReply !== false,
    conversationLog: raw.conversationLog !== false,
    channels: { instagram: { enabled: channelEnabled(raw.channels, 'instagram') } },
  }
}

/** `channels.<nome>.enabled === true` em settings.json. Ausente: desligado. */
function channelEnabled(channels: unknown, name: string): boolean {
  if (typeof channels !== 'object' || channels === null) return false
  const channel = (channels as Record<string, unknown>)[name]
  return typeof channel === 'object' && channel !== null && (channel as Record<string, unknown>).enabled === true
}

/** Pasta da base de conhecimento, dentro da pasta de dados do plugin. */
export function knowledgeDirFor(dataDir: string): string {
  return path.join(dataDir, 'knowledge')
}

/** Segundos inteiros de 0 a 86400; ausente usa o padrão. Aceita número ou texto (do painel). */
export function seconds(value: unknown, name: string, fallback: number): number {
  if (value === undefined || value === null || value === '') return fallback
  const parsed = typeof value === 'number' ? value : Number(String(value).trim())
  if (!Number.isInteger(parsed) || parsed < 0 || parsed > 86_400) {
    throw new Error(`${name} precisa ser um número inteiro de segundos, de 0 a 86400`)
  }
  return parsed
}

/** Rotas salvas como lista. Cada uma precisa de uma URL http(s) e de pelo menos um número. */
function routesFrom(list: unknown[]): Route[] {
  return list.map((item) => {
    const entry = typeof item === 'object' && item !== null ? (item as Record<string, unknown>) : {}
    const webhookUrl = text(entry.webhookUrl) ?? ''
    checkUrl(webhookUrl)
    const numbers = normalizeNumbers(Array.isArray(entry.numbers) ? entry.numbers : [])
    if (numbers.length === 0) throw new Error('cada rota precisa de pelo menos um número, ou *')
    return { webhookUrl, numbers }
  })
}

/** Formato antigo, com um webhook só: vira uma rota. */
function legacyRoutes(raw: Record<string, unknown>): Route[] {
  const webhookUrl = text(raw.webhookUrl)
  if (webhookUrl === null) return []
  checkUrl(webhookUrl)
  const listed = Array.isArray(raw.allowedNumbers) ? raw.allowedNumbers : []
  const numbers = normalizeNumbers(raw.allowAnyone === true ? [...listed, '*'] : listed)
  return [{ webhookUrl, numbers }]
}

/**
 * Texto do painel, uma rota por linha: `URL do webhook | números`. Números separados por vírgula
 * ou `;`, com ou sem DDI e símbolos. `*` vale para qualquer número.
 */
export function parseRoutesInput(input: string): Route[] {
  const routes: Route[] = []
  for (const raw of input.split('\n')) {
    const line = raw.trim()
    if (line === '') continue
    const bar = line.indexOf('|')
    if (bar < 0) throw new Error('cada linha precisa ser "URL do webhook | números"')
    const webhookUrl = line.slice(0, bar).trim()
    checkUrl(webhookUrl)
    const numbers = normalizeNumbers(line.slice(bar + 1).split(/[,;]/))
    if (numbers.length === 0) throw new Error('cada rota precisa de pelo menos um número, ou *')
    routes.push({ webhookUrl, numbers })
  }
  return routes
}

/** O inverso de `parseRoutesInput`, para mostrar as rotas salvas no painel. */
export function formatRoutes(routes: Route[]): string {
  return routes.map((route) => `${route.webhookUrl} | ${route.numbers.join(', ')}`).join('\n')
}

/**
 * Pasta de dados do plugin: sessão do WhatsApp, mídia e settings.json.
 * Windows: %LOCALAPPDATA%; macOS: ~/Library/Application Support; Linux: $XDG_DATA_HOME ou ~/.local/share.
 */
export function dataDirFor(
  platform: string,
  env: Record<string, string | undefined>,
  home: string,
): string {
  const name = 'messaging-agent-bridge'
  if (platform === 'win32') {
    return path.win32.join(env.LOCALAPPDATA ?? path.win32.join(home, 'AppData', 'Local'), name)
  }
  if (platform === 'darwin') {
    return path.posix.join(home, 'Library', 'Application Support', name)
  }
  return path.posix.join(env.XDG_DATA_HOME ?? path.posix.join(home, '.local', 'share'), name)
}

/**
 * Variáveis de ambiente do bridge no modo `http`. As rotas vão em `WEBHOOK_ROUTES`, e o token do
 * webhook vale para todas elas.
 */
export function bridgeEnv(
  settings: Settings,
  secrets: {
    apiToken: string
    webhookToken: string | null
    sessionDb: string
    knowledgeDir?: string
    instagramTokenFile?: string
  },
): Record<string, string> {
  const env: Record<string, string> = {
    MODE: 'http',
    HTTP_BIND: settings.bind,
    API_TOKEN: secrets.apiToken,
    WHATSAPP_SESSION_DB: secrets.sessionDb,
    RUST_LOG: 'info',
    SEND_INTERVAL_SECS: String(settings.sendIntervalSecs),
    SEND_JITTER_SECS: String(settings.sendJitterSecs),
    MARK_READ_ON_REPLY: settings.markReadOnReply ? 'true' : 'false',
    CONVERSATION_LOG: settings.conversationLog ? 'true' : 'false',
  }
  if (settings.routes.length > 0) {
    env.WEBHOOK_ROUTES = JSON.stringify(
      settings.routes.map((route) => ({ url: route.webhookUrl, numbers: route.numbers })),
    )
  }
  if (secrets.webhookToken) env.WEBHOOK_TOKEN = secrets.webhookToken
  // Desligada, a variável não existe: o bridge não grava nada.
  if (settings.knowledgeBase && secrets.knowledgeDir) env.KNOWLEDGE_DIR = secrets.knowledgeDir
  // Canal Instagram: o bridge só o liga com a variável; o token fica no arquivo, não no ambiente.
  if (settings.channels.instagram.enabled && secrets.instagramTokenFile) {
    env.INSTAGRAM_TOKEN_FILE = secrets.instagramTokenFile
  }
  return env
}

function checkUrl(url: string): void {
  if (!/^https?:\/\//.test(url)) {
    throw new Error('a URL do webhook precisa começar com http:// ou https://')
  }
}

/** Números e `*`, só com dígitos; vazios e repetidos saem. */
function normalizeNumbers(values: unknown[]): string[] {
  const numbers = values
    .filter((value): value is string => typeof value === 'string')
    .map((value) => value.trim())
    .map((value) => (value === '*' ? '*' : value.replace(/\D/g, '')))
    .filter((value) => value !== '')
  return [...new Set(numbers)]
}

function text(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null
}

/** Dias de atividade pedidos pelo painel: de 1 a 90, padrão 7. */
export function activityDays(input: unknown): number {
  const raw = typeof input === 'object' && input !== null ? (input as Record<string, unknown>).days : undefined
  const days = Number(raw)
  return Number.isInteger(days) && days >= 1 && days <= 90 ? days : 7
}
