# messaging-agent-bridge

Ponte local em Rust para agentes lerem e responderem mensagens e publicarem em redes sociais.
Cada rede é um **canal**: hoje o WhatsApp (mensagens) e o Instagram (publicar e agendar posts).
`GET /channels` lista os canais ligados; novos canais entram no mesmo modelo (uma porta em
`application`, a implementação em `infra/<canal>` e as rotas em `/<canal>/...`).

> **Aviso:** a conexão com o WhatsApp usa a biblioteca não oficial `whatsapp-rust`.
> O WhatsApp pode bloquear números que façam automação. Use só um número secundário para testes.

## Modos (`MODE`)

- `cli`: pareia o número mostrando o QR no terminal. Com `send <chat> <texto>`, envia uma mensagem e sai.
- `worker`: mantém a sessão ativa e registra as mensagens recebidas.
- `http` (padrão): API local para os agentes.
- `connector` (argumento, não `MODE`): conector do Orca Messenger Relay, que fala JSON-RPC por stdin/stdout. Ver [connectors/orca](connectors/orca/README.md).

## API local (`MODE=http`)

Escuta em `127.0.0.1:8080` por padrão. Exige `Authorization: Bearer <API_TOKEN>`, exceto em `/health`.

- `GET /health`: `ok`
- `GET /channels`: canais ligados e o estado de cada um: `[{"id":"whatsapp","kind","state","features":["messages"]}, {"id":"instagram","state","features":["publish"],"account":"@usuario"}]`. `state` é `connected`, `disconnected`, `awaiting_pairing` ou `not_configured` (com o motivo em `detail`)

### Vários números de WhatsApp (conexões)

Cada número de WhatsApp é uma conexão, com processo, sessão, rotas de bot, configurações, base de conhecimento e atendimentos próprios. A de sempre se chama `principal`; as outras são criadas no painel (Conexões › + Nova conexão › WhatsApp).

- A API de todos os números fica em `127.0.0.1:8080`, com o mesmo token. Para falar com outro número, informe a conexão de um destes jeitos: parâmetro `?connection=loja`, cabeçalho `X-Connection: loja` ou campo `"connection": "loja"` no corpo JSON. Vale para todas as rotas do WhatsApp (`/session`, `/messages`, `/messages/image`, `/messages/video`, `/messages/buttons`, `/messages/read`, `/messages/edit`, `/messages/delete`, `/contacts`, `/groups`, `/pairing`, `/activity`, `/conversations...`)
- **Sem `connection`, o pedido vai ao número principal**, como antes: quem já usa a API não precisa mudar nada
- Conexão desconhecida: 404 com a lista em `GET /connections`. Conexão parada: 502
- `GET /connections`: `[{"id":"principal","name":"","state":"connected","phone":"55...","main":true}, {"id":"loja","name":"Loja","state":"awaiting_pairing","main":false}]`. `state` é `connected`, `awaiting_pairing`, `disconnected` ou `offline` (o processo do número não respondeu)
- O webhook diz de qual número veio cada mensagem: `"connection"` e `"connectionName"` no corpo (e em cada item de `messages`). Para responder pelo mesmo número, mande o mesmo `connection` no `POST /messages`. Enquanto o principal é o único número, o corpo dele fica como sempre, sem esses campos
- O Instagram roda só no número principal

Por dentro: o principal escuta em `127.0.0.1:8080` e repassa os pedidos com `connection` ao processo do outro número (`127.0.0.1:8081`, `8082`...). Cada número guarda tudo em `<pasta de dados>/whatsapp/<id>/` (sessão, `knowledge/`, `conversations.jsonl`, `activity.jsonl`, contatos e mídia); o principal continua na pasta de dados, como sempre.

### WhatsApp

- `GET /session`: `{"state","connection","connectionName","phone"}`, com `state` igual a `connected`, `awaiting_pairing` ou `disconnected`
- `GET /messages?limit=N`: mensagens recentes recebidas (texto ou mídia), cada uma com a `connection` que a recebeu
- `POST /messages` com `{"chat": "...", "text": "..."}`: envia texto. `chat` é o JID (`5511999999999@s.whatsapp.net`) ou o `chatId` recebido. Envios a números diferentes respeitam a pausa de `SEND_INTERVAL_SECS`: a requisição fica esperando a vez. Responde `{"status":"sent","id":"..."}`, com o id da mensagem enviada (para editar ou apagar depois)

- `POST /messages/image` com `{"chat": "...", "path": "C:\\caminho\\foto.png", "caption": "opcional"}`: envia uma imagem PNG ou JPEG desta máquina, de até 16 MB. O tipo é conferido pelo conteúdo, não pela extensão. Segue a mesma pausa entre envios do texto. Erros de arquivo respondem 400 antes de entrar na fila. Responde `{"status":"sent","id":"..."}`, como o texto
- `GET /contacts?q=nome&limit=N`: busca contatos pelo nome, sem diferenciar maiúsculas nem acentos, exigindo todas as palavras de `q` (mínimo de 2 letras; `limit` padrão 20, máximo 100). Responde `[{"name","jid","phone","source"}]`, com `source` igual a `agenda` (nome salvo no celular) ou `pushname` (nome que a pessoa mostra no WhatsApp). Os nomes da agenda vêm primeiro. Use o `jid` como `chat` no envio
- `POST /messages/read` com `{"chat": "...", "ids": ["opcional"], "sender": "opcional"}`: marca como lidas (tiques azuis) as mensagens recebidas da conversa, sem responder. Sem `ids`, marca todas as que chegaram com o bridge rodando e ainda não foram lidas; com `ids`, só essas (ids que o bridge não viu chegar também são aceitos; em grupo, informe em `sender` quem os mandou). `chat` pode vir como `@lid` ou `@s.whatsapp.net`: o mesmo contato é reconhecido pelos dois. Responde `{"status":"read","marked":N}`; 409 sem sessão conectada. Não passa pela pausa entre envios
- `POST /messages/react` com `{"chat": "...", "id": "<messageId>", "emoji": "👀", "sender": "opcional"}`: reage à mensagem, para mostrar o andamento (👀 viu, ⏳ trabalhando, ✅ pronto). Cada número tem uma reação por mensagem, então a nova troca a anterior; `"emoji": ""` tira a reação. Vale em conversas particulares (`@s.whatsapp.net` ou `@lid`) e em grupos, com o `messageId` do webhook. Em grupo, `sender` é quem mandou a mensagem (JID); sem ele, o bridge procura a mensagem na caixa de recebidas e nos atendimentos e, por último, aceita o telefone (`from` do webhook). Responde `{"status":"reacted"}`; 400 com emoji inválido (um emoji só) ou grupo sem como saber o remetente, 409 sem sessão conectada ou com a conversa pausada no painel, 502 se o WhatsApp recusar. A reação aparece na bolha da mensagem nos Atendimentos, não vai ao webhook e não passa pela pausa entre envios
- `POST /messages/edit` com `{"chat": "...", "id": "...", "text": "novo texto"}`: troca o texto de uma mensagem de texto enviada por este número (pelo bridge ou pelo dono no celular). O WhatsApp só aceita até 15 minutos depois do envio; fora disso responde 422 com a idade da mensagem. Responde `{"status":"edited","id","chat","windowChecked"}`
- `POST /messages/delete` com `{"chat": "...", "id": "..."}`: apaga para todos uma mensagem enviada por este número, até 2 dias e 12 horas depois do envio (fora disso, 422). Responde `{"status":"deleted","id","chat","windowChecked"}`

Na edição e na exclusão, `chat` pode vir como `@lid` ou `@s.whatsapp.net`: o bridge acha a mensagem pelo id nas duas formas do contato e manda o aviso para a conversa do envio original. Ele procura o id em `sent-messages.json`, ao lado do banco da sessão, onde guarda id, conversa, hora e tipo de cada envio pela API (sem o texto) por 2 dias e meio. Depois procura na base de conhecimento, quando ela está ligada, o que vale para mensagens enviadas antes desta versão ou pelo celular, com o id tirado do log ou da base. Se não achar, tenta mesmo assim na conversa informada e responde `windowChecked: false`, porque não deu para conferir a janela; o WhatsApp ignora o pedido se ela já tiver passado. Outros erros: 400 com campo vazio ou ao editar uma imagem, 403 com o id de uma mensagem recebida, 409 sem sessão conectada e 502 se o WhatsApp falhar.

Com `MARK_READ_ON_REPLY` ligado (padrão), cada envio bem-sucedido por `POST /messages` ou `POST /messages/image` marca como lidas as mensagens pendentes daquela conversa. Uma falha ao marcar só vai para o log

Mídia recebida é salva em `data/media/`.

Os nomes para a busca ficam em `contacts.json`, ao lado do banco da sessão. Eles vêm da agenda do celular (sincronização de estado do WhatsApp; se ainda não houver nenhum nome da agenda, o bridge pede essa sincronização uma vez ao conectar), dos nomes das mensagens recebidas e do histórico, e dos nomes da base de conhecimento, quando ela está ligada.

### Projetos liberados por grupo

O dono escolhe no painel (WhatsApp › Configurações › **Projetos liberados por grupo**) quais projetos do Orca cada grupo pode pedir para o bot mexer (corrigir bug etc.). A lista de projetos vem de `orca repo list`. Padrão: nenhum. Fica em `settings.json` (`groupProjects`, por conexão) e chega ao bridge em `GROUP_PROJECTS`.

- `GET /groups/permissions?chat=<id>@g.us` (aceita `connection` como as outras rotas): `{"chat":"...@g.us","groupName":"Digital Connecting","projects":[{"id":"...","name":"...","path":"..."}]}`. Grupo sem configuração: `projects: []`. `groupName` é `null` enquanto a sessão não informar o nome. `chat` que não é grupo: 400. **É a fonte de verdade para o bot**
- O webhook das mensagens de um grupo com projetos liberados traz `"allowedProjects": ["nome", ...]`, só como informação. Sem projetos, o corpo fica como sempre

### Atendimentos (painel)

Com `CONVERSATION_LOG` ligado (padrão), o bridge anota as conversas que passam pelos bots: cada mensagem do cliente que casou com uma rota (e se o webhook a aceitou, em quantas tentativas, ou o erro), cada envio pela API (texto, imagem, vídeo, botões) e o que o dono escrever pelo celular nessas conversas. O texto fica só nesta máquina, em `conversations.jsonl` ao lado da sessão, por 30 dias.

- `GET /conversations`: `[{"chat","group","name","phone","lastTs","lastAuthor","lastSender","preview","messages","paused","status"}]`, da mais recente para a mais antiga. `status` é `waiting` (o cliente escreveu por último), `failed` (a última dele não chegou ao bot), `paused` ou `answered`. `lastAuthor` é `customer`, `bot`, `owner` (celular) ou `operator` (painel). Cada grupo é uma conversa só (`chat` é o `...@g.us`, `group: true`, `name` é o nome do grupo no WhatsApp e `lastSender` quem escreveu por último); as conversas particulares de quem está no grupo continuam separadas
- `GET /conversations/messages?chat=...&limit=N`: `{"chat","group","name","paused","messages":[...]}`, as últimas N (padrão 200, máximo 1000). Do cliente vêm também `delivery` (`pending`, `delivered`, `failed`, `paused`), `attempts`, `error` e quem escreveu (`name`, `phone`, `sender`; num grupo, cada mensagem traz o seu). Mídia vem em `media: {"kind","path","mime","fileName","size"}`; sem `size`, o arquivo não está disponível (vídeo recebido, que o bridge não baixa, ou arquivo apagado)
- `GET /conversations/media?path=...`: o arquivo de uma mensagem, com o tipo pela extensão. Só entrega arquivos de dentro da pasta `media` da conexão (caminhos de fora, com `..` ou links para fora respondem 404). O que o bot envia de fora dessa pasta (`/messages/image`, `/messages/video`, prévias da aprovação do Instagram) ganha uma cópia em `media/sent/` ao ser anotado
- `POST /conversations/pause` com `{"chat"}`: uma pessoa assume a conversa. As mensagens do cliente ficam só no registro, sem ir ao bot, e os envios do bot para ela respondem 409. Fica gravado em `paused-chats.json`, então vale depois de reiniciar
- `POST /conversations/resume` com `{"chat"}`: devolve a conversa ao bot
- `POST /conversations/redeliver` com `{"chat","id"?}`: manda de novo ao bot uma mensagem do cliente (sem `id`, a última dele), mesmo com a conversa pausada. Responde 202; o resultado aparece na conversa
- `POST /messages` aceita `"origin": "panel"`: é a resposta de uma pessoa pelo painel. Passa mesmo com a conversa pausada e aparece como `operator`

`chat` pode vir como `@lid` ou como `<telefone>@s.whatsapp.net`: os dois caem na mesma conversa depois que o cliente escreve. Com o registro desligado, as rotas `/conversations` respondem 404 e nada é gravado.

### Instagram

Usa a API oficial da Meta (Instagram API com login do Instagram, `graph.instagram.com`, Graph API v24.0). Precisa de conta **profissional** (Empresa ou Criador) e de um token de acesso dela com `instagram_business_basic` e `instagram_business_content_publish`. O canal liga com `INSTAGRAM_TOKEN_FILE`; sem o arquivo do token, as rotas respondem 409 e o canal aparece como `not_configured`. Desligado, as rotas respondem 404.

- `GET /instagram/account`: `{"userId","username","accountType","mediaCount","followers","quotaUsed","quotaTotal"}`. A cota é o limite da Meta de 100 posts pela API em 24 h
- `POST /instagram/posts` com `{"type": "image" | "carousel" | "reel" | "story", "media": ["https://…"], "caption": "…", "scheduledAt": "2027-01-05T18:00:00-03:00", "approval": "now", "cover": "C:\\capas\\reel.jpg"}`: agenda um post. Sem `scheduledAt`, publica já. `scheduledAt` aceita ISO 8601 com fuso ou segundos Unix; no passado (mais de 2 min), 400. `"approval": "now"` manda a prévia para aprovar na hora, sem esperar a antecedência. `cover` (opcional, só `reel`) é a capa do reel: veja abaixo. Responde 201 com o post (`status: "scheduled"`); a publicação roda em segundo plano
- `GET /instagram/posts?status=scheduled`: posts do mais novo para o mais antigo (filtro opcional: `scheduled`, `publishing`, `published`, `failed`, `cancelled`)
- `GET /instagram/posts/{id}`: um post
- `PATCH /instagram/posts/{id}` com `{"caption"?, "media"?, "scheduledAt"?, "approval"?, "cover"?}`: muda um post ainda agendado (409 nos outros). `"cover": ""` tira a capa do reel. A mudança pede aprovação de novo
- `DELETE /instagram/posts/{id}`: cancela um post agendado. Publicado não volta pela API
- `POST /instagram/posts/{id}/publish`: publica já um agendado, ou tenta de novo um que falhou
- `GET /instagram/trends?hashtags=a,b&limit=10`: posts em alta (`top_media`) nas hashtags, do mais engajado para o menos (`{"hashtags","niche","posts":[{"hashtag","id","caption","mediaType","permalink","likes","comments","timestamp"}],"errors"}`). Sem `hashtags`, usa as da conta. Só com token `EAA…`, e o app da Meta precisa do recurso *Instagram Public Content Access*. A Meta permite 30 hashtags diferentes por conta a cada 7 dias
- `GET /instagram/accounts?group=<id>@g.us`: as contas (`{"id","name","niche","hashtags","groups","username","main","configured","hasBot"}`), ou só as de um grupo

**Várias contas.** Cada rota acima também existe por conta, em `/instagram/{conta}/...` (por exemplo, `POST /instagram/loja/posts`); sem a conta, vale a principal. As contas ficam em `instagram-accounts.json`, ao lado do token, e o painel as edita:

```json
{"accounts": [
  {"id": "principal", "name": "Digital", "niche": "marketing digital", "hashtags": ["marketingdigital"], "groups": ["1203…@g.us"], "botUrl": "https://…"},
  {"id": "loja", "name": "Loja", "groups": ["1203…@g.us"]}
]}
```

A `principal` usa `instagram-token.json` e `instagram-posts.json`. As outras ficam em `instagram/<id>/`, com os mesmos nomes. `groups` são os grupos do WhatsApp do projeto: lá chegam os pedidos e as prévias. `botUrl` é o webhook do bot do Orca que atende esses grupos: o que a equipe escreve lá vai a ele (de qualquer participante, inclusive do dono pelo celular). Sem o arquivo, só existe a principal, com o grupo de `instagram-approval.json`. O roteiro para o bot está em [`orca-plugin/BOT-INSTAGRAM.md`](orca-plugin/BOT-INSTAGRAM.md).

Cada post vem como `{"id","kind","media":[{"url","video"}],"caption","scheduledAt","scheduledAtIso","createdAt","status"}`, mais `mediaId`, `permalink` e `publishedAt` quando publicado, e `error` quando falhou. Reel com capa traz `cover` (o caminho pedido) e, se saiu sem ela, `coverError` com o motivo.

Regras conferidas antes de agendar (erro 400 com o motivo): foto leva uma foto; reel, um vídeo; story, uma foto ou um vídeo e sem legenda; carrossel, de 2 a 10 mídias. Legenda com até 2.200 caracteres, 30 hashtags e 20 menções. Fotos em JPEG. `media` aceita a URL ou o caminho (vídeo é deduzido de `.mp4`, `.mov` e `.m4v`, e todo reel é vídeo) ou `{"url","video"}`.

Cada mídia pode ser:

- **Uma URL pública `https://`.** O Instagram baixa dela na hora de publicar, então ela tem que continuar no ar até lá.
- **O caminho completo de um arquivo nesta máquina** (ex.: `C:\\artes\\post.jpg`), sem configurar nada. O bridge confere na hora de agendar se o arquivo existe e se a foto é JPEG (400 se não), e precisa que o arquivo continue lá até publicar:
  - **Vídeo** vai pelo mesmo link público temporário das fotos (`video_url`), porque o envio direto aos servidores da Meta (upload "resumable") passou a recusar reels com `ProcessingFailedError`. Se nenhum túnel abrir (ou com `INSTAGRAM_MEDIA_TUNNELS=off`), o vídeo vai pelo envio direto, como antes.
  - **Foto** precisa de URL, então o bridge a serve num link aleatório de um servidor interno (só em `127.0.0.1`, que só responde aos arquivos daquela publicação) e abre um túnel público até ele, sem cadastro: primeiro o `cloudflared`, se estiver instalado; depois o pinggy, pelo `ssh` que já vem no sistema. Antes de mandar o link ao Instagram, o bridge confere que ele abre e entrega o arquivo inteiro; se nenhum túnel funcionar, o post vira `failed` com o motivo. O túnel fecha assim que a publicação termina. O link do pinggy gratuito leva o IP público da máquina no nome; só o Instagram o vê.
  - `CONNECTION_ID` (padrão `principal`) e `CONNECTION_NAME`: qual número este processo atende. Letras minúsculas, dígitos e `-`
- `WHATSAPP_CONNECTIONS`: (só no principal) os outros números, para repassar os pedidos com `connection`: `[{"id":"loja","name":"Loja","bind":"127.0.0.1:8081"}]`. O plugin do Orca preenche sozinho
- `GROUP_PROJECTS`: (opcional) projetos do Orca liberados por grupo: `{"<id>@g.us":[{"id","name","path"}]}`. O plugin do Orca preenche sozinho
- `INSTAGRAM_MEDIA_TUNNELS` escolhe os túneis e a ordem (padrão `cloudflared,pinggy`); `off` desliga e aí só valem URLs.

**Capa do reel (`cover`).** Campo opcional, só para `"type": "reel"`: o caminho completo de uma imagem **JPEG de 1080x1920** nesta máquina (ex.: `"cover": "C:\\capas\\reel.jpg"`). O bridge confere na hora de agendar que o arquivo existe, é JPEG e tem exatamente 1080x1920 (400 se não; `.jpg`/`.jpeg`, sem URL). Na publicação, a capa vai pelo mesmo túnel que entrega vídeos e fotos, com a mesma conferência do link, e segue à Meta como `cover_url` no contêiner do reel. Se o link da capa não abrir, o reel sai sem capa (o vídeo tenta o túnel de novo sozinho e, sem túnel, vai pelo envio direto), e o motivo fica em `coverError` no post e no log; o post não falha por isso. Sem `cover`, nada muda: o Instagram usa o `thumb_offset` ou o primeiro quadro do vídeo. A prévia de aprovação no WhatsApp mostra a capa depois do vídeo.

O agendador roda dentro do bridge (a API do Instagram não agenda sozinha): olha a fila a cada 30 s e na hora em que entra um post para agora. Para publicar, cria o contêiner da mídia (os itens do carrossel primeiro), espera o Instagram processar (vídeo pode levar minutos) e publica. Se o bridge parar no meio de uma publicação, o post vira `failed` ao voltar, para não sair duplicado: confira no Instagram antes de tentar de novo. Os posts ficam em `instagram-posts.json`, na mesma pasta do arquivo do token (os 500 terminados mais recentes).

**Aprovação pelo WhatsApp e comandos no grupo.** Com grupos na conta, ou com `instagram-approval.json` ao lado do token (`{"chat": "<id>@g.us", "leadMinutes": 5}`, ou `{"approvers": ["5554…"]}` para aprovar no privado), só sai post aprovado. `leadMinutes` antes do horário (ou na hora, com `"approval": "now"`), o bridge manda a prévia com os botões **Aprovar**, **Ajustar** e **Recusar**. O primeiro clique decide. Ajustar e Recusar cancelam o post e pedem o motivo, que fica gravado. Se a conta tem bot, o bridge conta a ele numa mensagem (`[bridge] … pediu ajuste …`, com a mídia e a legenda), para ele refazer. No grupo, o bridge também atende comandos de qualquer participante:

- Foto ou vídeo com a legenda começando por `story` (ou `story 18h`, `story às 9:30`): story agora ou no horário
- `post <legenda>` ou `post 18h30 <legenda>`: foto no feed (vídeo vira reel). `reel <legenda>`: reel
- Com mais de uma conta no grupo, a legenda diz qual (`story loja`); senão, o bridge pergunta com botões
- O bridge monta o post e manda a prévia na hora (mesmo se for agendado). Quando sai, responde com o link (ou com o erro)
- Texto `fila`: o que está agendado. `ajuda`: os comandos

O resto vai ao bot do grupo: pedidos sem foto ("story sobre a promoção", "me dá ideias"), edição de imagem, temas do que está em alta. Horários são de Brasília. Se o horário já passou hoje, fica para amanhã. Foto precisa ser JPEG (as do WhatsApp são). Carrossel ainda não sai pelos comandos com foto, só pelo bot ou pela API.

O arquivo do token é JSON (`{"token","savedAt","userId"?}`) ou só o token em texto. O bridge o lê a cada chamada, então trocar o token vale na hora. O token nunca vai para o log nem para as mensagens de erro. Os dois tipos de token da Meta valem:

- `IGAA…` (login do Instagram): chamadas em `graph.instagram.com`, conta de `/me`. Vence em 60 dias; o bridge o renova a cada 7 dias e grava o novo no mesmo arquivo.
- `EAA…` (login do Facebook, ou o "login unificado" dos apps novos da Meta): chamadas em `graph.facebook.com`. A conta é a do Instagram ligada à primeira Página do token que tiver uma (`/me/accounts`), ou a de `userId` no arquivo. O bridge não renova esse token (precisaria da chave secreta do app): quando vencer, gere outro e salve no painel.

## Configuração

Copie `apps/api/.env.example` e ajuste. Variáveis:

- `MODE`: `http`, `worker` ou `cli`
- `WHATSAPP_SESSION_DB`: banco da sessão (padrão `data/whatsapp-session.db`)
- `HTTP_BIND`: endereço da API (padrão `127.0.0.1:8080`)
- `API_TOKEN`: obrigatório no modo `http`
- `WEBHOOK_URL`: (opcional, modo `http`) URL do webhook do bot. Cada mensagem de um número permitido é enviada por POST, no formato do relay do Orca (esquema 1), com `X-Relay-Schema: 1`
- `WEBHOOK_TOKEN`: (opcional) enviado ao webhook em `Authorization: Bearer`
- `ALLOWED_NUMBERS`: números separados por vírgula, com DDI e DDD. Só conversas privadas desses números vão ao webhook. Vazio: nada sai
- `SEND_INTERVAL_SECS` (padrão `20`) e `SEND_JITTER_SECS` (padrão `20`): pausa mínima entre envios a números diferentes no `POST /messages`, mais uma variação aleatória de até `SEND_JITTER_SECS`. Os envios esperam numa fila. Respostas a quem já escreveu para o bot desde que o bridge subiu, e envios seguidos ao mesmo número, saem sem espera. `0` nos dois desliga

- `MARK_READ_ON_REPLY` (padrão ligado): quando o bot responde numa conversa, marca como lidas as mensagens recebidas dela. `0` ou `false` desliga
- `CONVERSATION_LOG` (padrão ligado): registro de atendimentos para o painel (texto das conversas com os bots, 30 dias). `0` ou `false` desliga. Ver "Atendimentos" acima
- `KNOWLEDGE_DIR`: (opcional) liga a base de conhecimento local. Ver abaixo
- `INSTAGRAM_TOKEN_FILE`: (opcional) liga o canal Instagram, com o token neste arquivo. Ver "Instagram" acima
- `INSTAGRAM_MEDIA_TUNNELS` (padrão `cloudflared,pinggy`): túneis para entregar fotos locais ao Instagram, na ordem. `off` desliga

### Base de conhecimento (opcional)

Com `KNOWLEDGE_DIR` definido, o bridge grava as mensagens do WhatsApp só nesta máquina, um arquivo JSONL por conversa (`<KNOWLEDGE_DIR>/<jid com _>.jsonl`). Cada linha tem `{"id","chat","sender","fromMe","name","text","ts","source"}`, com `ts` em segundos Unix e `source` igual a `history` (histórico sincronizado) ou `live` (recebida com o bridge rodando). Só entram mensagens com texto ou legenda, inclusive as enviadas por este número e as de grupos. Ids repetidos não são gravados de novo.

- Numa pareação nova, o bridge pede o histórico completo (`require_full_sync`, até 3650 dias; o WhatsApp entrega o que permitir). Numa sessão já pareada, só as mensagens de agora em diante e os blocos de histórico que o WhatsApp ainda mandar.
- Mensagens do histórico nunca passam pelo repasse: não vão ao webhook nem à caixa `GET /messages`. As novas continuam indo ao webhook pelas regras de sempre.
- Sem `KNOWLEDGE_DIR`, nada é gravado.

Falhas de entrega são tentadas até 4 vezes (1 s, 2 s, 4 s). Depois disso a mensagem é descartada e o id dela vai para o log.

## Desenvolvimento

```powershell
cargo build -p messaging-agent-bridge
cargo test
cargo clippy --all-targets -- -D warnings
```

Estrutura em camadas (`apps/api/src`): `domain` (regras puras), `application` (casos de uso e portas),
`infra` (adaptadores externos, como o WhatsApp) e `adapters` (entradas: CLI, worker e HTTP).

`data/` guarda chaves de sessão e mídias. Não versionar.
