// Configuração do bridge: lida de settings.json na pasta de dados do plugin e validada aqui.
// Funções puras, sem I/O.
import path from 'node:path'

export type Settings = {
  /** Programa do bridge: nome no PATH ou caminho absoluto. */
  binary: string
  /** Endereço da API local. Só loopback. */
  bind: string
  /** Webhook do bot no Orca. Sem ele, o bridge roda mas nada chega ao bot. */
  webhookUrl: string | null
  /** Números (só dígitos) cujas conversas privadas vão ao webhook. */
  allowedNumbers: string[]
}

export const DEFAULT_SETTINGS: Settings = {
  binary: 'messaging-agent-bridge',
  bind: '127.0.0.1:8080',
  webhookUrl: null,
  allowedNumbers: [],
}

/** Valida o conteúdo de settings.json. Lança erro com uma mensagem para o usuário. */
export function normalizeSettings(input: unknown): Settings {
  const raw: Record<string, unknown> =
    typeof input === 'object' && input !== null ? (input as Record<string, unknown>) : {}

  const webhookUrl = text(raw.webhookUrl)
  if (webhookUrl !== null && !/^https?:\/\//.test(webhookUrl)) {
    throw new Error('webhookUrl precisa começar com http:// ou https://')
  }

  const bind = text(raw.bind) ?? DEFAULT_SETTINGS.bind
  if (!/^127\.0\.0\.1:\d+$/.test(bind)) {
    throw new Error('bind precisa ser 127.0.0.1 com uma porta')
  }

  const allowedNumbers = Array.isArray(raw.allowedNumbers)
    ? raw.allowedNumbers
        .filter((value): value is string => typeof value === 'string')
        .map((value) => value.replace(/\D/g, ''))
        .filter((digits) => digits !== '')
    : []

  return {
    binary: text(raw.binary) ?? DEFAULT_SETTINGS.binary,
    bind,
    webhookUrl,
    allowedNumbers,
  }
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

/** Variáveis de ambiente do bridge no modo `http`, a partir da configuração e dos segredos. */
export function bridgeEnv(
  settings: Settings,
  secrets: { apiToken: string; webhookToken: string | null; sessionDb: string },
): Record<string, string> {
  const env: Record<string, string> = {
    MODE: 'http',
    HTTP_BIND: settings.bind,
    API_TOKEN: secrets.apiToken,
    WHATSAPP_SESSION_DB: secrets.sessionDb,
    RUST_LOG: 'info',
  }
  if (settings.webhookUrl !== null) env.WEBHOOK_URL = settings.webhookUrl
  if (secrets.webhookToken) env.WEBHOOK_TOKEN = secrets.webhookToken
  if (settings.allowedNumbers.length > 0) env.ALLOWED_NUMBERS = settings.allowedNumbers.join(',')
  return env
}

/**
 * Números digitados no painel: separados por vírgula, `;` ou quebra de linha (espaços ficam, porque
 * formatam o número). Cada um vira só dígitos; repetidos e vazios saem.
 */
export function parseAllowedInput(input: string): string[] {
  const digits = input
    .split(/[,;\n]+/)
    .map((value) => value.replace(/\D/g, ''))
    .filter((value) => value !== '');
  return [...new Set(digits)];
}

function text(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null
}
