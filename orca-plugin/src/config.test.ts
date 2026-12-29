import assert from 'node:assert/strict'
import { test } from 'node:test'
import { bridgeEnv, dataDirFor, DEFAULT_SETTINGS, normalizeSettings, parseAllowedInput } from './config.ts'

test('numbers typed in the panel can be separated by commas, spaces or lines', () => {
  assert.deepEqual(
    parseAllowedInput('+55 11 99900-0002, 5511999000003;\n5511999000002  '),
    ['5511999000002', '5511999000003'],
  )
  assert.deepEqual(parseAllowedInput('  ,, \n '), [])
})

test('empty settings use the defaults and nothing is allowed', () => {
  const settings = normalizeSettings({})
  assert.deepEqual(settings, DEFAULT_SETTINGS)
})

test('allowed numbers keep only digits and drop blanks', () => {
  const settings = normalizeSettings({ allowedNumbers: ['+55 11 99900-0002', '', 42, '5511999000003'] })
  assert.deepEqual(settings.allowedNumbers, ['5511999000002', '5511999000003'])
})

test('webhook must be an http or https URL', () => {
  assert.equal(normalizeSettings({ webhookUrl: 'https://bot.example/hook' }).webhookUrl, 'https://bot.example/hook')
  assert.throws(() => normalizeSettings({ webhookUrl: 'ftp://bot/hook' }), /http/)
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

test('bridge environment carries the configuration and the secrets', () => {
  const settings = normalizeSettings({
    webhookUrl: 'http://127.0.0.1:7780/hook',
    allowedNumbers: ['5511999000002', '5511999000003'],
  })
  const env = bridgeEnv(settings, {
    apiToken: 'api',
    webhookToken: 'hook',
    sessionDb: '/data/session.db',
  })

  assert.equal(env.MODE, 'http')
  assert.equal(env.HTTP_BIND, '127.0.0.1:8080')
  assert.equal(env.API_TOKEN, 'api')
  assert.equal(env.WEBHOOK_URL, 'http://127.0.0.1:7780/hook')
  assert.equal(env.WEBHOOK_TOKEN, 'hook')
  assert.equal(env.ALLOWED_NUMBERS, '5511999000002,5511999000003')
  assert.equal(env.WHATSAPP_SESSION_DB, '/data/session.db')
})

test('without a webhook token or allowed numbers those variables are left out', () => {
  const env = bridgeEnv(normalizeSettings({ webhookUrl: 'https://bot/hook' }), {
    apiToken: 'api',
    webhookToken: null,
    sessionDb: '/data/session.db',
  })
  assert.equal('WEBHOOK_TOKEN' in env, false)
  assert.equal('ALLOWED_NUMBERS' in env, false)
})
