import assert from 'node:assert/strict'
import path from 'node:path'
import { test } from 'node:test'
import {
  accountFromPanel,
  accountRoute,
  accountTokenFileFor,
  accountsFileContent,
  cleanHashtags,
  instagramTokenFileFor,
  instagramUserId,
  parseAccounts,
  parseTokenFile,
  postId,
  removeAccount,
  slug,
  tokenFileContent,
  upsertAccount,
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

test('contas: a principal sempre existe, as outras têm pasta própria e entradas ruins saem', () => {
  assert.deepEqual(parseAccounts('quebrado').map((a) => a.id), ['principal'])
  const list = parseAccounts(
    JSON.stringify({
      accounts: [
        { id: 'loja', name: 'Loja', hashtags: ['#Moda', 'moda'], groups: ['1203@g.us', '5511@s.whatsapp.net'], botUrl: 'https://bot' },
        { id: 'principal', name: 'Digital' },
        { id: 'posts' },
        { id: 'loja' },
      ],
    }),
  )
  assert.deepEqual(list.map((a) => a.id), ['principal', 'loja'])
  assert.equal(list[0].name, 'Digital')
  assert.deepEqual(list[1].hashtags, ['moda'])
  assert.deepEqual(list[1].groups, ['1203@g.us'])
  assert.equal(accountTokenFileFor('/d', 'principal'), path.join('/d', 'instagram-token.json'))
  assert.equal(accountTokenFileFor('/d', 'loja'), path.join('/d', 'instagram', 'loja', 'instagram-token.json'))
  assert.deepEqual(parseAccounts(accountsFileContent(list)), list)
})

test('conta do painel: id vem do nome, bot vem das rotas e precisa de grupo', () => {
  const routes = [{ webhookUrl: 'https://a' }, { webhookUrl: 'https://b' }]
  const account = accountFromPanel(
    { name: 'Loja da Ána', niche: ' moda ', hashtags: '#Promoção, look  moda', groups: ['1@g.us', 'x'], bot: 1 },
    routes,
  )
  assert.deepEqual(account, {
    id: 'loja-da-ana',
    name: 'Loja da Ána',
    niche: 'moda',
    hashtags: ['promoção', 'look', 'moda'],
    groups: ['1@g.us'],
    botUrl: 'https://b',
  })
  assert.equal(accountFromPanel({ id: 'principal', name: '' }, routes).id, 'principal')
  assert.throws(() => accountFromPanel({ name: '' }, routes), /nome/)
  assert.throws(() => accountFromPanel({ name: 'Posts' }, routes), /nome/)
  assert.throws(() => accountFromPanel({ name: 'x', bot: 5, groups: ['1@g.us'] }, routes), /bot desconhecido/)
  assert.throws(() => accountFromPanel({ name: 'x', bot: 0 }, routes), /grupo/)
  assert.equal(slug('  Café & Cia!  '), 'cafe-cia')
  assert.deepEqual(cleanHashtags(['#a', 'A', '', 'b c']), ['a', 'bc'])
})

test('contas: troca pelo id, acrescenta nova e não remove a principal', () => {
  const list = parseAccounts('')
  const loja = { id: 'loja', name: 'Loja', niche: '', hashtags: [], groups: [], botUrl: null }
  const two = upsertAccount(list, loja)
  assert.deepEqual(two.map((a) => a.id), ['principal', 'loja'])
  assert.equal(upsertAccount(two, { ...loja, name: 'Outra' })[1].name, 'Outra')
  assert.deepEqual(removeAccount(two, 'loja').map((a) => a.id), ['principal'])
  assert.throws(() => removeAccount(two, 'principal'), /principal/)
})

test('rota da conta: a principal (ou nenhuma) usa /instagram; as outras, /instagram/<id>', () => {
  assert.equal(accountRoute({}), '/instagram')
  assert.equal(accountRoute(null), '/instagram')
  assert.equal(accountRoute({ account: '' }), '/instagram')
  assert.equal(accountRoute({ account: 'principal' }), '/instagram')
  assert.equal(accountRoute({ account: ' Loja ' }), '/instagram/loja')
  for (const account of ['posts', '../x', 'a b', 5]) assert.throws(() => accountRoute({ account }), /conta inválida/)
})
