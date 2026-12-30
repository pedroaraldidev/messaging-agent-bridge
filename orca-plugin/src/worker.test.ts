import assert from 'node:assert/strict'
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { afterEach, beforeEach, test } from 'node:test'
import type { Child } from './supervisor.ts'
import activate, {
  deactivate,
  type Deps,
  realDeps,
  refreshStatusBar,
  listOrcaRepos,
  restrictToUser,
  spawnBridge,
  useDeps,
} from './worker.ts'

type Handler = (input?: unknown) => Promise<unknown>

/** Orca falso: guarda handlers, segredos, chamadas ao host e o log. */
function fakeOrca(options: { secretsGet?: (key: string) => Promise<string | null>; hostCall?: () => Promise<unknown> } = {}) {
  const handlers = new Map<string, Handler>()
  const secrets = new Map<string, string>()
  const logs: string[] = []
  const hostCalls: unknown[] = []
  const orca = {
    logs,
    log: (line: string) => logs.push(line),
    panels: { handle: (name: string, fn: Handler) => handlers.set(name, fn) },
    secrets: {
      get: options.secretsGet ?? (async (key: string) => secrets.get(key) ?? null),
      set: async (key: string, value: string) => void secrets.set(key, value),
      delete: async (key: string) => void secrets.delete(key),
    },
    host: {
      call:
        options.hostCall ??
        (async (method: string, params: unknown) => {
          hostCalls.push({ method, params })
          return { ok: true }
        }),
    },
  }
  return { orca: orca as never, handlers, secrets, logs, hostCalls }
}

type Spawned = { command: string; env: Record<string, string>; killed: boolean; exit?: (code: number | null) => void }

let dir: string
let spawned: Spawned[]
let restricted: string[]
let intervals: { fn: () => void; cleared: boolean }[]
let fetchImpl: (url: string, init?: RequestInit) => Promise<Response>
const reposJson = JSON.stringify({
  ok: true,
  result: {
    repos: [
      { id: 'r1', path: 'C:\\code\\site', displayName: 'site', kind: 'git' },
      { id: 'r2', path: 'C:\\code\\api', displayName: '', kind: 'git' },
    ],
  },
})

function deps(overrides: Partial<Deps> = {}): Deps {
  return {
    platform: 'win32',
    env: { LOCALAPPDATA: dir, PATH: '/bin', HOME: undefined },
    homedir: () => dir,
    spawn: (command, _args, env): Child => {
      const child: Spawned = { command, env, killed: false }
      spawned.push(child)
      return {
        kill: () => {
          child.killed = true
        },
        onExit: (listener) => {
          child.exit = listener
        },
      }
    },
    fetch: ((url: string, init?: RequestInit) => fetchImpl(url, init)) as typeof fetch,
    restrictToUser: async (file) => void restricted.push(file),
    randomHex: () => 'a'.repeat(64),
    now: () => 1_700_000_000_000,
    setInterval: (fn) => {
      const timer = { fn, cleared: false }
      intervals.push(timer)
      return timer
    },
    clearInterval: (handle) => {
      ;(handle as { cleared: boolean }).cleared = true
    },
    orcaRepos: async () => reposJson,
    ...overrides,
  }
}

const dataDir = () => path.join(dir, 'messaging-agent-bridge')
const settingsPath = () => path.join(dataDir(), 'settings.json')
/** Espera o início assíncrono do worker terminar (o bridge subiu ou o erro foi logado). */
async function flush(logs?: string[]) {
  const before = spawned.length
  for (let i = 0; i < 200; i++) {
    await new Promise((resolve) => setTimeout(resolve, 10))
    if (spawned.length > before) break
    if (logs?.some((l) => l.startsWith('o bridge não iniciou'))) break
  }
  await new Promise((resolve) => setTimeout(resolve, 30))
}

beforeEach(async () => {
  dir = await mkdtemp(path.join(tmpdir(), 'mab-worker-'))
  spawned = []
  restricted = []
  intervals = []
  fetchImpl = async () => {
    throw new Error('sem rede')
  }
})

afterEach(async () => {
  await deactivate()
  useDeps(realDeps)
  await rm(dir, { recursive: true, force: true })
})

test('ativa: cria o token, grava o arquivo restrito, sobe o bridge e liga a barra de status', async () => {
  useDeps(deps())
  const { orca, handlers, secrets, logs, hostCalls } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  assert.equal(secrets.get('apiToken'), 'a'.repeat(64))
  const tokenFile = path.join(dataDir(), 'api-token')
  assert.equal(await readFile(tokenFile, 'utf8'), 'a'.repeat(64))
  assert.deepEqual(restricted, [tokenFile])
  assert.ok(logs.some((l) => l.includes('sem rotas de bot')))
  assert.ok(logs.some((l) => l.includes('token da API gravado')))
  assert.ok(!logs.some((l) => l.includes('a'.repeat(64))), 'o token nunca vai para o log')

  assert.equal(spawned.length, 1)
  assert.equal(spawned[0].command, 'messaging-agent-bridge')
  assert.equal(spawned[0].env.PATH, '/bin')
  assert.equal(spawned[0].env.HOME, undefined)
  assert.equal(spawned[0].env.KNOWLEDGE_DIR, undefined)
  // A primeira atualização roda antes de o bridge subir.
  assert.equal((hostCalls[0] as { params: { text: string } }).params.text, 'WhatsApp: parado')

  assert.equal(handlers.size, 29)

  // O timer da barra de status chama a atualização de novo; desativar para tudo.
  intervals[0].fn()
  await flush()
  assert.equal(hostCalls.length, 2)
  assert.equal((hostCalls[1] as { params: { text: string } }).params.text, 'WhatsApp: iniciando')
  await deactivate()
  assert.equal(intervals[0].cleared, true)
  assert.equal(spawned[0].killed, true)
  await refreshStatusBar() // sem contexto: não faz nada
  await deactivate() // de novo, sem timer
  await assert.rejects(handlers.get('bridge.status')!(), /não está ativo/)
})

test('não regrava o arquivo do token igual e não usa icacls fora do Windows', async () => {
  await mkdir(dataDir(), { recursive: true })
  await writeFile(path.join(dataDir(), 'api-token'), 'b'.repeat(64))
  useDeps(deps({ platform: 'linux', env: { XDG_DATA_HOME: dir } }))
  const { orca, secrets, logs } = fakeOrca()
  secrets.set('apiToken', 'b'.repeat(64))
  activate(orca)
  await flush(logsOf(orca))
  assert.ok(!logs.some((l) => l.includes('token da API gravado')))

  // Token novo: grava, sem icacls.
  secrets.set('apiToken', 'c'.repeat(64))
  await fakeOrcaStart(orca)
  assert.equal(await readFile(path.join(dataDir(), 'api-token'), 'utf8'), 'c'.repeat(64))
  assert.deepEqual(restricted, [])
})

function logsOf(orca: never): string[] {
  return (orca as unknown as { logs?: string[] }).logs ?? []
}

async function fakeOrcaStart(orca: never) {
  // Reativa para rodar startBridge de novo com o mesmo Orca.
  await deactivate()
  activate(orca)
  await flush(logsOf(orca))
}

test('falha ao restringir o arquivo vira log, e o bridge sobe mesmo assim', async () => {
  useDeps(deps({ restrictToUser: async () => Promise.reject(new Error('icacls falhou: x')) }))
  const { orca, logs } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  assert.ok(logs.some((l) => l.includes('não foi possível gravar o arquivo do token: icacls falhou: x')))
  assert.equal(spawned.length, 1)
})

test('erro ao iniciar vira log, inclusive erro que não é Error', async () => {
  useDeps(deps())
  const { orca, logs } = fakeOrca({ secretsGet: async () => Promise.reject('cofre fechado') })
  activate(orca)
  await flush(logsOf(orca))
  assert.ok(logs.some((l) => l === 'o bridge não iniciou: cofre fechado'))
})

test('a barra de status ignora erros do host', async () => {
  useDeps(deps())
  const { orca } = fakeOrca({ hostCall: async () => Promise.reject(new Error('sem barra')) })
  activate(orca)
  await flush(logsOf(orca))
  await refreshStatusBar()
})

test('status com sessão pareando mostra o QR; respostas ruins viram null', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  fetchImpl = async (url) =>
    url.endsWith('/session')
      ? Response.json({ state: 'awaiting_pairing' })
      : new Response('<svg>qr</svg>')
  let view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.session, 'awaiting_pairing')
  assert.equal(view.qrSvg, '<svg>qr</svg>')
  assert.equal(view.running, true)
  assert.equal(view.hasWebhookToken, false)
  assert.equal(view.knowledgeChats, 0)
  assert.deepEqual(view.settings, {
    routes: '',
    sendIntervalSecs: 20,
    sendJitterSecs: 20,
    knowledgeBase: false,
    markReadOnReply: true,
    conversationLog: true,
    groupProjects: {},
    instagram: false,
  })
  assert.equal(view.hasInstagramToken, false)
  assert.equal(view.channels, null)

  fetchImpl = async (url) =>
    url.endsWith('/session') ? Response.json({ state: 'awaiting_pairing' }) : new Response('nada')
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.qrSvg, null)

  fetchImpl = async (url) =>
    url.endsWith('/session') ? Response.json({ state: 'awaiting_pairing' }) : new Response('', { status: 500 })
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.qrSvg, null)

  fetchImpl = async (url) => {
    if (url.endsWith('/session')) return Response.json({ state: 'awaiting_pairing' })
    throw new Error('caiu')
  }
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.qrSvg, null)

  fetchImpl = async () => Response.json({ state: 42 })
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.session, null)

  fetchImpl = async () => new Response('', { status: 401 })
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.session, null)
  assert.equal(view.qrSvg, null)
})

test('status sem token da API não consulta a sessão', async () => {
  useDeps(deps())
  const { orca, handlers, secrets } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  secrets.delete('apiToken')
  await refreshStatusBar()
  const view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.session, null)
})

test('settings.json inválido: o status mostra o erro em vez de quebrar', async () => {
  await mkdir(dataDir(), { recursive: true })
  await writeFile(settingsPath(), '{ quebrado')
  useDeps(deps())
  const { orca, handlers, logs } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  assert.ok(logs.some((l) => l.startsWith('o bridge não iniciou:')))
  const view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(typeof view.error, 'string')
  assert.equal(view.session, null)
})

test('salvar configuração grava, reinicia o bridge e passa a pasta da base quando ligada', async () => {
  useDeps(deps())
  const { orca, handlers, logs } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  await handlers.get('bridge.saveSettings')!({
    routes: 'https://bot/hook | 5511999000002',
    sendIntervalSecs: '0',
    sendJitterSecs: 5,
    knowledgeBase: true,
    markReadOnReply: false,
  })
  const saved = JSON.parse(await readFile(settingsPath(), 'utf8'))
  assert.deepEqual(saved.routes, [{ webhookUrl: 'https://bot/hook', numbers: ['5511999000002'] }])
  assert.equal(saved.sendIntervalSecs, 0)
  assert.equal(saved.sendJitterSecs, 5)
  assert.equal(saved.knowledgeBase, true)
  assert.ok(logs.some((l) => l.includes('1 rota(s) de bot')))
  const last = spawned.at(-1)!
  assert.equal(last.env.KNOWLEDGE_DIR, path.join(dataDir(), 'knowledge'))
  assert.equal(last.env.SEND_INTERVAL_SECS, '0')
  assert.equal(last.env.MARK_READ_ON_REPLY, 'false')

  // Campos ausentes mantêm o que estava salvo.
  await handlers.get('bridge.saveSettings')!({ routes: 'https://bot/hook | 5511999000002' })
  const kept = JSON.parse(await readFile(settingsPath(), 'utf8'))
  assert.equal(kept.knowledgeBase, true)
  assert.equal(kept.sendJitterSecs, 5)
  assert.equal(kept.markReadOnReply, false)

  await assert.rejects(handlers.get('bridge.saveSettings')!({ routes: 'sem barra' }), /URL do webhook/)
  // Corpo que não é objeto: grava sem rotas (o bridge sobe para parear).
  await handlers.get('bridge.saveSettings')!('nada')
  assert.deepEqual(JSON.parse(await readFile(settingsPath(), 'utf8')).routes, [])
})

test('token do webhook: salvar e remover', async () => {
  useDeps(deps())
  const { orca, handlers, secrets } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  let view = (await handlers.get('bridge.saveWebhookToken')!({ token: '  segredo ' })) as Record<string, unknown>
  assert.equal(secrets.get('webhookToken'), 'segredo')
  assert.equal(view.hasWebhookToken, true)
  assert.equal(spawned.at(-1)!.env.WEBHOOK_TOKEN, 'segredo')
  view = (await handlers.get('bridge.saveWebhookToken')!({ token: '' })) as Record<string, unknown>
  assert.equal(secrets.has('webhookToken'), false)
  assert.equal(view.hasWebhookToken, false)
})

test('iniciar e parar pelo painel', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  let view = (await handlers.get('bridge.stop')!()) as Record<string, unknown>
  assert.equal(view.running, false)
  view = (await handlers.get('bridge.start')!()) as Record<string, unknown>
  assert.equal(view.running, true)
})

test('base de conhecimento: conta conversas e só apaga com a opção desligada', async () => {
  const knowledge = path.join(dataDir(), 'knowledge')
  await mkdir(knowledge, { recursive: true })
  await writeFile(path.join(knowledge, 'a.jsonl'), '{}\n')
  await writeFile(path.join(knowledge, 'b.jsonl'), '{}\n')
  await writeFile(path.join(knowledge, 'nota.txt'), 'x')
  await writeFile(settingsPath(), JSON.stringify({ knowledgeBase: true }))
  useDeps(deps())
  const { orca, handlers, logs } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  let view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.knowledgeChats, 2)
  await assert.rejects(handlers.get('bridge.deleteKnowledge')!(), /desligue a base/)

  await writeFile(settingsPath(), JSON.stringify({ knowledgeBase: false }))
  view = (await handlers.get('bridge.deleteKnowledge')!()) as Record<string, unknown>
  assert.equal(view.knowledgeChats, 0)
  await assert.rejects(stat(knowledge))
  assert.ok(logs.includes('base de conhecimento apagada'))
})

test('readSettings repassa erros que não são de arquivo ausente', async () => {
  // Uma pasta no lugar do settings.json: ler falha com EISDIR (ou EPERM no Windows).
  await mkdir(settingsPath(), { recursive: true })
  useDeps(deps())
  const { orca, handlers, logs } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  assert.ok(logs.some((l) => l.startsWith('o bridge não iniciou:')))
  const view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(typeof view.error, 'string')
})

test('spawnBridge repassa a saída linha a linha e avisa a saída do processo', async () => {
  const logs: string[] = []
  const child = spawnBridge(process.execPath, ['-e', 'console.log("um\\n\\ndois"); console.error("tres")'], { PATH: '' }, (l) => logs.push(l))
  const code = await new Promise<number | null>((resolve) => child.onExit(resolve))
  assert.equal(code, 0)
  assert.deepEqual(logs.sort(), ['dois', 'tres', 'um'])

  const sleeper = spawnBridge(process.execPath, ['-e', 'setTimeout(() => {}, 60000)'], {}, () => undefined)
  const exited = new Promise<number | null>((resolve) => sleeper.onExit(resolve))
  sleeper.kill()
  await exited
})

test('restrictToUser roda o icacls e rejeita quando ele falha', async () => {
  const file = path.join(dir, 'arquivo')
  await writeFile(file, 'x')
  if (process.platform === 'win32') {
    await restrictToUser(file)
  }
  await assert.rejects(restrictToUser(path.join(dir, 'nao-existe', 'arquivo')), /icacls falhou/)
})

test('as dependências reais funcionam', async () => {
  assert.match(realDeps.randomHex(), /^[0-9a-f]{64}$/)
  assert.equal(typeof realDeps.homedir(), 'string')
  let ran = false
  const timer = realDeps.setInterval(() => {
    ran = true
  }, 1)
  await new Promise((resolve) => setTimeout(resolve, 20))
  realDeps.clearInterval(timer)
  assert.equal(ran, true)
  assert.equal(typeof realDeps.now(), 'number')
  await assert.rejects(realDeps.fetch('http://127.0.0.1:1/'))
})

test('instagram: token salvo restrito e fora do log, depois removido', async () => {
  useDeps(deps())
  const { orca, handlers, logs } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  const file = path.join(dataDir(), 'instagram-token.json')

  let view = (await handlers.get('instagram.saveToken')!({ token: '  IGtoken123 ' })) as Record<string, unknown>
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), { token: 'IGtoken123', savedAt: 1_700_000_000 })
  assert.ok(restricted.includes(file))
  assert.equal(view.hasInstagramToken, true)
  assert.ok(logs.includes('token do Instagram salvo'))
  assert.ok(!logs.some((l) => l.includes('IGtoken123')), 'o token nunca vai para o log')

  await assert.rejects(handlers.get('instagram.saveToken')!({ token: 'dois pedaços' }), /não pode ter espaços/)

  view = (await handlers.get('instagram.saveToken')!({ token: '' })) as Record<string, unknown>
  assert.equal(view.hasInstagramToken, false)
  await assert.rejects(stat(file))
  assert.ok(logs.includes('token do Instagram removido'))
})

test('instagram: fora do Windows o token é salvo sem icacls', async () => {
  useDeps(deps({ platform: 'linux', env: { XDG_DATA_HOME: dir } }))
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  await handlers.get('instagram.saveToken')!({ token: 'IG' })
  assert.deepEqual(restricted, [])
})

test('instagram: ligar o canal salva em channels e passa o arquivo do token ao bridge', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  await handlers.get('bridge.saveSettings')!({ routes: '', instagram: true })
  let saved = JSON.parse(await readFile(settingsPath(), 'utf8'))
  assert.deepEqual(saved.channels, { instagram: { enabled: true } })
  assert.equal(spawned.at(-1)!.env.INSTAGRAM_TOKEN_FILE, path.join(dataDir(), 'instagram-token.json'))

  // Sem o campo, mantém; false desliga.
  await handlers.get('bridge.saveSettings')!({ routes: '' })
  assert.equal(JSON.parse(await readFile(settingsPath(), 'utf8')).channels.instagram.enabled, true)
  const view = (await handlers.get('bridge.saveSettings')!({ routes: '', instagram: false })) as {
    settings: Record<string, unknown>
  }
  saved = JSON.parse(await readFile(settingsPath(), 'utf8'))
  assert.equal(saved.channels.instagram.enabled, false)
  assert.equal(view.settings.instagram, false)
  assert.equal(spawned.at(-1)!.env.INSTAGRAM_TOKEN_FILE, undefined)
})

test('instagram: posts passam pela API do bridge com o token e erros viram mensagens', async () => {
  useDeps(deps())
  const { orca, handlers, secrets } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  const calls: { url: string; method: string; body: unknown; auth: string | null; type: string | null }[] = []
  fetchImpl = async (url, init) => {
    const headers = new Headers(init?.headers)
    calls.push({
      url,
      method: init?.method ?? 'GET',
      body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined,
      auth: headers.get('authorization'),
      type: headers.get('content-type'),
    })
    return Response.json({ ok: true })
  }

  assert.deepEqual(await handlers.get('instagram.posts')!(), { ok: true })
  await handlers.get('instagram.cancel')!({ id: 'ig1' })
  await handlers.get('instagram.publishNow')!({ id: 'ig2' })

  assert.deepEqual(
    calls.map((c) => `${c.method} ${c.url}`),
    [
      'GET http://127.0.0.1:8080/instagram/posts',
      'DELETE http://127.0.0.1:8080/instagram/posts/ig1',
      'POST http://127.0.0.1:8080/instagram/posts/ig2/publish',
    ],
  )
  assert.equal(calls[0].auth, `Bearer ${'a'.repeat(64)}`)
  assert.equal(calls[0].type, null)
  assert.equal(calls[2].type, null)

  await assert.rejects(handlers.get('instagram.cancel')!({ id: '../x' }), /id de post inválido/)

  fetchImpl = async () => Response.json({ error: 'post não encontrado' }, { status: 404 })
  await assert.rejects(handlers.get('instagram.cancel')!({ id: 'ig9' }), /^Error: post não encontrado$/)
  fetchImpl = async () => new Response('quebrado', { status: 500 })
  await assert.rejects(handlers.get('instagram.posts')!(), /HTTP 500/)
  fetchImpl = async () => {
    throw new Error('recusado')
  }
  await assert.rejects(handlers.get('instagram.posts')!(), /não respondeu/)
  secrets.delete('apiToken')
  await assert.rejects(handlers.get('instagram.posts')!(), /ainda não iniciou/)
})

test('status lista os canais do bridge; respostas ruins viram null', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  const channels = [{ id: 'whatsapp', state: 'connected' }, { id: 'instagram', state: 'not_configured' }]

  fetchImpl = async (url) => (url.endsWith('/session') ? Response.json({ state: 'connected' }) : Response.json(channels))
  let view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.deepEqual(view.channels, channels)

  fetchImpl = async (url) => (url.endsWith('/session') ? Response.json({ state: 'connected' }) : Response.json({}))
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.channels, null)

  fetchImpl = async (url) =>
    url.endsWith('/session') ? Response.json({ state: 'connected' }) : new Response('', { status: 500 })
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.channels, null)

  fetchImpl = async (url) => {
    if (url.endsWith('/session')) return Response.json({ state: 'connected' })
    throw new Error('caiu')
  }
  view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.channels, null)
})

test('instagram: ID da conta salvo junto, mantido ao trocar o token e mostrado no status', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  const file = path.join(dataDir(), 'instagram-token.json')

  await assert.rejects(handlers.get('instagram.saveToken')!({ userId: '17841400000000000' }), /salve o token antes/)

  let view = (await handlers.get('instagram.saveToken')!({ token: 'EAA1', userId: '17841400000000000' })) as Record<string, unknown>
  assert.equal(view.instagramUserId, '17841400000000000')
  // Token novo sem ID: o ID fica.
  await handlers.get('instagram.saveToken')!({ token: 'EAA2', userId: '' })
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), { token: 'EAA2', savedAt: 1_700_000_000, userId: '17841400000000000' })
  // Só o ID: o token fica.
  view = (await handlers.get('instagram.saveToken')!({ token: '', userId: '17841400000000001' })) as Record<string, unknown>
  assert.equal(JSON.parse(await readFile(file, 'utf8')).token, 'EAA2')
  assert.equal(view.instagramUserId, '17841400000000001')
  await assert.rejects(handlers.get('instagram.saveToken')!({ token: 'EAA3', userId: 'abc' }), /só números/)

  view = (await handlers.get('instagram.saveToken')!({ token: '' })) as Record<string, unknown>
  assert.equal(view.instagramUserId, null)
})

test('painel: atividade do WhatsApp por período, conta do Instagram e número conectado', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  const urls: string[] = []
  fetchImpl = async (url) => {
    urls.push(url)
    if (url.endsWith('/session')) return Response.json({ state: 'connected', phone: '5511900004820' })
    return Response.json([])
  }
  await handlers.get('bridge.activity')!({ days: 30 })
  await handlers.get('bridge.activity')!()
  await handlers.get('instagram.account')!()
  const now = 1_700_000_000
  assert.ok(urls.includes(`http://127.0.0.1:8080/activity?since=${now - 30 * 86_400}`), urls.join('\n'))
  assert.ok(urls.includes(`http://127.0.0.1:8080/activity?since=${now - 7 * 86_400}`))
  assert.ok(urls.includes('http://127.0.0.1:8080/instagram/account'))

  const view = (await handlers.get('bridge.status')!()) as Record<string, unknown>
  assert.equal(view.session, 'connected')
  assert.equal(view.phone, '5511900004820')
  fetchImpl = async (url) => (url.endsWith('/session') ? Response.json({ state: 'connected', phone: 5 }) : Response.json([]))
  assert.equal(((await handlers.get('bridge.status')!()) as Record<string, unknown>).phone, null)
})

test('atendimentos: conversas, ações e resposta pelo painel passam pela API do bridge', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))

  const calls: { route: string; body: unknown; type: string | null }[] = []
  fetchImpl = async (url, init) => {
    calls.push({
      route: `${init?.method ?? 'GET'} ${url.replace('http://127.0.0.1:8080', '')}`,
      body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined,
      type: new Headers(init?.headers).get('content-type'),
    })
    return Response.json({ ok: true })
  }
  const chat = '123@lid'
  await handlers.get('chat.list')!()
  await handlers.get('chat.messages')!({ chat })
  await handlers.get('chat.pause')!({ chat })
  await handlers.get('chat.resume')!({ chat })
  await handlers.get('chat.redeliver')!({ chat, id: 'A1' })
  await handlers.get('chat.send')!({ chat, text: 'deixa comigo' })
  await handlers.get('chat.read')!({ chat })

  assert.deepEqual(calls, [
    { route: 'GET /conversations', body: undefined, type: null },
    { route: 'GET /conversations/messages?chat=123%40lid&limit=300', body: undefined, type: null },
    { route: 'POST /conversations/pause', body: { chat }, type: 'application/json' },
    { route: 'POST /conversations/resume', body: { chat }, type: 'application/json' },
    { route: 'POST /conversations/redeliver', body: { chat, id: 'A1' }, type: 'application/json' },
    { route: 'POST /messages', body: { chat, text: 'deixa comigo', origin: 'panel' }, type: 'application/json' },
    { route: 'POST /messages/read', body: { chat }, type: 'application/json' },
  ])
  await assert.rejects(handlers.get('chat.pause')!({ chat: 'x' }), /conversa inválida/)
  await assert.rejects(handlers.get('chat.send')!({ chat, text: '' }), /escreva a mensagem/)

  // Registro de atendimentos: ligado por padrão, a opção do painel vai para settings e ambiente.
  assert.equal(((await handlers.get('bridge.status')!()) as { settings: Record<string, unknown> }).settings.conversationLog, true)
  await handlers.get('bridge.saveSettings')!({ routes: '', conversationLog: false })
  assert.equal(JSON.parse(await readFile(settingsPath(), 'utf8')).conversationLog, false)
  assert.equal(spawned.at(-1)!.env.CONVERSATION_LOG, 'false')
})

test('instagram: contas com grupos, bot e token próprio; a principal não sai', async () => {
  useDeps(deps())
  const { orca, handlers, logs } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  await handlers.get('bridge.saveSettings')!({ routes: 'https://bot-a/hook | 5511999990000', instagram: true })

  fetchImpl = async (url) => {
    if (url.endsWith('/groups')) return Response.json([{ jid: '1203@g.us', name: 'Projeto Loja' }])
    if (url.endsWith('/instagram/accounts')) return Response.json([{ id: 'loja', username: 'loja_ig' }])
    throw new Error('sem rede')
  }
  const before = spawned.length
  const view = (await handlers.get('instagram.saveAccount')!({
    name: 'Loja',
    niche: 'moda',
    hashtags: '#moda look',
    groups: ['1203@g.us'],
    bot: 0,
    token: 'EAAloja',
    userId: '17841400000000001',
  })) as { accounts: Record<string, unknown>[]; bots: unknown[] }
  assert.ok(spawned.length > before, 'salvar reinicia o bridge')

  const file = path.join(dataDir(), 'instagram-accounts.json')
  const saved = JSON.parse(await readFile(file, 'utf8'))
  assert.deepEqual(saved.accounts.map((a: { id: string }) => a.id), ['principal', 'loja'])
  assert.equal(saved.accounts[1].botUrl, 'https://bot-a/hook')
  assert.ok(restricted.includes(file))
  const token = path.join(dataDir(), 'instagram', 'loja', 'instagram-token.json')
  assert.deepEqual(JSON.parse(await readFile(token, 'utf8')), {
    token: 'EAAloja',
    savedAt: 1_700_000_000,
    userId: '17841400000000001',
  })
  assert.ok(!logs.some((l) => l.includes('EAAloja')), 'o token nunca vai para o log')

  const loja = view.accounts[1]
  assert.equal(loja.bot, 0)
  assert.equal(loja.hasToken, true)
  assert.equal(loja.username, 'loja_ig')
  assert.deepEqual(loja.groups, [{ jid: '1203@g.us', name: 'Projeto Loja' }])
  assert.equal(JSON.stringify(view).includes('https://bot-a'), false, 'a URL do bot não vai ao painel')
  assert.deepEqual(view.bots, [{ index: 0, numbers: ['5511999990000'] }])

  await assert.rejects(handlers.get('instagram.deleteAccount')!({ id: 'principal' }), /principal/)
  const after = (await handlers.get('instagram.deleteAccount')!({ id: 'loja' })) as { accounts: unknown[] }
  assert.equal(after.accounts.length, 1)
  await assert.rejects(stat(token))
})

test('instagram: cada conta fala com as rotas dela; a principal, com as de sempre', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  const calls: string[] = []
  fetchImpl = async (url, init) => {
    calls.push(`${init?.method ?? 'GET'} ${url}`)
    return Response.json([])
  }
  await handlers.get('instagram.posts')!({ account: 'loja' })
  await handlers.get('instagram.account')!({ account: 'loja' })
  await handlers.get('instagram.cancel')!({ account: 'loja', id: 'ig1' })
  await handlers.get('instagram.publishNow')!({ account: 'loja', id: 'ig2' })
  await handlers.get('instagram.posts')!({ account: 'principal' })
  assert.deepEqual(calls, [
    'GET http://127.0.0.1:8080/instagram/loja/posts',
    'GET http://127.0.0.1:8080/instagram/loja/account',
    'DELETE http://127.0.0.1:8080/instagram/loja/posts/ig1',
    'POST http://127.0.0.1:8080/instagram/loja/posts/ig2/publish',
    'GET http://127.0.0.1:8080/instagram/posts',
  ])
  await assert.rejects(handlers.get('instagram.posts')!({ account: '../x' }), /conta inválida/)
})

test('números de WhatsApp: adicionar, configurar, conversar, apagar base e remover', async () => {
  useDeps(deps())
  const { orca, handlers, logs } = fakeOrca()
  await mkdir(dataDir(), { recursive: true })
  await writeFile(settingsPath(), JSON.stringify({ routes: [{ webhookUrl: 'https://bot/principal', numbers: ['*'] }] }))
  activate(orca)
  await flush(logsOf(orca))
  assert.equal(spawned.length, 1)
  assert.equal(spawned[0].env.WHATSAPP_CONNECTIONS, undefined)

  const urls: string[] = []
  fetchImpl = async (url) => {
    urls.push(url)
    if (url.endsWith('/session')) {
      return url.includes(':8080') ? Response.json({ state: 'connected', phone: '5511' }) : Response.json({ state: 'awaiting_pairing' })
    }
    if (url.endsWith('/pairing')) return new Response('<svg>qr</svg>')
    return Response.json([])
  }

  await assert.rejects(handlers.get('whatsapp.addConnection')!({ name: ' ' }), /nome/)
  const added = (await handlers.get('whatsapp.addConnection')!({ name: 'Loja' })) as { id: string; connections: Record<string, unknown>[] }
  assert.equal(added.id, 'loja')
  assert.deepEqual(
    added.connections.map((c) => [c.id, c.session, c.running]),
    [
      ['principal', 'connected', true],
      ['loja', 'awaiting_pairing', true],
    ],
  )
  // Backup do settings antes da mudança, com as rotas de antes.
  const backup = JSON.parse(await readFile(`${settingsPath()}.bak`, 'utf8'))
  assert.equal(backup.whatsappConnections, undefined)
  assert.equal(backup.routes[0].webhookUrl, 'https://bot/principal')

  const main = spawned.filter((c) => c.env.CONNECTION_ID === undefined).at(-1)!
  assert.deepEqual(JSON.parse(main.env.WHATSAPP_CONNECTIONS), [{ id: 'loja', name: 'Loja', bind: '127.0.0.1:8081' }])
  assert.equal(main.env.WHATSAPP_SESSION_DB, path.join(dataDir(), 'whatsapp-session.db'))
  const loja = spawned.filter((c) => c.env.CONNECTION_ID === 'loja').at(-1)!
  const lojaDir = path.join(dataDir(), 'whatsapp', 'loja')
  assert.equal(loja.env.WHATSAPP_SESSION_DB, path.join(lojaDir, 'whatsapp-session.db'))
  assert.equal(loja.env.HTTP_BIND, '127.0.0.1:8081')
  assert.equal(loja.env.WEBHOOK_ROUTES, undefined)
  assert.ok((await stat(lojaDir)).isDirectory())
  assert.ok(logs.some((l) => l.includes('iniciando o número loja com 0 rota(s)')))

  // Status e QR do número novo.
  const view = (await handlers.get('bridge.status')!({ connection: 'loja' })) as Record<string, unknown>
  assert.deepEqual(view.connection, { id: 'loja', name: 'Loja', main: false })
  assert.equal(view.qrSvg, '<svg>qr</svg>')
  assert.equal(view.running, true)
  assert.equal((view.settings as { instagram: boolean }).instagram, false)
  await assert.rejects(handlers.get('bridge.status')!({ connection: 'nada' }).then((v) => {
    throw new Error((v as { error: string }).error)
  }), /desconhecida: nada/)

  // Configurar o número novo não mexe no principal; Instagram não liga nele.
  await handlers.get('bridge.saveSettings')!({ connection: 'loja', routes: 'https://bot/loja | *', knowledgeBase: true, instagram: true })
  const saved = JSON.parse(await readFile(settingsPath(), 'utf8'))
  assert.equal(saved.routes[0].webhookUrl, 'https://bot/principal')
  assert.equal(saved.channels.instagram.enabled, false)
  assert.equal(saved.whatsappConnections[0].routes[0].webhookUrl, 'https://bot/loja')
  const lojaNow = spawned.filter((c) => c.env.CONNECTION_ID === 'loja').at(-1)!
  assert.equal(lojaNow.env.KNOWLEDGE_DIR, path.join(lojaDir, 'knowledge'))
  assert.equal(lojaNow.env.CONNECTION_NAME, 'Loja')

  // Pedidos do painel vão direto ao processo do número.
  urls.length = 0
  await handlers.get('chat.list')!({ connection: 'loja' })
  await handlers.get('chat.send')!({ connection: 'loja', chat: '1@s.whatsapp.net', text: 'oi' })
  await handlers.get('chat.list')!()
  await handlers.get('whatsapp.groups')!({ connection: 'loja' })
  await handlers.get('bridge.activity')!({ connection: 'loja', days: 1 })
  assert.deepEqual(
    urls.map((u) => new URL(u).port + new URL(u).pathname),
    ['8081/conversations', '8081/messages', '8080/conversations', '8081/groups', '8081/activity'],
  )

  // Base de conhecimento separada.
  await mkdir(path.join(lojaDir, 'knowledge'), { recursive: true })
  await writeFile(path.join(lojaDir, 'knowledge', 'a.jsonl'), '{}')
  assert.equal(((await handlers.get('bridge.status')!({ connection: 'loja' })) as { knowledgeChats: number }).knowledgeChats, 1)
  assert.equal(((await handlers.get('bridge.status')!()) as { knowledgeChats: number }).knowledgeChats, 0)
  await assert.rejects(handlers.get('bridge.deleteKnowledge')!({ connection: 'loja' }), /desligue/)
  await handlers.get('bridge.saveSettings')!({ connection: 'loja', routes: '', knowledgeBase: false })
  await handlers.get('bridge.deleteKnowledge')!({ connection: 'loja' })
  assert.ok(logs.some((l) => l === 'base de conhecimento do número loja apagada'))

  // O log do processo do número sai com o id dele na frente.
  const exited = spawned.filter((c) => c.env.CONNECTION_ID === 'loja').at(-1)!
  exited.exit?.(1)
  assert.ok(logs.some((l) => l.startsWith('[loja] ')))

  // Parar para todos; remover tira o processo, mas deixa os arquivos.
  await handlers.get('bridge.stop')!({ connection: 'loja' })
  assert.ok(spawned.filter((c) => c !== exited).every((c) => c.killed))
  await assert.rejects(handlers.get('whatsapp.removeConnection')!({}), /principal não pode/)
  const after = (await handlers.get('whatsapp.removeConnection')!({ connection: 'loja' })) as { id: string }[]
  assert.deepEqual(after.map((c) => c.id), ['principal'])
  assert.deepEqual(JSON.parse(await readFile(settingsPath(), 'utf8')).whatsappConnections, [])
  assert.ok((await stat(path.join(lojaDir, 'whatsapp-session.db')).catch(() => null)) === null)
  assert.ok((await stat(lojaDir)).isDirectory())
  assert.ok(spawned.filter((c) => c.env.CONNECTION_ID === 'loja' && c !== exited).every((c) => c.killed))
})

test('mídia dos atendimentos: vem do número pedido, como data URL', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  await mkdir(dataDir(), { recursive: true })
  await writeFile(settingsPath(), JSON.stringify({ whatsappConnections: [{ id: 'loja', port: 8081 }] }))
  activate(orca)
  await flush(logsOf(orca))
  const urls: string[] = []
  fetchImpl = async (url) => {
    urls.push(url)
    if (url.includes('grande')) return new Response(new Uint8Array(25 * 1024 * 1024 + 1), { headers: { 'content-type': 'image/png' } })
    if (url.includes('fora')) return Response.json({ error: 'arquivo não encontrado na pasta de mídia' }, { status: 404 })
    if (url.includes('quebrado')) return new Response('x', { status: 500 })
    return new Response(new Uint8Array([1, 2, 3]), { headers: { 'content-type': 'image/jpeg; x=1' } })
  }
  const got = (await handlers.get('chat.media')!({ connection: 'loja', path: 'C:\\m\\a b.jpg' })) as Record<string, unknown>
  assert.deepEqual(got, { mime: 'image/jpeg', size: 3, dataUrl: 'data:image/jpeg;base64,AQID' })
  assert.equal(urls[0], 'http://127.0.0.1:8081/conversations/media?path=C%3A%5Cm%5Ca%20b.jpg')
  await handlers.get('chat.media')!({ path: 'x.jpg' })
  assert.ok(urls[1].startsWith('http://127.0.0.1:8080/'))
  await assert.rejects(handlers.get('chat.media')!({}), /informe o arquivo/)
  await assert.rejects(handlers.get('chat.media')!({ path: '../fora' }), /pasta de mídia/)
  await assert.rejects(handlers.get('chat.media')!({ path: 'quebrado' }), /HTTP 500/)
  await assert.rejects(handlers.get('chat.media')!({ path: 'grande' }), /grande demais/)
  fetchImpl = async () => { throw new Error('sem rede') }
  await assert.rejects(handlers.get('chat.media')!({ path: 'x' }), /não respondeu/)
  fetchImpl = async () => new Response(new Uint8Array([0]))
  assert.equal(((await handlers.get('chat.media')!({ path: 'x' })) as { mime: string }).mime, 'application/octet-stream')
})

test('projetos liberados por grupo: lista do Orca, salvar por número, backup e variável do bridge', async () => {
  useDeps(deps())
  const { orca, handlers } = fakeOrca()
  await mkdir(dataDir(), { recursive: true })
  await writeFile(settingsPath(), JSON.stringify({ routes: [{ webhookUrl: 'https://bot/a', numbers: ['*'] }], whatsappConnections: [{ id: 'loja', port: 8081 }] }))
  activate(orca)
  await flush(logsOf(orca))
  assert.equal(spawned[0].env.GROUP_PROJECTS, undefined, 'sem configuração, nada muda no bridge')

  assert.deepEqual(await handlers.get('orca.projects')!(), [
    { id: 'r1', name: 'site', path: 'C:\\code\\site' },
    { id: 'r2', name: 'api', path: 'C:\\code\\api' },
  ])
  await assert.rejects(handlers.get('whatsapp.saveGroupProjects')!({ chat: '5511@s.whatsapp.net', projectIds: [] }), /grupo/)
  await assert.rejects(handlers.get('whatsapp.saveGroupProjects')!({ chat: '1@g.us', projectIds: ['x'] }), /não encontrado/)

  const view = (await handlers.get('whatsapp.saveGroupProjects')!({ chat: '1@g.us', projectIds: ['r1', 'r2', 7] })) as {
    settings: { groupProjects: Record<string, unknown[]> }
  }
  assert.equal(view.settings.groupProjects['1@g.us'].length, 2)
  const saved = JSON.parse(await readFile(settingsPath(), 'utf8'))
  assert.equal(saved.groupProjects['1@g.us'][0].path, 'C:\\code\\site')
  assert.equal(saved.routes[0].webhookUrl, 'https://bot/a', 'as rotas ficam como estavam')
  assert.equal(JSON.parse(await readFile(`${settingsPath()}.bak`, 'utf8')).groupProjects, undefined, 'backup antes de gravar')
  const main = spawned.filter((c) => c.env.CONNECTION_ID === undefined).at(-1)!
  assert.deepEqual(Object.keys(JSON.parse(main.env.GROUP_PROJECTS)), ['1@g.us'])

  // Outro número tem a sua lista; o principal não muda.
  await handlers.get('whatsapp.saveGroupProjects')!({ connection: 'loja', chat: '2@g.us', projectIds: ['r2'] })
  const after = JSON.parse(await readFile(settingsPath(), 'utf8'))
  assert.deepEqual(Object.keys(after.groupProjects), ['1@g.us'])
  assert.equal(after.whatsappConnections[0].groupProjects['2@g.us'][0].name, 'api')
  const loja = spawned.filter((c) => c.env.CONNECTION_ID === 'loja').at(-1)!
  assert.deepEqual(Object.keys(JSON.parse(loja.env.GROUP_PROJECTS)), ['2@g.us'])

  // Lista vazia tira o grupo.
  await handlers.get('whatsapp.saveGroupProjects')!({ chat: '1@g.us', projectIds: 'nada' })
  assert.deepEqual(JSON.parse(await readFile(settingsPath(), 'utf8')).groupProjects, {})
  assert.equal(spawned.filter((c) => c.env.CONNECTION_ID === undefined).at(-1)!.env.GROUP_PROJECTS, undefined)
})

test('lista de projetos: falha do orca vira erro legível', async () => {
  useDeps(deps({ orcaRepos: async () => 'nao json' }))
  const { orca, handlers } = fakeOrca()
  activate(orca)
  await flush(logsOf(orca))
  await assert.rejects(handlers.get('orca.projects')!(), /lista de projetos/)
})

test("listOrcaRepos roda o orca de verdade (só leitura) ou explica a falha", async () => {
  const out = await listOrcaRepos().then((text) => text, (err: Error) => err)
  if (out instanceof Error) assert.match(out.message, /orca repo list/)
  else assert.ok(out.includes("repos"))
})
