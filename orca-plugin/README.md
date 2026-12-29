# Plugin do Orca: messaging-agent-bridge

Liga o WhatsApp a bots do Orca, sem o Messenger Relay. Enquanto o Orca estiver aberto, o plugin roda o `messaging-agent-bridge` (modo `http`). Cada mensagem privada de um número atendido vai ao webhook do bot dele, e as respostas do bot saem pela API local.

> [!WARNING]
> **Não oficial.** Não tem aprovação do WhatsApp. O WhatsApp pode restringir ou banir a conta. Use um número secundário.

## Painel

O painel "Messaging Agent Bridge" mostra se o bridge está rodando e o estado do WhatsApp, e mostra o QR de pareamento quando há sessão para parear. Também permite:

- **Bots e números:** uma linha por bot, no formato `URL do webhook | números`. Um número só vai para o primeiro bot da lista que o atende. `*` quer dizer qualquer número.
- **Token do webhook:** opcional, guardado nos segredos do plugin. Vale para todas as rotas.
- Botões para iniciar e parar o bridge.

O painel tem um guia de como copiar a URL do webhook do bot no Orca.

## Estado atual

- `orca-plugin.json`: manifesto (`trusted-worker`, `pluginApi` 1, `main` em `orca-plugin/src/worker.ts`, painel em `orca-plugin/panel/index.html`).
- `src/worker.ts`: `activate` roda o bridge e registra os handlers do painel (`bridge.status`, `bridge.saveSettings`, `bridge.saveWebhookToken`, `bridge.start`, `bridge.stop`). `deactivate` para o processo.
- `src/config.ts`: valida `settings.json`, lê e grava as rotas do painel, e monta o ambiente do bridge. Sem I/O.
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
- `markReadOnReply` (padrão `true`): quando o bot envia uma mensagem ou imagem para uma conversa, marca como lidas (tiques azuis) as mensagens recebidas dela. No painel, fica em "Confirmação de leitura". Para marcar sem responder, use `POST /messages/read` (ver o README do repositório).

O token do webhook, se o bot pedir um, vai para os segredos do plugin (chave `webhookToken`). O token da API é criado sozinho (chave `apiToken`), e o plugin o grava também em `api-token`, na mesma pasta do `settings.json` (no Windows, `%LOCALAPPDATA%\messaging-agent-bridge\api-token`), com acesso só do usuário. Assim, agentes locais podem chamar a API com `Authorization: Bearer <conteúdo do arquivo>`. O arquivo é regravado quando o token muda.

O item "WhatsApp" na barra de status mostra o estado da sessão. Ele também faz o Orca manter o worker do plugin rodando enquanto o plugin estiver ativo; sem ele, o worker era encerrado por ociosidade e o bridge parava junto.

O programa precisa existir: `cargo install --path apps/api --force` na raiz do repositório. Reinstale depois de atualizar o repositório, senão o painel não acha o QR.

## Testes

```powershell
node --test orca-plugin/src/config.test.ts orca-plugin/src/supervisor.test.ts orca-plugin/src/status.test.ts
```

Os testes cobrem a validação das rotas, o formato antigo, o ambiente do bridge e o reinício do processo. O `worker.ts` não tem teste automatizado: depende da API do Orca, que só pode ser testada instalando o plugin.

## Não verificado

- Instalação e ativação dentro do Orca com a versão mais nova do painel.
- Que os nomes dos menus do guia batem com o Orca instalado.
- Entrega real de mensagens ao webhook de um bot do Orca.
- Assinatura opcional do Orca (Standard Webhooks): o bridge ainda não assina as chamadas.
