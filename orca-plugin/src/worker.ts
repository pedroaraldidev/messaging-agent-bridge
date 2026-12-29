// Worker do plugin. Liga o messaging-agent-bridge enquanto o Orca estiver aberto e atende o painel:
// status, configuração, token do webhook e QR de pareamento.
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import path from 'node:path'
import type { OrcaWorkerApi } from 'orca/worker'
import {
  bridgeEnv,
  DEFAULT_SETTINGS,
  dataDirFor,
  normalizeSettings,
  parseAllowedInput,
  type Settings,
} from './config.ts'
import { Supervisor, type Child } from './supervisor.ts'

const API_TOKEN_KEY = 'apiToken'
const WEBHOOK_TOKEN_KEY = 'webhookToken'
const PROBE_TIMEOUT_MS = 2_000

type Context = { orca: OrcaWorkerApi; dataDir: string; supervisor: Supervisor }

let context: Context | null = null

export default function activate(orca: OrcaWorkerApi): void {
  const log = (line: string) => orca.log(line)
  const dataDir = dataDirFor(process.platform, process.env, homedir())
  const supervisor = new Supervisor((command, args, env) => spawnBridge(command, args, env, log), log)
  context = { orca, dataDir, supervisor }

  orca.panels.handle('bridge.status', (async () => statusView()) as never)
  orca.panels.handle('bridge.saveSettings', (async (input: unknown) => saveSettings(input)) as never)
  orca.panels.handle('bridge.saveWebhookToken', (async (input: unknown) => saveWebhookToken(input)) as never)
  orca.panels.handle('bridge.start', (async () => {
    await startBridge()
    return statusView()
  }) as never)
  orca.panels.handle('bridge.stop', (async () => {
    current().supervisor.stop()
    return statusView()
  }) as never)

  void startBridge().catch((err: unknown) => log(`o bridge não iniciou: ${message(err)}`))
}

export async function deactivate(): Promise<void> {
  context?.supervisor.stop()
  context = null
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
  if (settings.webhookUrl === null) {
    orca.log('sem webhook: o bridge sobe, mas nenhuma mensagem chega ao bot')
  }

  const apiToken = (await orca.secrets.get(API_TOKEN_KEY)) ?? (await createSecret(orca, API_TOKEN_KEY))
  const webhookToken = await orca.secrets.get(WEBHOOK_TOKEN_KEY)
  const env = {
    ...baseEnv(),
    ...bridgeEnv(settings, {
      apiToken,
      webhookToken,
      sessionDb: path.join(dataDir, 'whatsapp-session.db'),
    }),
  }
  supervisor.start(settings.binary, [], env)
}

async function saveSettings(input: unknown): Promise<unknown> {
  const body = objectOf(input)
  const current0 = normalizeSettings(await readSettings(settingsFile()))
  const next: Settings = normalizeSettings({
    ...current0,
    webhookUrl: stringOf(body.webhookUrl),
    allowedNumbers: parseAllowedInput(stringOf(body.allowedNumbers) ?? ''),
  })

  await mkdir(current().dataDir, { recursive: true })
  await writeFile(
    settingsFile(),
    `${JSON.stringify({ ...DEFAULT_SETTINGS, ...next }, null, 2)}\n`,
  )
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
      webhookUrl: settings.webhookUrl ?? '',
      allowedNumbers: settings.allowedNumbers.join(', '),
    },
    session,
    qrSvg,
  }
}

/** Estado da sessão segundo a API do bridge, ou `null` se ela não responde. */
async function probeSession(bind: string, apiToken: string): Promise<string | null> {
  try {
    const response = await fetch(`http://${bind}/session`, {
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
    const response = await fetch(`http://${bind}/pairing`, {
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
    const value = process.env[name]
    if (value !== undefined) env[name] = value
  }
  return env
}

async function createSecret(orca: OrcaWorkerApi, key: string): Promise<string> {
  const value = randomBytes(32).toString('hex')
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

function spawnBridge(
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
