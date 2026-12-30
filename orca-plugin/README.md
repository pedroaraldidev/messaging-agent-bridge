# Plugin do Orca: messaging-agent-bridge

Liga canais a bots do Orca, sem o Messenger Relay. Enquanto o Orca estiver aberto, o plugin roda o `messaging-agent-bridge` (modo `http`).

- **WhatsApp:** cada mensagem privada de um número atendido vai ao webhook do bot dele, e as respostas do bot saem pela API local.
- **Instagram (opcional):** publica e agenda posts (foto, carrossel, reel e story) pela API oficial da Meta.

> [!WARNING]
> **WhatsApp não oficial.** Não tem aprovação do WhatsApp. O WhatsApp pode restringir ou banir a conta. Use um número secundário.

## Painel

O painel abre em **Conexões**, com um card por canal (estado, conta e detalhes) e o estado do bridge no topo (Pausar/Iniciar). Cada card abre o dashboard do canal:

- **WhatsApp:** recebidas, enviadas, lidas, cliques em botões, editadas/apagadas e conversas no período (7 ou 30 dias), gráfico por dia e últimas ações. Os números vêm de `activity.jsonl` no bridge, que guarda só o tipo, a hora e a conversa de cada evento, nunca o conteúdo.
  - **Atendimentos:** a lista das conversas com os bots (filtros: aguardando bot, falhas, pausadas) e a conversa inteira em balões: cliente, bot, você pelo celular e você pelo painel. Cada mensagem do cliente mostra se chegou ao bot. Botões: **Pausar bot e assumir** / **Devolver ao bot**, **Marcar como lida**, **Reenviar ao bot** (também em cada mensagem que falhou ou ficou segurada) e uma caixa para responder. Atualiza a cada 3 s. O texto vem de `conversations.jsonl` no bridge (30 dias, só nesta máquina); dá para desligar em Configurações › Atendimentos (`conversationLog` no `settings.json`).
  - Em Configurações: bots e números, QR de pareamento, base de conhecimento, pausa entre envios, confirmação de leitura e token do webhook.
- **Instagram:** publicados, agendados, aguardando aprovação e falhas; próximos posts com o estado da aprovação (publicar já, cancelar); publicados com o link; conta, seguidores e cota de publicação. Em Configurações: ligar o canal, token e ID da conta principal, e **Contas, grupos e bot**: cada conta do Instagram com nome, nicho, hashtags, os grupos do WhatsApp do projeto (escolhidos pelo nome) e o bot que atende esses grupos (um dos bots das rotas). Salvar reinicia o bridge. Quem cria os posts é a IA (o bot do grupo, com o roteiro de [`BOT-INSTAGRAM.md`](BOT-INSTAGRAM.md)) ou a equipe, mandando foto com `story`/`post`/`reel` na legenda; o painel não tem formulário de post.

## Estado atual

- `orca-plugin.json`: manifesto (`trusted-worker`, `pluginApi` 1, `main` em `orca-plugin/src/worker.ts`, painel em `orca-plugin/panel/index.html`).
- `src/worker.ts`: `activate` roda o bridge e registra os handlers do painel (`bridge.status`, `bridge.saveSettings`, `bridge.saveWebhookToken`, `bridge.start`, `bridge.stop`, `bridge.deleteKnowledge` e, do Instagram, `instagram.saveToken`, `instagram.posts`, `instagram.cancel`, `instagram.publishNow`), e dos atendimentos (`chat.list`, `chat.messages`, `chat.pause`, `chat.resume`, `chat.redeliver`, `chat.send`, `chat.read`). `deactivate` para o processo.
- `src/config.ts`: valida `settings.json` (inclusive os canais), lê e grava as rotas do painel, e monta o ambiente do bridge. Sem I/O.
- `src/attendance.ts`: valida o que o painel manda nos atendimentos (conversa, resposta, reenvio). Sem I/O.
- `src/instagram.ts`: arquivo do token do Instagram (token e ID da conta) e ids de post vindos do painel. Sem I/O.
- `src/supervisor.ts`: reinicia o processo com espera crescente (1 s a 60 s) e zera a espera depois de 5 min rodando.
- `panel/index.html`: painel em HTML e JavaScript puro, sem etapa de build. Atualiza o status a cada 2 s.

## Como pegar a URL do webhook do bot

1. No Orca, abra **Configurações › Bots › (nome do bot) › Webhooks**.
2. Se o bot não tiver um webhook, peça ao próprio bot, no chat dele, para criar um webhook de recebimento de mensagens.
3. No card do webhook, clique em **Copiar URL**.
4. Cole a URL no painel, no começo da linha do bot, e depois de `|` os números dele.

A URL é um segredo: quem a tiver pode mandar mensagens ao bot. Não monte a URL à mão.

Esse passo a passo vem do guia do Messenger Relay, que usa o mesmo webhook do Orca. Se algum nome de menu for diferente no seu Orca, siga o que estiver na tela.

## Configuração

O painel grava `settings.json` na pasta de dados do plugin:

- Windows: `%LOCALAPPDATA%\messaging-agent-bridge\settings.json`
- macOS: `~/Library/Application Support/messaging-agent-bridge/settings.json`
- Linux: `$XDG_DATA_HOME/messaging-agent-bridge/settings.json` (ou `~/.local/share/...`)

```json
{
  "routes": [
    { "webhookUrl": "https://…", "numbers": ["5511999999999", "5511888888888"] },
    { "webhookUrl": "https://…", "numbers": ["*"] }
  ]
}
```

- Sem rotas, o bridge sobe (para parear o telefone), mas nada chega a bot nenhum.
- O formato antigo, com `webhookUrl` e `allowedNumbers` no mesmo nível, ainda é lido: vira uma rota.
- `binary` (opcional): caminho do programa, se `messaging-agent-bridge` não estiver no PATH.
- `bind` (opcional): só `127.0.0.1:porta`.
- `sendIntervalSecs` (padrão `20`) e `sendJitterSecs` (padrão `20`): pausa entre envios pela API a números diferentes, mais uma variação aleatória de até `sendJitterSecs`. Respostas a quem já escreveu para o bot saem na hora. `0` nos dois desliga. Também dá para mudar no painel, em "Pausa entre envios pela API".
- `knowledgeBase` (padrão `false`): usa as mensagens do WhatsApp como base de conhecimento local, gravada em `knowledge\` na mesma pasta (`%LOCALAPPDATA%\messaging-agent-bridge\knowledge\` no Windows), um JSONL por conversa. No painel, fica na seção "3. Conectar telefone". O histórico antigo só vem numa pareação nova, e o painel avisa antes de salvar. O bridge nunca desconecta a sessão sozinho. Com a opção desligada, o painel oferece apagar a base. Nada da base vai aos bots.
- `conversationLog` (padrão `true`): registro de atendimentos (aba Atendimentos). Guarda o texto das conversas com os bots por 30 dias em `conversations.jsonl`, na mesma pasta. `false` desliga.
- `markReadOnReply` (padrão `true`): quando o bot envia uma mensagem ou imagem para uma conversa, marca como lidas (tiques azuis) as mensagens recebidas dela. No painel, fica em "Confirmação de leitura". Para marcar sem responder, use `POST /messages/read` (ver o README do repositório).

- `channels.instagram.enabled` (padrão `false`): liga o canal Instagram. Com token do Facebook (`EAA…`) sem Página ligada à conta, informe também o ID da conta do Instagram no painel; ele vai no mesmo arquivo do token (`userId`). No painel, é a caixa "Ligar o canal Instagram"; mudar reinicia o bridge, sem perder a sessão do WhatsApp.

O token do Instagram fica em `instagram-token.json`, na mesma pasta, com acesso só do usuário (gravado pelo painel, nunca no log). O bridge lê o arquivo a cada chamada, então trocar o token vale sem reiniciar, e grava ali o token renovado a cada 7 dias. Os posts ficam em `instagram-posts.json`, ao lado. Para gerar o token: em developers.facebook.com, crie um app do tipo Empresa com o produto Instagram, adicione a conta profissional em "API com login do Instagram" e gere o token com `instagram_business_basic` e `instagram_business_content_publish`.

O token do webhook, se o bot pedir um, vai para os segredos do plugin (chave `webhookToken`). O token da API é criado sozinho (chave `apiToken`), e o plugin o grava também em `api-token`, na mesma pasta do `settings.json` (no Windows, `%LOCALAPPDATA%\messaging-agent-bridge\api-token`), com acesso só do usuário. Assim, agentes locais podem chamar a API com `Authorization: Bearer <conteúdo do arquivo>`. O arquivo é regravado quando o token muda.

O item "WhatsApp" na barra de status mostra o estado da sessão. Ele também faz o Orca manter o worker do plugin rodando enquanto o plugin estiver ativo; sem ele, o worker era encerrado por ociosidade e o bridge parava junto.

O programa precisa existir: `cargo install --path apps/api --force` na raiz do repositório. Reinstale depois de atualizar o repositório, senão o painel não acha o QR.

## Testes

```powershell
node --experimental-test-coverage --test-coverage-exclude='**/*.test.ts' --test-coverage-lines=100 --test-coverage-branches=100 --test-coverage-functions=100 --test orca-plugin/src/*.test.ts
```

Os testes cobrem 100% de linhas, ramos e funções de `src/`, com o Orca, o processo e a rede trocados por versões falsas. O painel (`panel/index.html`) não tem teste automatizado.

## Não verificado

- Instalação e ativação dentro do Orca com a versão mais nova do painel.
- Que os nomes dos menus do guia batem com o Orca instalado.
- Entrega real de mensagens ao webhook de um bot do Orca.
- Assinatura opcional do Orca (Standard Webhooks): o bridge ainda não assina as chamadas.
- Publicação real no Instagram: o fluxo foi testado contra um servidor falso que imita a Graph API, não contra a conta de verdade.
