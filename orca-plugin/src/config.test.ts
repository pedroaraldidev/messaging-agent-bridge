import assert from 'node:assert/strict'
import path from 'node:path'
import { test } from 'node:test'
import {
  activityDays,
  bridgeEnv,
  groupProjectsFrom,
  parseOrcaRepos,
  projectsFrom,
  connectionDirFor,
  connectionSettings,
  newConnection,
  validConnectionId,
  withConnectionFields,
  dataDirFor,
  DEFAULT_SETTINGS,
  formatRoutes,
  knowledgeDirFor,
  normalizeSettings,
  parseRoutesInput,
} from './config.ts'

const SECRETS = { apiToken: 'api', webhookToken: null, sessionDb: '/data/session.db' }

test('empty settings have no routes, so nothing reaches a bot', () => {
  assert.deepEqual(normalizeSettings({}), DEFAULT_SETTINGS)
  assert.deepEqual(DEFAULT_SETTINGS.routes, [])
})

test('each line of the panel is one bot: its webhook and the numbers it answers', () => {
  const routes = parseRoutesInput(
    [
      'https://bot-a.example/hook | +55 11 99900-0002, 5511999000003',
      '',
      'http://127.0.0.1:7780/hook | *',
    ].join('\n'),
  )

  assert.deepEqual(routes, [
    { webhookUrl: 'https://bot-a.example/hook', numbers: ['5511999000002', '5511999000003'] },
    { webhookUrl: 'http://127.0.0.1:7780/hook', numbers: ['*'] },
  ])
})

test('a route needs an http(s) URL, a separator and at least one number', () => {
  assert.throws(() => parseRoutesInput('https://bot/hook'), /URL do webhook \| números/)
  assert.throws(() => parseRoutesInput('ftp://bot/hook | 5511999000002'), /http/)
  assert.throws(() => parseRoutesInput('https://bot/hook |  , '), /pelo menos um número/)
})

test('routes saved as a list are read back and checked', () => {
  const settings = normalizeSettings({
    routes: [{ webhookUrl: 'https://bot/hook', numbers: ['+55 (11) 99900-0002', '*'] }],
  })
  assert.deepEqual(settings.routes, [{ webhookUrl: 'https://bot/hook', numbers: ['5511999000002', '*'] }])
  assert.throws(() => normalizeSettings({ routes: [{ webhookUrl: 'ftp://x', numbers: ['1'] }] }), /http/)
})

test('the old single webhook in settings.json becomes one route', () => {
  const settings = normalizeSettings({
    webhookUrl: 'https://bot/hook',
    allowedNumbers: ['5511999000002'],
    allowAnyone: true,
  })
  assert.deepEqual(settings.routes, [{ webhookUrl: 'https://bot/hook', numbers: ['5511999000002', '*'] }])
})

test('formatRoutes shows the panel the same lines it reads', () => {
  const text = formatRoutes([{ webhookUrl: 'https://bot/hook', numbers: ['5511999000002', '*'] }])
  assert.equal(text, 'https://bot/hook | 5511999000002, *')
  assert.deepEqual(parseRoutesInput(text), [{ webhookUrl: 'https://bot/hook', numbers: ['5511999000002', '*'] }])
})

test('the API only listens on loopback', () => {
  assert.equal(normalizeSettings({ bind: '127.0.0.1:9000' }).bind, '127.0.0.1:9000')
  assert.throws(() => normalizeSettings({ bind: '0.0.0.0:8080' }), /loopback|127\.0\.0\.1/)
})

test('data folder follows each system convention', () => {
  const home = '/home/ana'
  assert.equal(
    dataDirFor('win32', { LOCALAPPDATA: 'C:\\Users\\ana\\AppData\\Local' }, 'C:\\Users\\ana'),
    'C:\\Users\\ana\\AppData\\Local\\messaging-agent-bridge',
  )
  assert.equal(
    dataDirFor('darwin', {}, home),
    '/home/ana/Library/Application Support/messaging-agent-bridge',
  )
  assert.equal(dataDirFor('linux', {}, home), '/home/ana/.local/share/messaging-agent-bridge')
  assert.equal(
    dataDirFor('linux', { XDG_DATA_HOME: '/data' }, home),
    '/data/messaging-agent-bridge',
  )
})

test('bridge environment carries the routes as JSON and the shared webhook token', () => {
  const settings = normalizeSettings({
    routes: [
      { webhookUrl: 'http://127.0.0.1:7780/hook', numbers: ['5511999000002'] },
      { webhookUrl: 'https://bot-b/hook', numbers: ['*'] },
    ],
  })
  const env = bridgeEnv(settings, { apiToken: 'api', webhookToken: 'hook', sessionDb: '/data/session.db' })

  assert.equal(env.MODE, 'http')
  assert.equal(env.HTTP_BIND, '127.0.0.1:8080')
  assert.equal(env.API_TOKEN, 'api')
  assert.equal(env.WHATSAPP_SESSION_DB, '/data/session.db')
  assert.equal(env.WEBHOOK_TOKEN, 'hook')
  assert.deepEqual(JSON.parse(env.WEBHOOK_ROUTES), [
    { url: 'http://127.0.0.1:7780/hook', numbers: ['5511999000002'] },
    { url: 'https://bot-b/hook', numbers: ['*'] },
  ])
})

test('without routes or a webhook token those variables are left out', () => {
  const env = bridgeEnv(normalizeSettings({}), SECRETS)
  assert.equal('WEBHOOK_ROUTES' in env, false)
  assert.equal('WEBHOOK_TOKEN' in env, false)
})

test('pausa entre envios: padrão 20 + até 20 s, aceita zero e vai para o ambiente', () => {
  assert.equal(DEFAULT_SETTINGS.sendIntervalSecs, 20)
  assert.equal(DEFAULT_SETTINGS.sendJitterSecs, 20)
  const settings = normalizeSettings({ sendIntervalSecs: 0, sendJitterSecs: '5' })
  assert.equal(settings.sendIntervalSecs, 0)
  assert.equal(settings.sendJitterSecs, 5)
  const env = bridgeEnv(settings, SECRETS)
  assert.equal(env.SEND_INTERVAL_SECS, '0')
  assert.equal(env.SEND_JITTER_SECS, '5')
  assert.throws(() => normalizeSettings({ sendIntervalSecs: -1 }))
  assert.throws(() => normalizeSettings({ sendJitterSecs: 1.5 }))
  assert.throws(() => normalizeSettings({ sendIntervalSecs: 'abc' }))
})

test('base de conhecimento: desligada por padrão e só vai ao ambiente quando ligada', () => {
  assert.equal(DEFAULT_SETTINGS.knowledgeBase, false)
  assert.equal(normalizeSettings({ knowledgeBase: 'sim' }).knowledgeBase, false)
  const secrets = { ...SECRETS, knowledgeDir: '/data/knowledge' }
  assert.equal(bridgeEnv(normalizeSettings({}), secrets).KNOWLEDGE_DIR, undefined)
  assert.equal(bridgeEnv(normalizeSettings({ knowledgeBase: true }), secrets).KNOWLEDGE_DIR, '/data/knowledge')
  assert.equal(knowledgeDirFor('/data'), path.join('/data', 'knowledge'))
})

test('configuração malformada: valores fora do formato viram padrão ou erro claro', () => {
  assert.deepEqual(normalizeSettings(null), DEFAULT_SETTINGS)
  assert.deepEqual(normalizeSettings('texto'), DEFAULT_SETTINGS)
  assert.throws(() => normalizeSettings({ routes: [null] }), /http/)
  assert.throws(() => normalizeSettings({ routes: [{ numbers: ['5511999000002'] }] }), /http/)
  assert.throws(() => normalizeSettings({ routes: [{ webhookUrl: 'https://bot/hook', numbers: 'x' }] }), /pelo menos um número/)
  assert.throws(() => normalizeSettings({ routes: [{ webhookUrl: 'https://bot/hook', numbers: [] }] }), /pelo menos um número/)
  // Formato antigo: sem lista de números e com "qualquer número".
  assert.deepEqual(normalizeSettings({ webhookUrl: 'https://bot/hook', allowedNumbers: 'x', allowAnyone: true }).routes, [
    { webhookUrl: 'https://bot/hook', numbers: ['*'] },
  ])
})

test('pasta de dados no Windows sem LOCALAPPDATA cai em AppData\Local do usuário', () => {
  assert.equal(
    dataDirFor('win32', {}, 'C:\Users\ana'),
    path.win32.join('C:\Users\ana', 'AppData', 'Local', 'messaging-agent-bridge'),
  )
})

test('formato antigo sem "qualquer número" usa só a lista', () => {
  assert.deepEqual(normalizeSettings({ webhookUrl: 'https://bot/hook', allowedNumbers: ['+55 11 99900-0002'] }).routes, [
    { webhookUrl: 'https://bot/hook', numbers: ['5511999000002'] },
  ])
})

test('marcar como lidas ao responder: ligado por padrão, só false desliga, e vai ao ambiente', () => {
  assert.equal(DEFAULT_SETTINGS.markReadOnReply, true)
  assert.equal(normalizeSettings({}).markReadOnReply, true)
  assert.equal(normalizeSettings({ markReadOnReply: 'nao' }).markReadOnReply, true)
  assert.equal(normalizeSettings({ markReadOnReply: false }).markReadOnReply, false)
  assert.equal(bridgeEnv(normalizeSettings({}), SECRETS).MARK_READ_ON_REPLY, 'true')
  assert.equal(bridgeEnv(normalizeSettings({ markReadOnReply: false }), SECRETS).MARK_READ_ON_REPLY, 'false')
})

test('canais: o Instagram vem desligado e só liga com channels.instagram.enabled = true', () => {
  assert.equal(DEFAULT_SETTINGS.channels.instagram.enabled, false)
  assert.equal(normalizeSettings({ channels: { instagram: { enabled: true } } }).channels.instagram.enabled, true)
  for (const channels of [null, 'x', { instagram: 'x' }, { instagram: null }, { instagram: { enabled: 'true' } }]) {
    assert.equal(normalizeSettings({ channels }).channels.instagram.enabled, false)
  }
})

test('canal Instagram ligado manda o arquivo do token ao bridge; desligado, nada', () => {
  const on = normalizeSettings({ channels: { instagram: { enabled: true } } })
  const file = '/data/instagram-token.json'
  assert.equal(bridgeEnv(on, { ...SECRETS, instagramTokenFile: file }).INSTAGRAM_TOKEN_FILE, file)
  assert.equal(bridgeEnv(on, SECRETS).INSTAGRAM_TOKEN_FILE, undefined)
  assert.equal(bridgeEnv(normalizeSettings({}), { ...SECRETS, instagramTokenFile: file }).INSTAGRAM_TOKEN_FILE, undefined)
})

test('dias de atividade do painel: de 1 a 90, padrão 7', () => {
  assert.equal(activityDays({ days: 30 }), 30)
  assert.equal(activityDays({ days: '14' }), 14)
  for (const days of [0, 91, 1.5, 'x', null]) assert.equal(activityDays({ days }), 7)
  assert.equal(activityDays(undefined), 7)
})

test('registro de atendimentos: ligado por padrão, só false desliga, e vai ao ambiente', () => {
  assert.equal(DEFAULT_SETTINGS.conversationLog, true)
  assert.equal(normalizeSettings({ conversationLog: 'nao' }).conversationLog, true)
  assert.equal(normalizeSettings({ conversationLog: false }).conversationLog, false)
  assert.equal(bridgeEnv(normalizeSettings({}), SECRETS).CONVERSATION_LOG, 'true')
  assert.equal(bridgeEnv(normalizeSettings({ conversationLog: false }), SECRETS).CONVERSATION_LOG, 'false')
})

test('each extra WhatsApp number is its own connection, with its own port and folder', () => {
  const settings = normalizeSettings({
    knowledgeBase: true,
    channels: { instagram: { enabled: true } },
    whatsappConnections: [
      { id: 'loja', name: 'Loja', port: 8081, routes: [{ webhookUrl: 'https://bot/loja', numbers: ['*'] }], knowledgeBase: true },
    ],
  })
  const [loja] = settings.whatsappConnections
  assert.equal(loja.name, 'Loja')
  assert.equal(loja.markReadOnReply, true)
  assert.equal(loja.sendIntervalSecs, 20)

  const view = connectionSettings(settings, loja)
  assert.equal(view.bind, '127.0.0.1:8081')
  assert.equal(view.routes[0].webhookUrl, 'https://bot/loja')
  // Instagram fica só no principal.
  assert.equal(view.channels.instagram.enabled, false)
  assert.equal(connectionDirFor('/data', 'loja'), path.join('/data', 'whatsapp', 'loja'))

  const env = bridgeEnv(view, { ...SECRETS, connection: { id: 'loja', name: 'Loja' }, instagramTokenFile: '/x' })
  assert.equal(env.CONNECTION_ID, 'loja')
  assert.equal(env.CONNECTION_NAME, 'Loja')
  assert.equal(env.HTTP_BIND, '127.0.0.1:8081')
  assert.equal(env.INSTAGRAM_TOKEN_FILE, undefined)
  assert.equal(env.WHATSAPP_CONNECTIONS, undefined)

  // O principal fica como hoje e só ganha a lista dos outros números.
  const main = bridgeEnv(settings, { ...SECRETS, peers: [{ id: 'loja', name: 'Loja', bind: '127.0.0.1:8081' }] })
  assert.equal(main.CONNECTION_ID, undefined)
  assert.deepEqual(JSON.parse(main.WHATSAPP_CONNECTIONS), [{ id: 'loja', name: 'Loja', bind: '127.0.0.1:8081' }])
  assert.equal(bridgeEnv(settings, { ...SECRETS, peers: [] }).WHATSAPP_CONNECTIONS, undefined)
  assert.equal(bridgeEnv(view, { ...SECRETS, connection: { id: 'x', name: '' } }).CONNECTION_NAME, undefined)
})

test('connections need a valid unique id and a port of their own', () => {
  assert.ok(validConnectionId('loja-2'))
  assert.ok(!validConnectionId('Loja'))
  assert.deepEqual(normalizeSettings({ whatsappConnections: 'x' }).whatsappConnections, [])
  assert.equal(normalizeSettings({ whatsappConnections: [{ id: 'a', port: 8081 }] }).whatsappConnections[0].name, 'a')
  assert.throws(() => normalizeSettings({ whatsappConnections: [null] }), /id inválido/)
  assert.throws(() => normalizeSettings({ whatsappConnections: [{ id: 'principal', port: 8081 }] }), /repetida/)
  assert.throws(
    () => normalizeSettings({ whatsappConnections: [{ id: 'a', port: 8081 }, { id: 'a', port: 8082 }] }),
    /repetida/,
  )
  assert.throws(() => normalizeSettings({ whatsappConnections: [{ id: 'a', port: 8080 }] }), /porta só dela/)
  assert.throws(() => normalizeSettings({ whatsappConnections: [{ id: 'a', port: 80 }] }), /porta só dela/)
  assert.throws(
    () => normalizeSettings({ whatsappConnections: [{ id: 'a', port: 8081 }, { id: 'b', port: 8081 }] }),
    /porta só dela/,
  )
})

test('a new connection gets a slug from its name and the next free port', () => {
  const settings = normalizeSettings({ whatsappConnections: [{ id: 'loja', port: 8081 }] })
  const next = newConnection(settings, '  Loja ')
  assert.equal(next.id, 'loja-2')
  assert.equal(next.port, 8082)
  assert.equal(next.name, 'Loja')
  assert.deepEqual(next.routes, [])
  assert.equal(newConnection(settings, 'Atendimento São João').id, 'atendimento-sao-joao')
  assert.equal(newConnection(settings, '!!!').id, 'whatsapp')
  assert.equal(newConnection(settings, 'Principal').id, 'principal-2')
  assert.throws(() => newConnection(settings, '  '), /nome/)
  assert.throws(() => newConnection(settings, 'x'.repeat(61)), /grande/)
})

test('connection fields go to the right number', () => {
  const settings = normalizeSettings({ whatsappConnections: [{ id: 'loja', port: 8081 }] })
  const fields = { routes: [], sendIntervalSecs: 1, sendJitterSecs: 2, knowledgeBase: true, markReadOnReply: false, conversationLog: false }
  assert.equal(withConnectionFields(settings, 'principal', fields).sendIntervalSecs, 1)
  const changed = withConnectionFields(settings, 'loja', fields)
  assert.equal(changed.sendIntervalSecs, 20)
  assert.equal(changed.whatsappConnections[0].sendIntervalSecs, 1)
  assert.throws(() => withConnectionFields(settings, 'outra', fields), /desconhecida/)
})

test("group projects keep only groups and valid projects", () => {
  assert.deepEqual(groupProjectsFrom(undefined), {})
  assert.deepEqual(groupProjectsFrom([1]), {})
  assert.throws(() => groupProjectsFrom({ "5511@s.whatsapp.net": [] }), /não é um grupo/)
  assert.deepEqual(groupProjectsFrom({ "1@g.us": "x" }), { "1@g.us": [] })
  assert.deepEqual(
    projectsFrom([{ id: "a", path: "/code/site" }, { id: "a", path: "/x" }, { path: "/sem-id" }, null, { id: "b", name: "API", path: "/code/api" }]),
    [{ id: "a", name: "site", path: "/code/site" }, { id: "b", name: "API", path: "/code/api" }],
  )
  const settings = normalizeSettings({ groupProjects: { "1@g.us": [{ id: "a", name: "site", path: "/s" }], "2@g.us": [] }, whatsappConnections: [{ id: "loja", port: 8081, groupProjects: { "3@g.us": [{ id: "b", path: "/b" }] } }] })
  assert.equal(settings.whatsappConnections[0].groupProjects["3@g.us"][0].name, "b")
  assert.deepEqual(JSON.parse(bridgeEnv(settings, SECRETS).GROUP_PROJECTS), { "1@g.us": [{ id: "a", name: "site", path: "/s" }] })
})

test("orca repo list output becomes projects", () => {
  assert.deepEqual(parseOrcaRepos(JSON.stringify({ result: { repos: [{ id: "r", displayName: "Site", path: "C:/s" }, "x"] } })), [{ id: "r", name: "Site", path: "C:/s" }])
  assert.throws(() => parseOrcaRepos("x"), /lista de projetos/)
  assert.throws(() => parseOrcaRepos("null"), /lista de projetos/)
  assert.throws(() => parseOrcaRepos("{\"result\":{}}"), /lista de projetos/)
})
