import assert from 'node:assert/strict'
import { test } from 'node:test'
import { statusLook } from './status.ts'

test('a barra de status mostra o estado do bridge', () => {
  assert.equal(statusLook(false, 'connected').tone, 'danger')
  assert.deepEqual(
    [statusLook(true, 'connected').text, statusLook(true, 'connected').tone],
    ['WhatsApp: conectado', 'success'],
  )
  assert.equal(statusLook(true, 'awaiting_pairing').tone, 'warning')
  assert.equal(statusLook(true, null).text, 'WhatsApp: iniciando')
  assert.equal(statusLook(true, 'disconnected').text, 'WhatsApp: desconectado')
})

test('o texto cabe no limite da barra de status', () => {
  for (const session of ['connected', 'awaiting_pairing', 'disconnected', null]) {
    assert.ok(statusLook(true, session).text.length <= 64)
    assert.ok(statusLook(true, session).tooltip.length <= 256)
  }
})
