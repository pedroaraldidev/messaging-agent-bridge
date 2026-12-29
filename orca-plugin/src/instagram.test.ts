import assert from 'node:assert/strict'
import path from 'node:path'
import { test } from 'node:test'
import {
  instagramTokenFileFor,
  instagramUserId,
  parseTokenFile,
  postId,
  tokenFileContent,
} from './instagram.ts'

test('o token do Instagram fica num arquivo da pasta de dados, com a hora em que foi salvo', () => {
  assert.equal(instagramTokenFileFor('/dados'), path.join('/dados', 'instagram-token.json'))
  assert.deepEqual(JSON.parse(tokenFileContent('IGtok', 1700)), { token: 'IGtok', savedAt: 1700 })
})

test('id de post: só letras, números, _ e -', () => {
  assert.equal(postId({ id: 'ig18c2a_1-0' }), 'ig18c2a_1-0')
  for (const id of ['../x', 'a b', '', 'x'.repeat(65), 3]) {
    assert.throws(() => postId({ id }), /id de post inválido/)
  }
  assert.throws(() => postId(null), /id de post inválido/)
})

test('ID da conta do Instagram: vai no arquivo do token e só aceita números', () => {
  assert.deepEqual(JSON.parse(tokenFileContent('EAAx', 5, '17841400000000000')), {
    token: 'EAAx',
    savedAt: 5,
    userId: '17841400000000000',
  })
  assert.equal(instagramUserId({ userId: ' 17841400000000000 ' }), '17841400000000000')
  assert.equal(instagramUserId({ userId: 1784140000 }), '1784140000')
  assert.equal(instagramUserId({ userId: '' }), null)
  assert.equal(instagramUserId({ userId: null }), null)
  assert.equal(instagramUserId({}), null)
  assert.throws(() => instagramUserId({ userId: '@loja' }), /só números/)
})

test('arquivo do token: lê token e ID, ou null se não der', () => {
  assert.deepEqual(parseTokenFile('{"token":"EAAx","userId":"123456"}'), { token: 'EAAx', userId: '123456' })
  assert.deepEqual(parseTokenFile('{"token":"IG","userId":7}'), { token: 'IG', userId: null })
  assert.equal(parseTokenFile('{"token":""}'), null)
  assert.equal(parseTokenFile(''), null)
})
