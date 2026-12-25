<p align="center">
  <img src="assets/icon.png" width="112" alt="InfinityDisk">
</p>

<h1 align="center">InfinityDisk</h1>

<p align="center">
  Use o Telegram como uma unidade de disco ilimitada no <b>Windows</b> e no <b>Linux (Kubuntu)</b>.
</p>

<p align="center">
  <a href="../../releases/latest"><b>⬇ Baixar para Windows (setup.exe) ou Linux (AppImage/.deb)</b></a>
</p>

## Interface

![Painel do InfinityDisk](docs/imagens/painel.jpg)

![Opções do InfinityDisk](docs/imagens/opcoes.jpg)

## Recursos

- **Login por QR Code ou telefone** (com suporte a verificação em duas etapas).
- **Envio direto em fluxo:** divide arquivos maiores que 2 GB automaticamente sem encher o disco local.
- **Pastas = canais privados:** cada pasta criada na raiz vira um canal privado no Telegram (e canais privados existentes viram pastas).
- **Sincronização de conversas:** importa arquivos de Mensagens Salvas, grupos e canais para uma pasta com o nome da conversa na raiz sem reenviar nada.
- **Criptografia opcional (AES-256-CTR):** cifra os arquivos no PC antes de enviar.
- **Interface compacta sem scroll:** fundo preto puro com cor de destaque personalizável em **Opções**.
- **Suporte nativo a Windows (rclone + WinFsp) e Linux/Kubuntu (rclone + FUSE3).**

## Rodar no Windows

Baixe o arquivo `x64-setup.exe` na [página de Releases](../../releases/latest). As próximas versões chegam pelo próprio app.

## Rodar no Linux (Kubuntu)

```bash
sudo apt install rclone fuse3
chmod +x InfinityDisk_*_amd64.AppImage
./InfinityDisk_*_amd64.AppImage
```

Para compilar a partir do código com sua própria chave de `my.telegram.org`:

```bash
npm ci
node build/definir-chave.js <api_id> <api_hash>
./rodar.sh
```

## Privacidade

- Sem telemetria e sem servidores intermediários: o app fala direto com a API oficial do Telegram.
- O arquivo `src/chave-api.dat` e os arquivos `.env` ficam fora do git.
- Não é afiliado ao Telegram.
