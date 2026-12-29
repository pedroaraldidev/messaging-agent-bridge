// Worker do plugin. Liga o messaging-agent-bridge enquanto o Orca estiver aberto e atende o painel:
// status, configuração, token do webhook e QR de pareamento.
import { execFile, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { chmod, mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises'
import { homedir, userInfo } from 'node:os'
import path from 'node:path'
import type { OrcaWorkerApi } from 'orca/worker'
import {
  bridgeEnv,
  DEFAULT_SETTINGS,
  dataDirFor,
  formatRoutes,
  knowledgeDirFor,
  normalizeSettings,
  parseRoutesInput,
  seconds,
  type Settings,
} from './config.ts'
import { statusLook } from './status.ts'
import { Supervisor, type Child } from './supervisor.ts'

const API_TOKEN_KEY = 'apiToken'
/** Arquivo com o API_TOKEN, para agentes locais chamarem a API. Só o usuário lê. */
const API_TOKEN_FILE = 'api-token'
const WEBHOOK_TOKEN_KEY = 'webhookToken'
const PROBE_TIMEOUT_MS = 2_000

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
    const session = apiToken === null ? null : await probeSession(settings.bind, apiToken)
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
  const session = apiToken === null ? null : await probeSession(settings.bind, apiToken)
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
    },
    knowledgeChats: await knowledgeChats(),
    session,
    qrSvg,
  }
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
async function probeSession(bind: string, apiToken: string): Promise<string | null> {
  try {
    const response = await deps.fetch(`http://${bind}/session`, {
      headers: { Authorization: `Bearer ${apiToken}` },
      signal: AbortSignal.timeout(PROBE_TIMEOUT_MS),
    })
    if (!response.ok) return null
    const body = (await response.json()) as { state?: unknown }
    return typeof body.state === 'string' ? body.state : null
  } catch {
    return null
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
