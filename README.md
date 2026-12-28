# messaging-agent-bridge

Ponte local em Rust para agentes lerem e responderem mensagens de apps de conversa.
Hoje tem o WhatsApp; a ideia é adicionar outros canais (ex.: Instagram) no mesmo modelo.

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
- `GET /session`: `connected`, `awaiting_pairing` ou `disconnected`
- `GET /messages?limit=N`: mensagens recentes recebidas (texto ou mídia)
- `POST /messages` com `{"chat": "...", "text": "..."}`: envia texto

Mídia recebida é salva em `data/media/`.

## Configuração

Copie `apps/api/.env.example` e ajuste. Variáveis:

- `MODE`: `http`, `worker` ou `cli`
- `WHATSAPP_SESSION_DB`: banco da sessão (padrão `data/whatsapp-session.db`)
- `HTTP_BIND`: endereço da API (padrão `127.0.0.1:8080`)
- `API_TOKEN`: obrigatório no modo `http`

## Desenvolvimento

```powershell
cargo build -p messaging-agent-bridge
cargo test
cargo clippy --all-targets -- -D warnings
```

Estrutura em camadas (`apps/api/src`): `domain` (regras puras), `application` (casos de uso e portas),
`infra` (adaptadores externos, como o WhatsApp) e `adapters` (entradas: CLI, worker e HTTP).

`data/` guarda chaves de sessão e mídias. Não versionar.
