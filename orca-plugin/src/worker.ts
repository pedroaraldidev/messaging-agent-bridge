// Worker do plugin. Liga o messaging-agent-bridge enquanto o Orca estiver aberto e o mantém no ar.
// Sem painel por enquanto: a configuração vem de settings.json na pasta de dados do plugin.
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { readFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import path from 'node:path'
import type { OrcaWorkerApi } from 'orca/worker'
import { bridgeEnv, dataDirFor, normalizeSettings } from './config.ts'
import { Supervisor, type Child } from './supervisor.ts'

const API_TOKEN_KEY = 'apiToken'
const WEBHOOK_TOKEN_KEY = 'webhookToken'

let supervisor: Supervisor | null = null

export default function activate(orca: OrcaWorkerApi): void {
  const log = (line: string) => orca.log(line)
  supervisor = new Supervisor((command, args, env) => spawnBridge(command, args, env, log), log)
  void startFromSettings(orca).catch((err: unknown) => log(`o bridge não iniciou: ${message(err)}`))
}

export async function deactivate(): Promise<void> {
  supervisor?.stop()
  supervisor = null
}

async function startFromSettings(orca: OrcaWorkerApi): Promise<void> {
  const dataDir = dataDirFor(process.platform, process.env, homedir())
  const settings = normalizeSettings(await readSettings(path.join(dataDir, 'settings.json')))
  if (settings.webhookUrl === null) {
    orca.log('settings.json sem webhookUrl: o bridge não inicia')
    return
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
  supervisor?.start(settings.binary, [], env)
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

function message(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}
