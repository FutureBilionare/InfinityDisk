<p align="center">
  <img src="assets/icon.png" width="112" alt="InfinityDisk">
</p>

<h1 align="center">InfinityDisk</h1>

<p align="center">
  O <b>InfinityDisk</b> transforma sua conta do Telegram em uma unidade de disco virtual no <b>Windows</b> e no <b>Linux</b>.
  Abra, salve e organize arquivos pelo gerenciador de arquivos do computador.
</p>

<p align="center">
  Desenvolvido <b>majoritariamente em Rust</b> com Tauri 2.
</p>

<p align="center">
  <a href="../../releases/latest"><b>⬇ Baixar para Windows (setup.exe) ou Linux (AppImage/.deb)</b></a>
</p>

## Como funciona

Envie uma foto pelo celular para o canal privado `InfinityDisk`. Depois da sincronização, ela aparece na pasta `InfinityDisk/Fotos` do computador. Você também pode copiar arquivos para a unidade pelo Explorador de Arquivos ou pelo Dolphin. O aplicativo cuida do envio ao Telegram.

O núcleo em **Rust** gerencia a conexão com o Telegram, a montagem da unidade, as transferências, a sincronização e a criptografia. A interface usa HTML, CSS e JavaScript.

## Interface

![Painel do InfinityDisk](docs/imagens/painel.jpg)

![Opções do InfinityDisk](docs/imagens/opcoes.jpg)

## Recursos

- **Login por QR Code ou telefone** (com suporte a verificação em duas etapas).
- **Envio direto em fluxo:** divide arquivos maiores que 2 GB automaticamente sem encher o disco local.
- **Pastas = canais privados:** cada pasta criada na raiz vira um canal privado no Telegram (e canais privados existentes viram pastas).
- **Sincronização de conversas:** importa arquivos de Mensagens Salvas, grupos e canais para uma pasta com o nome da conversa na raiz sem reenviar nada.
- **Criptografia opcional (AES-256-CTR):** cifra os arquivos no PC antes de enviar.
- **Clonador de grupos e canais** com publicação direta em ordem cronológica, suporte a álbuns e pausas configuráveis.
- **Tema personalizável** em Opções, inclusive no clonador.
- **Atualizações pelo aplicativo** com verificação automática e manual.
- **Suporte nativo a Windows (rclone + WinFsp) e Linux/Kubuntu (rclone + FUSE3).**

## Rodar no Windows

Baixe o arquivo `x64-setup.exe` na [página de Releases](../../releases/latest). As próximas versões chegam pelo próprio app.

## Rodar no Linux (Kubuntu)

```bash
sudo apt install rclone fuse3
chmod +x InfinityDisk_*_amd64.AppImage
./InfinityDisk_*_amd64.AppImage
```

## Executar a versão em Rust a partir do código

Com Rust e as dependências de desenvolvimento do Tauri 2 instaladas, defina as variáveis de ambiente `INFINITYDISK_API_ID` e `INFINITYDISK_API_HASH` com suas credenciais de [my.telegram.org](https://my.telegram.org). Na raiz do repositório, execute

```bash
cargo run --manifest-path src-tauri/Cargo.toml
```

## Privacidade

- Sem telemetria e sem servidores intermediários: o app fala direto com a API oficial do Telegram.
- O arquivo `src/chave-api.dat` e os arquivos `.env` ficam fora do git.
- Não é afiliado ao Telegram.
