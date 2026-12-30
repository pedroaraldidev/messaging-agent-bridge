// Worker do plugin. Liga o messaging-agent-bridge enquanto o Orca estiver aberto e atende o painel:
// status, configuração, token do webhook e QR de pareamento.
import { execFile, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { chmod, mkdir, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { homedir, userInfo } from 'node:os'
import path from 'node:path'
import type { OrcaWorkerApi } from 'orca/worker'
import {
  bridgeEnv,
  DEFAULT_SETTINGS,
  dataDirFor,
  formatRoutes,
  activityDays,
  knowledgeDirFor,
  normalizeSettings,
  parseRoutesInput,
  seconds,
  type Settings,
} from './config.ts'
import {
  accountFromPanel,
  accountId,
  accountsFileContent,
  accountRoute,
  accountsFileFor,
  accountTokenFileFor,
  instagramTokenFileFor,
  instagramUserId,
  MAIN_ACCOUNT,
  parseAccounts,
  parseTokenFile,
  postId,
  removeAccount,
  tokenFileContent,
  upsertAccount,
} from './instagram.ts'
import { chatOf, messagesRoute, redeliverOf, replyOf } from './attendance.ts'
import { statusLook } from './status.ts'
import { Supervisor, type Child } from './supervisor.ts'

const API_TOKEN_KEY = 'apiToken'
/** Arquivo com o API_TOKEN, para agentes locais chamarem a API. Só o usuário lê. */
const API_TOKEN_FILE = 'api-token'
const WEBHOOK_TOKEN_KEY = 'webhookToken'
const PROBE_TIMEOUT_MS = 2_000
/** Chamadas do painel à API do bridge (posts do Instagram). */
const API_TIMEOUT_MS = 15_000

type Context = { orca: OrcaWorkerApi; dataDir: string; supervisor: Supervisor }

/** O que o worker usa do sistema. Os testes trocam por versões falsas. */
export type Deps = {
  platform: string
  env: Record<string, string | undefined>
  homedir: () => string
  spawn: (command: string, args: string[], env: Record<string, string>, log: (line: string) => void) => Child
  fetch: typeof fetch
  restrictToUser: (file: string) => Promise<void>
  randomHex: () => string
  setInterval: (fn: () => void, ms: number) => unknown
  clearInterval: (handle: unknown) => void
  /** Hora atual em milissegundos. */
  now: () => number
}

export const realDeps: Deps = {
  platform: process.platform,
  env: process.env,
  homedir,
  spawn: spawnBridge,
  fetch: (input, init) => fetch(input, init),
  restrictToUser,
  randomHex: () => randomBytes(32).toString('hex'),
  setInterval: (fn, ms) => setInterval(fn, ms),
  clearInterval: (handle) => clearInterval(handle as ReturnType<typeof setInterval>),
  now: () => Date.now(),
}

let deps: Deps = realDeps
let context: Context | null = null

/** Troca as dependências (só para testes). */
export function useDeps(next: Deps): void {
  deps = next
}

export default function activate(orca: OrcaWorkerApi): void {
  const log = (line: string) => orca.log(line)
  const dataDir = dataDirFor(deps.platform, deps.env, deps.homedir())
  const supervisor = new Supervisor((command, args, env) => deps.spawn(command, args, env, log), log)
  context = { orca, dataDir, supervisor }

  orca.panels.handle('bridge.status', (async () => statusView()) as never)
  orca.panels.handle('bridge.saveSettings', (async (input: unknown) => saveSettings(input)) as never)
  orca.panels.handle('bridge.saveWebhookToken', (async (input: unknown) => saveWebhookToken(input)) as never)
  orca.panels.handle('bridge.start', (async () => {
    await startBridge()
    return statusView()
  }) as never)
  orca.panels.handle('bridge.deleteKnowledge', (async () => deleteKnowledge()) as never)
  orca.panels.handle('instagram.saveToken', (async (input: unknown) => saveInstagramToken(input)) as never)
  orca.panels.handle('instagram.accounts', (async () => accountsView()) as never)
  orca.panels.handle('instagram.saveAccount', (async (input: unknown) => saveAccount(input)) as never)
  orca.panels.handle('instagram.deleteAccount', (async (input: unknown) => deleteAccount(input)) as never)
  orca.panels.handle('whatsapp.groups', (async () => bridgeRequest('GET', '/groups')) as never)
  orca.panels.handle('instagram.posts', (async (input: unknown) => bridgeRequest('GET', `${accountRoute(input)}/posts`)) as never)
  orca.panels.handle('instagram.account', (async (input: unknown) => bridgeRequest('GET', `${accountRoute(input)}/account`)) as never)
  orca.panels.handle('bridge.activity', (async (input: unknown) =>
    bridgeRequest('GET', `/activity?since=${Math.floor(deps.now() / 1000) - activityDays(input) * 86_400}`)) as never)
  orca.panels.handle('instagram.cancel', (async (input: unknown) =>
    bridgeRequest('DELETE', `${accountRoute(input)}/posts/${postId(input)}`)) as never)
  orca.panels.handle('instagram.publishNow', (async (input: unknown) =>
    bridgeRequest('POST', `${accountRoute(input)}/posts/${postId(input)}/publish`)) as never)
  // Atendimentos: conversas com os bots, a conversa inteira e as ações do painel.
  orca.panels.handle('chat.list', (async () => bridgeRequest('GET', '/conversations')) as never)
  orca.panels.handle('chat.messages', (async (input: unknown) => bridgeRequest('GET', messagesRoute(input))) as never)
  orca.panels.handle('chat.pause', (async (input: unknown) =>
    bridgeRequest('POST', '/conversations/pause', { chat: chatOf(input) })) as never)
  orca.panels.handle('chat.resume', (async (input: unknown) =>
    bridgeRequest('POST', '/conversations/resume', { chat: chatOf(input) })) as never)
  orca.panels.handle('chat.redeliver', (async (input: unknown) =>
    bridgeRequest('POST', '/conversations/redeliver', redeliverOf(input))) as never)
  orca.panels.handle('chat.send', (async (input: unknown) => bridgeRequest('POST', '/messages', replyOf(input))) as never)
  orca.panels.handle('chat.read', (async (input: unknown) =>
    bridgeRequest('POST', '/messages/read', { chat: chatOf(input) })) as never)
  orca.panels.handle('bridge.stop', (async () => {
    current().supervisor.stop()
    return statusView()
  }) as never)

  void startBridge().catch((err: unknown) => log(`o bridge não iniciou: ${message(err)}`))

  // O item da barra de status faz o Orca manter este worker vivo enquanto o plugin estiver
  // ativo (sem ele, o worker é encerrado por ociosidade e o bridge morre junto). Aqui ele também
  // mostra o estado da sessão.
  statusTimer = deps.setInterval(() => void refreshStatusBar(), STATUS_POLL_MS)
  void refreshStatusBar()
}

export async function deactivate(): Promise<void> {
  if (statusTimer !== null) deps.clearInterval(statusTimer)
  statusTimer = null
  context?.supervisor.stop()
  context = null
}

const STATUS_POLL_MS = 15_000
const STATUS_ITEM = 'bridge'
let statusTimer: unknown = null

export async function refreshStatusBar(): Promise<void> {
  if (context === null) return
  const { orca, supervisor } = context
  try {
    const settings = normalizeSettings(await readSettings(settingsFile()))
    const apiToken = await orca.secrets.get(API_TOKEN_KEY)
    const session = apiToken === null ? null : (await probeSession(settings.bind, apiToken)).state
    await orca.host.call('statusBar.update', { id: STATUS_ITEM, ...statusLook(supervisor.running(), session) })
  } catch {
    // Sem barra de status (ou configuração ilegível): o bridge segue rodando do mesmo jeito.
  }
}

function current(): Context {
  if (context === null) throw new Error('o plugin não está ativo')
  return context
}

function settingsFile(): string {
  return path.join(current().dataDir, 'settings.json')
}

/** Liga o bridge com a configuração salva. Roda mesmo sem webhook, para dar para parear o telefone. */
async function startBridge(): Promise<void> {
  const { orca, dataDir, supervisor } = current()
  const settings = normalizeSettings(await readSettings(settingsFile()))
  if (settings.routes.length === 0) {
    orca.log('sem rotas de bot: o bridge sobe, mas nenhuma mensagem chega a um bot')
  } else {
    orca.log(`iniciando o bridge com ${settings.routes.length} rota(s) de bot`)
  }

  const apiToken = (await orca.secrets.get(API_TOKEN_KEY)) ?? (await createSecret(orca, API_TOKEN_KEY))
  await writeTokenFile(dataDir, apiToken).catch((err: unknown) =>
    orca.log(`não foi possível gravar o arquivo do token: ${message(err)}`),
  )
  const webhookToken = await orca.secrets.get(WEBHOOK_TOKEN_KEY)
  const env = {
    ...baseEnv(),
    ...bridgeEnv(settings, {
      apiToken,
      webhookToken,
      sessionDb: path.join(dataDir, 'whatsapp-session.db'),
      knowledgeDir: knowledgeDirFor(dataDir),
      instagramTokenFile: instagramTokenFileFor(dataDir),
    }),
  }
  supervisor.start(settings.binary, [], env)
}

async function saveSettings(input: unknown): Promise<unknown> {
  const body = objectOf(input)
  const existing = normalizeSettings(await readSettings(settingsFile()))
  // Valida as rotas do painel antes de gravar: um erro chega à tela sem tocar no arquivo.
  const next: Settings = {
    ...existing,
    routes: parseRoutesInput(stringOf(body.routes) ?? ''),
    // Campos ausentes no painel mantêm o valor salvo.
    sendIntervalSecs: seconds(body.sendIntervalSecs, 'sendIntervalSecs', existing.sendIntervalSecs),
    sendJitterSecs: seconds(body.sendJitterSecs, 'sendJitterSecs', existing.sendJitterSecs),
    knowledgeBase: typeof body.knowledgeBase === 'boolean' ? body.knowledgeBase : existing.knowledgeBase,
    markReadOnReply: typeof body.markReadOnReply === 'boolean' ? body.markReadOnReply : existing.markReadOnReply,
    conversationLog: typeof body.conversationLog === 'boolean' ? body.conversationLog : existing.conversationLog,
    channels:
      typeof body.instagram === 'boolean'
        ? { ...existing.channels, instagram: { enabled: body.instagram } }
        : existing.channels,
  }

  await mkdir(current().dataDir, { recursive: true })
  await writeFile(settingsFile(), `${JSON.stringify({ ...DEFAULT_SETTINGS, ...next }, null, 2)}\n`)
  await startBridge()
  return statusView()
}

async function saveWebhookToken(input: unknown): Promise<unknown> {
  const { orca } = current()
  const token = stringOf(objectOf(input).token)
  if (token === null) {
    await orca.secrets.delete(WEBHOOK_TOKEN_KEY)
  } else {
    await orca.secrets.set(WEBHOOK_TOKEN_KEY, token)
  }
  await startBridge()
  return statusView()
}

/** Estado para o painel. Nunca devolve tokens. */
async function statusView(): Promise<unknown> {
  const { orca, supervisor } = current()
  const hasWebhookToken = (await orca.secrets.get(WEBHOOK_TOKEN_KEY)) !== null

  let settings: Settings
  try {
    settings = normalizeSettings(await readSettings(settingsFile()))
  } catch (err) {
    return { running: supervisor.running(), hasWebhookToken, error: message(err), session: null, qrSvg: null }
  }

  const apiToken = await orca.secrets.get(API_TOKEN_KEY)
  const probe = apiToken === null ? NO_SESSION : await probeSession(settings.bind, apiToken)
  const session = probe.state
  const qrSvg = session === 'awaiting_pairing' && apiToken !== null ? await fetchQr(settings.bind, apiToken) : null

  return {
    running: supervisor.running(),
    hasWebhookToken,
    settings: {
      routes: formatRoutes(settings.routes),
      sendIntervalSecs: settings.sendIntervalSecs,
      sendJitterSecs: settings.sendJitterSecs,
      knowledgeBase: settings.knowledgeBase,
      markReadOnReply: settings.markReadOnReply,
      conversationLog: settings.conversationLog,
      instagram: settings.channels.instagram.enabled,
    },
    hasInstagramToken: await exists(instagramTokenFileFor(current().dataDir)),
    instagramUserId: parseTokenFile(await readFile(instagramTokenFileFor(current().dataDir), 'utf8').catch(() => ''))?.userId ?? null,
    channels: session === null || apiToken === null ? null : await fetchChannels(settings.bind, apiToken),
    knowledgeChats: await knowledgeChats(),
    session,
    phone: probe.phone,
    qrSvg,
  }
}

/**
 * Salva o token do Instagram no arquivo que o bridge lê (só o usuário tem acesso). Vazio remove.
 * Vale na hora, sem reiniciar o bridge. O token nunca vai para o log.
 */
async function saveInstagramToken(input: unknown): Promise<unknown> {
  const { orca, dataDir } = current()
  let token = stringOf(objectOf(input).token)
  const userId = instagramUserId(input)
  const file = instagramTokenFileFor(dataDir)
  if (token === null && userId === null) {
    await rm(file, { force: true })
    orca.log('token do Instagram removido')
    return statusView()
  }
  // Campo vazio mantém o que já está salvo (token novo não apaga o ID, e vice-versa).
  const saved = parseTokenFile(await readFile(file, 'utf8').catch(() => ''))
  if (token === null) {
    if (saved === null) throw new Error('salve o token antes do ID da conta')
    token = saved.token
  }
  if (/\s/.test(token)) throw new Error('o token não pode ter espaços: cole só o token')
  const id = userId ?? saved?.userId ?? null
  await mkdir(dataDir, { recursive: true })
  await writeFile(file, tokenFileContent(token, Math.floor(deps.now() / 1000), id), { mode: 0o600 })
  await chmod(file, 0o600)
  if (deps.platform === 'win32') await deps.restrictToUser(file)
  orca.log('token do Instagram salvo')
  return statusView()
}

/**
 * Contas do Instagram para o painel: as de `instagram-accounts.json`, se cada uma tem token, o
 * usuário (quando o bridge responde), os grupos com nome e os bots das rotas. Nunca devolve tokens
 * nem URLs de bot.
 */
async function accountsView(): Promise<unknown> {
  const { dataDir } = current()
  const settings = normalizeSettings(await readSettings(settingsFile()))
  const accounts = parseAccounts(await readFile(accountsFileFor(dataDir), 'utf8').catch(() => ''))
  const remote = (await bridgeRequest('GET', '/instagram/accounts').catch(() => [])) as { id?: string; username?: string }[]
  const groups = (await bridgeRequest('GET', '/groups').catch(() => [])) as { jid?: string; name?: string }[]
  const groupName = (jid: string) => groups.find((g) => g.jid === jid)?.name ?? null
  return {
    accounts: await Promise.all(
      accounts.map(async (account) => {
        const token = parseTokenFile(await readFile(accountTokenFileFor(dataDir, account.id), 'utf8').catch(() => ''))
        return {
          id: account.id,
          name: account.name,
          niche: account.niche,
          hashtags: account.hashtags,
          groups: account.groups.map((jid) => ({ jid, name: groupName(jid) })),
          bot: account.botUrl === null ? null : settings.routes.findIndex((r) => r.webhookUrl === account.botUrl),
          main: account.id === MAIN_ACCOUNT,
          hasToken: token !== null,
          userId: token?.userId ?? null,
          username: (Array.isArray(remote) ? remote : []).find((r) => r.id === account.id)?.username ?? null,
        }
      }),
    ),
    bots: settings.routes.map((route, index) => ({ index, numbers: route.numbers })),
  }
}

/**
 * Salva uma conta (nova ou existente) e, se vier, o token dela. Reinicia o bridge para valerem os
 * grupos e o bot.
 */
async function saveAccount(input: unknown): Promise<unknown> {
  const { dataDir } = current()
  const settings = normalizeSettings(await readSettings(settingsFile()))
  const account = accountFromPanel(input, settings.routes)
  const file = accountsFileFor(dataDir)
  const list = upsertAccount(parseAccounts(await readFile(file, 'utf8').catch(() => '')), account)
  const body = objectOf(input)
  const token = stringOf(body.token)
  const userId = instagramUserId(input)
  if (token !== null || userId !== null) {
    await writeAccountToken(accountTokenFileFor(dataDir, account.id), token, userId)
  }
  await writePrivate(file, accountsFileContent(list))
  current().orca.log(`conta do Instagram salva: ${account.id}`)
  await startBridge()
  return accountsView()
}

/** Tira uma conta (não a principal) e apaga o token dela. Os posts dela ficam no disco. */
async function deleteAccount(input: unknown): Promise<unknown> {
  const { dataDir } = current()
  const id = accountId(input)
  const file = accountsFileFor(dataDir)
  const list = removeAccount(parseAccounts(await readFile(file, 'utf8').catch(() => '')), id)
  await writePrivate(file, accountsFileContent(list))
  await rm(accountTokenFileFor(dataDir, id), { force: true })
  current().orca.log(`conta do Instagram removida: ${id}`)
  await startBridge()
  return accountsView()
}

/** Grava o token de uma conta. Campo vazio mantém o que já está salvo. */
async function writeAccountToken(file: string, newToken: string | null, userId: string | null): Promise<void> {
  const saved = parseTokenFile(await readFile(file, 'utf8').catch(() => ''))
  const token = newToken ?? saved?.token ?? null
  if (token === null) throw new Error('salve o token antes do ID da conta')
  if (/\s/.test(token)) throw new Error('o token não pode ter espaços: cole só o token')
  await writePrivate(file, tokenFileContent(token, Math.floor(deps.now() / 1000), userId ?? saved?.userId ?? null))
}

/** Arquivo que só o usuário lê (tokens e URLs de bot). */
async function writePrivate(file: string, content: string): Promise<void> {
  await mkdir(path.dirname(file), { recursive: true })
  await writeFile(file, content, { mode: 0o600 })
  await chmod(file, 0o600)
  if (deps.platform === 'win32') await deps.restrictToUser(file)
}

/** Chama a API local do bridge pelo painel. Erro da API vira um `Error` com a mensagem dela. */
async function bridgeRequest(method: string, route: string, body?: unknown): Promise<unknown> {
  const { orca } = current()
  const settings = normalizeSettings(await readSettings(settingsFile()))
  const apiToken = await orca.secrets.get(API_TOKEN_KEY)
  if (apiToken === null) throw new Error('o bridge ainda não iniciou')
  const headers: Record<string, string> = { Authorization: `Bearer ${apiToken}` }
  if (body !== undefined) headers['Content-Type'] = 'application/json'
  let response: Response
  try {
    response = await deps.fetch(`http://${settings.bind}${route}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(API_TIMEOUT_MS),
    })
  } catch {
    throw new Error('a API do bridge não respondeu: confira se ele está rodando')
  }
  const data = (await response.json().catch(() => null)) as { error?: unknown } | null
  if (!response.ok) {
    throw new Error(typeof data?.error === 'string' ? data.error : `o bridge respondeu HTTP ${response.status}`)
  }
  return data
}

/** Canais ligados no bridge e o estado de cada um, ou `null` se a API não responde. */
async function fetchChannels(bind: string, apiToken: string): Promise<unknown[] | null> {
  try {
    const response = await deps.fetch(`http://${bind}/channels`, {
      headers: { Authorization: `Bearer ${apiToken}` },
      signal: AbortSignal.timeout(PROBE_TIMEOUT_MS),
    })
    if (!response.ok) return null
    const body = (await response.json()) as unknown
    return Array.isArray(body) ? body : null
  } catch {
    return null
  }
}

async function exists(file: string): Promise<boolean> {
  return stat(file).then(
    () => true,
    () => false,
  )
}

/** Quantas conversas a base de conhecimento tem gravadas (0 se ela não existe). */
async function knowledgeChats(): Promise<number> {
  try {
    const files = await readdir(knowledgeDirFor(current().dataDir))
    return files.filter((name) => name.endsWith('.jsonl')).length
  } catch {
    return 0
  }
}

/** Apaga a base de conhecimento. Só com a opção desligada, para o bridge não estar gravando nela. */
async function deleteKnowledge(): Promise<unknown> {
  const { orca, dataDir } = current()
  const settings = normalizeSettings(await readSettings(settingsFile()))
  if (settings.knowledgeBase) {
    throw new Error('desligue a base de conhecimento antes de apagá-la')
  }
  await rm(knowledgeDirFor(dataDir), { recursive: true, force: true })
  orca.log('base de conhecimento apagada')
  return statusView()
}

/** Estado da sessão segundo a API do bridge, ou `null` se ela não responde. */
type SessionInfo = { state: string | null; phone: string | null }
const NO_SESSION: SessionInfo = { state: null, phone: null }

/** Estado da sessão e número conectado segundo a API do bridge; `null` no que ela não responder. */
async function probeSession(bind: string, apiToken: string): Promise<SessionInfo> {
  try {
    const response = await deps.fetch(`http://${bind}/session`, {
      headers: { Authorization: `Bearer ${apiToken}` },
      signal: AbortSignal.timeout(PROBE_TIMEOUT_MS),
    })
    if (!response.ok) return NO_SESSION
    const body = (await response.json()) as { state?: unknown; phone?: unknown }
    return {
      state: typeof body.state === 'string' ? body.state : null,
      phone: typeof body.phone === 'string' ? body.phone : null,
    }
  } catch {
    return NO_SESSION
  }
}

async function fetchQr(bind: string, apiToken: string): Promise<string | null> {
  try {
    const response = await deps.fetch(`http://${bind}/pairing`, {
      headers: { Authorization: `Bearer ${apiToken}` },
      signal: AbortSignal.timeout(PROBE_TIMEOUT_MS),
    })
    if (!response.ok) return null
    const svg = await response.text()
    return svg.startsWith('<svg') ? svg : null
  } catch {
    return null
  }
}

/** Ambiente mínimo do processo: o bridge não herda o resto do ambiente do Orca. */
function baseEnv(): Record<string, string> {
  const keep = ['PATH', 'SystemRoot', 'HOME', 'USERPROFILE', 'LOCALAPPDATA']
  const env: Record<string, string> = {}
  for (const name of keep) {
    const value = deps.env[name]
    if (value !== undefined) env[name] = value
  }
  return env
}

/**
 * Grava o API_TOKEN em `<dataDir>/api-token`, só quando muda, com acesso apenas do usuário
 * (0600; no Windows, ACL sem herança só com o usuário). O token nunca vai para o log.
 */
async function writeTokenFile(dataDir: string, token: string): Promise<void> {
  const file = path.join(dataDir, API_TOKEN_FILE)
  const existing = await readFile(file, 'utf8').catch(() => null)
  if (existing?.trim() === token) return
  await mkdir(dataDir, { recursive: true })
  await writeFile(file, token, { mode: 0o600 })
  await chmod(file, 0o600)
  if (deps.platform === 'win32') await deps.restrictToUser(file)
  current().orca.log(`token da API gravado em ${file}`)
}

/** Tira a herança de permissões e deixa só o usuário atual com acesso ao arquivo. */
export function restrictToUser(file: string): Promise<void> {
  const user = userInfo().username
  return new Promise((resolve, reject) => {
    execFile('icacls', [file, '/inheritance:r', '/grant:r', `${user}:F`], { windowsHide: true }, (err) =>
      err ? reject(new Error(`icacls falhou: ${err.message}`)) : resolve(),
    )
  })
}

async function createSecret(orca: OrcaWorkerApi, key: string): Promise<string> {
  const value = deps.randomHex()
  await orca.secrets.set(key, value)
  return value
}

async function readSettings(file: string): Promise<unknown> {
  try {
    return JSON.parse(await readFile(file, 'utf8')) as unknown
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') return {}
    throw err
  }
}

export function spawnBridge(
  command: string,
  args: string[],
  env: Record<string, string>,
  log: (line: string) => void,
): Child {
  const child = spawn(command, args, { env, stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
  for (const stream of [child.stdout, child.stderr]) {
    stream?.on('data', (chunk: Buffer) => {
      for (const line of chunk.toString().split(/\r?\n/)) {
        if (line !== '') log(line)
      }
    })
  }
  return {
    kill: () => {
      child.kill()
    },
    onExit: (listener) => {
      child.on('exit', (code) => listener(code))
    },
  }
}

function objectOf(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : {}
}

/** Texto vindo do painel; vazio ou fora de texto vira `null`. */
function stringOf(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null
}

function message(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}
