import assert from 'node:assert/strict'
import path from 'node:path'
import { test } from 'node:test'
import {
  instagramTokenFileFor,
  instagramUserId,
  parseTokenFile,
  postId,
  postRequest,
  tokenFileContent,
} from './instagram.ts'

test('o token do Instagram fica num arquivo da pasta de dados, com a hora em que foi salvo', () => {
  assert.equal(instagramTokenFileFor('/dados'), path.join('/dados', 'instagram-token.json'))
  assert.deepEqual(JSON.parse(tokenFileContent('IGtok', 1700)), { token: 'IGtok', savedAt: 1700 })
})

test('post do painel: tipo, uma URL por linha, legenda e data opcional', () => {
  assert.deepEqual(
    postRequest({ type: 'carousel', media: ' https://x/a.jpg \r\n\nhttps://x/b.mp4\n', caption: 'oi', scheduledAt: '1800000000' }),
    { type: 'carousel', media: ['https://x/a.jpg', 'https://x/b.mp4'], caption: 'oi', scheduledAt: 1_800_000_000 },
  )
  // Lista também vale; sem data, sem legenda: publicar agora, sem legenda.
  assert.deepEqual(postRequest({ type: 'story', media: ['https://x/s.jpg', 7, ''], scheduledAt: '' }), {
    type: 'story',
    media: ['https://x/s.jpg'],
    caption: '',
  })
  assert.equal(postRequest({ type: 'reel', media: 'https://x/v.mp4', scheduledAt: null }).scheduledAt, undefined)
})

test('post do painel: erros claros para tipo, mídia e data', () => {
  assert.throws(() => postRequest({ type: 'video', media: 'https://x' }), /tipo do post/)
  assert.throws(() => postRequest('nada'), /tipo do post/)
  assert.throws(() => postRequest({ type: 'image', media: '  \n ' }), /URL de mídia/)
  assert.throws(() => postRequest({ type: 'image', media: 5 }), /URL de mídia/)
  for (const scheduledAt of ['amanhã', 1.5, -1, 0]) {
    assert.throws(() => postRequest({ type: 'image', media: 'https://x', scheduledAt }), /data de publicação/)
  }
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
