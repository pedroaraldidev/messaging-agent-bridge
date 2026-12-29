# Plugin do Orca: messaging-agent-bridge

Liga o WhatsApp a um bot do Orca, sem o Messenger Relay. Enquanto o Orca estiver aberto, o plugin roda o `messaging-agent-bridge` (modo `http`): cada mensagem de um número permitido é enviada ao webhook do bot, e as respostas do bot saem pela API local.

> [!WARNING]
> **Não oficial.** Não tem aprovação do WhatsApp. O WhatsApp pode restringir ou banir a conta. Use um número secundário.

## Painel

O painel "Messaging Agent Bridge" mostra se o bridge está rodando e o estado do WhatsApp, mostra o QR de pareamento quando há sessão para parear, e permite editar o webhook, os números permitidos e o token do webhook. Também tem botões para iniciar e parar o bridge.

## Estado atual

- `orca-plugin.json`: manifesto (`trusted-worker`, `pluginApi` 1, `main` em `orca-plugin/src/worker.ts`, painel em `orca-plugin/panel/index.html`).
- `src/worker.ts`: `activate` roda o bridge e registra os handlers do painel (`bridge.status`, `bridge.saveSettings`, `bridge.saveWebhookToken`, `bridge.start`, `bridge.stop`). `deactivate` para o processo.
- `panel/index.html`: painel em HTML e JavaScript puro, sem etapa de build. Atualiza o status a cada 2 s.
- `src/config.ts`: valida `settings.json` e monta o ambiente do bridge. Sem I/O.
- `src/supervisor.ts`: reinicia o processo com espera crescente (1 s a 60 s) e zera a espera depois de 5 min rodando.

## Configuração

Crie `settings.json` na pasta de dados do plugin:

- Windows: `%LOCALAPPDATA%\messaging-agent-bridge\settings.json`
- macOS: `~/Library/Application Support/messaging-agent-bridge/settings.json`
- Linux: `$XDG_DATA_HOME/messaging-agent-bridge/settings.json` (ou `~/.local/share/...`)

```json
{
  "webhookUrl": "http://127.0.0.1:PORTA/CAMINHO",
  "allowedNumbers": ["5511999999999"]
}
```

- `webhookUrl` é opcional. Sem ele, o bridge roda (para parear o telefone), mas nada chega ao bot. Copie a URL do webhook do bot no Orca. Também dá para preencher tudo pelo painel.
- `allowedNumbers`: números com DDI e DDD. Só esses recebem mensagens no bot. Vazio: nada sai.
- `binary` (opcional): caminho do programa, se `messaging-agent-bridge` não estiver no PATH.
- `bind` (opcional): só `127.0.0.1:porta`.

O token do webhook, se o bot pedir um, vai para os segredos do plugin (chave `webhookToken`). O token da API é criado sozinho (chave `apiToken`).

O programa precisa existir: `cargo install --path apps/api` na raiz do repositório.

## Testes

```powershell
node --test orca-plugin/src/config.test.ts orca-plugin/src/supervisor.test.ts
```

Os testes cobrem a validação da configuração, o ambiente do bridge e o reinício do processo. O `worker.ts` não tem teste automatizado: depende da API do Orca, que só pode ser testada instalando o plugin.

## Não verificado

- Instalação e ativação dentro do Orca.
- Que o Orca aceite o `orca-plugin.json` deste repositório sem ajustes.
- Entrega real de mensagens ao webhook de um bot do Orca.
