# Conector do Orca Messenger Relay

Liga o WhatsApp (pelo `messaging-agent-bridge`) ao [Orca Messenger Relay](https://github.com/jonasbpa/orca-messenger-relay). O relay cuida de quem pode falar com o bot, da fila e do histórico. Este conector só traduz entre o WhatsApp e o protocolo do relay.

## Instalação

Na raiz do repositório, com o Rust instalado:

```powershell
cargo install --path apps/api
```

O comando `messaging-agent-bridge` passa a estar no PATH. Ele é o programa que o relay inicia.

## No Orca

1. No painel do Messenger Relay, abra **Custom** e escolha **Choose folder**. Selecione esta pasta (`connectors/orca`).
2. Confira o nome e o comando exibidos e marque que confia no conector.
3. Em **Pessoas**, informe o número que pode falar com o bot (com DDI e DDD, só números).
4. Pressione **Check and connect** e escaneie o QR code com o WhatsApp do número do bot.

A sessão do WhatsApp fica na pasta de estado que o relay escolhe para o conector. Ela não deve ser versionada.

## Protocolo

- Recebe `initialize`, `initialized`, `health`, `send.text` e `shutdown`.
- Envia `inbound` para cada mensagem de conversa privada de um número permitido, incluindo texto, áudio, imagem, documento e figurinha.
- Grupos e status são ignorados. Vídeo chega ao relay como não suportado.
- Anuncia só texto e pareamento por QR code. As demais capacidades do protocolo ficam desligadas.

## Aviso

A conexão usa a biblioteca não oficial `whatsapp-rust`. Use só um número secundário, como no restante do projeto.
