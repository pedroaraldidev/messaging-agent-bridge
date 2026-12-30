import assert from 'node:assert/strict'
import { test } from 'node:test'
import { chatOf, messagesRoute, redeliverOf, replyOf } from './attendance.ts'

test('conversa: aceita JIDs do WhatsApp e recusa o resto', () => {
  assert.equal(chatOf({ chat: ' 5511999000002@s.whatsapp.net ' }), '5511999000002@s.whatsapp.net')
  assert.equal(chatOf({ chat: '123456789@lid' }), '123456789@lid')
  for (const input of [null, 'x', {}, { chat: 5 }, { chat: '' }, { chat: 'sem-arroba' }, { chat: '../x@y/z' }]) {
    assert.throws(() => chatOf(input), /conversa inválida/)
  }
})

test('resposta pelo painel: precisa de texto e vai marcada como do painel', () => {
  assert.deepEqual(replyOf({ chat: '1@lid', text: 'oi' }), { chat: '1@lid', text: 'oi', origin: 'panel' })
  assert.throws(() => replyOf({ chat: '1@lid', text: '  ' }), /escreva a mensagem/)
  assert.throws(() => replyOf({ chat: '1@lid' }), /escreva a mensagem/)
})

test('reenvio: id opcional e só com caracteres seguros', () => {
  assert.deepEqual(redeliverOf({ chat: '1@lid' }), { chat: '1@lid' })
  assert.deepEqual(redeliverOf({ chat: '1@lid', id: '' }), { chat: '1@lid' })
  assert.deepEqual(redeliverOf({ chat: '1@lid', id: null }), { chat: '1@lid' })
  assert.deepEqual(redeliverOf({ chat: '1@lid', id: '3EB0A1' }), { chat: '1@lid', id: '3EB0A1' })
  assert.throws(() => redeliverOf({ chat: '1@lid', id: 'a/b' }), /id de mensagem inválido/)
  assert.throws(() => redeliverOf({ chat: '1@lid', id: 7 }), /id de mensagem inválido/)
})

test('rota da conversa leva o JID codificado', () => {
  assert.equal(messagesRoute({ chat: '1@lid' }), '/conversations/messages?chat=1%40lid&limit=300')
})
