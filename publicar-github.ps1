# Publica o InfinityDisk no GitHub: código + README e, na página de Releases, o instalador e a versão
# portátil com NOMES FIXOS (InfinityDisk-Instalador.exe / InfinityDisk-Portatil.exe). Assim o link
#   https://github.com/<conta>/infinitydisk/releases/latest/download/InfinityDisk-Instalador.exe
# sempre aponta para a versão mais nova.
# Uso: rode build.bat antes e depois:  .\publicar-github.ps1
param([string]$Repo = "infinitydisk")
$ErrorActionPreference = "Continue"   # o gh escreve avisos no stderr; o PowerShell 5.1 trataria como erro
Set-Location $PSScriptRoot

$Versao = (Get-Content package.json -Raw -Encoding UTF8 | ConvertFrom-Json).version
$inst = "dist\InfinityDisk-$Versao-instalador.exe"
$port = "dist\InfinityDisk-$Versao-portatil.exe"
if (-not (Test-Path $inst) -or -not (Test-Path $port)) { "Faltam os .exe da versão $Versao em dist\ (rode build.bat)"; exit 1 }

# segurança: a chave do app e os dados de login nunca vão para o repositório
$proibidos = git ls-files 2>$null | Select-String -Pattern 'chave-api\.dat$|InfinityDisk-dados|config\.json$|registro\.log$'
if ($proibidos) { "PARADO: arquivo sensível no git: $proibidos"; exit 1 }

gh auth status | Out-Null
$login = gh api user --jq .login
$id = gh api user --jq .id
"Conta: $login  |  versão $Versao"

if (-not (Test-Path ".git")) { git init -b main | Out-Null }
git config user.email "$id+$login@users.noreply.github.com"   # e-mail privado do GitHub
git add -A
$proibidos = git diff --cached --name-only | Select-String -Pattern 'chave-api\.dat$|InfinityDisk-dados|config\.json$|registro\.log$'
if ($proibidos) { "PARADO: arquivo sensível no commit: $proibidos"; exit 1 }
git diff --cached --quiet
if ($LASTEXITCODE -ne 0) { git commit -q -m "InfinityDisk $Versao" -m "Envio direto sem cache no disco C:, limpeza do cache antigo, criptografia opcional dos arquivos, agenda de sincronização, tamanho e pasta do cache escolhíveis, login salvo mais robusto e aviso de versão beta." }

$desc = "Transforme o Telegram em um HD ilimitado no Windows: unidade no Explorador, login por QR Code, pastas que viram canais privados, sincronização e vários PCs."
$existe = gh repo view "$login/$Repo" --json name 2>$null
if (-not $existe) {
    gh repo create "$login/$Repo" --public --source . --remote origin --description $desc
} elseif (-not (git remote 2>$null | Select-String origin)) {
    git remote add origin "https://github.com/$login/$Repo.git"
}
git push -u origin main

gh repo edit "$login/$Repo" --add-topic telegram --add-topic windows --add-topic cloud-storage --add-topic virtual-drive --add-topic electron --add-topic rclone --add-topic winfsp --add-topic backup --add-topic pt-br

# cópias com nome fixo para a Release
$tmp = Join-Path $env:TEMP "infinitydisk-release"
New-Item -ItemType Directory -Force $tmp | Out-Null
$a1 = Join-Path $tmp "InfinityDisk-Instalador.exe"; $a2 = Join-Path $tmp "InfinityDisk-Portatil.exe"
Copy-Item $inst $a1 -Force
Copy-Item $port $a2 -Force

$notas = @"
## InfinityDisk $Versao (beta)

> [!WARNING]
> **Versão beta: teste com arquivos que você pode perder.** O InfinityDisk ainda está em fase de testes e pode ter erros que ninguém encontrou ainda. **Só coloque nele o que você teria coragem de perder:** nada de fotos de família, documentos pessoais ou o único backup de alguma coisa. Guarde o que é importante em outro lugar também.

Transforme o Telegram em um **HD ilimitado** no Windows: uma letra de unidade no Explorador de Arquivos, com tudo guardado em um canal privado da sua própria conta.

**Downloads:**
- **InfinityDisk-Instalador.exe:** instala com atalho, inicia com o Windows e já instala o WinFsp.
- **InfinityDisk-Portatil.exe:** roda sem instalar; guarda os dados na pasta InfinityDisk-dados ao lado do .exe.

Windows 10 e 11 (64 bits). Login por **QR Code** ou telefone, e o login fica salvo.

**Destaques:** unidade no Explorador sem limite de tamanho (arquivos grandes divididos em partes), sincronização de Mensagens Salvas, grupos e canais organizada por tipo, pastas que viram canais privados (e canais criados no celular viram pastas), vários computadores com a mesma unidade, ícones e miniaturas pré-carregados em segundo plano.

**Novidades da ${Versao}:**
- **Envio direto (sem encher o disco C:):** ao copiar para a unidade, o arquivo vai direto para o Telegram, sem cópia temporária nem cache no disco. A cópia anda no ritmo real do envio (pode demorar mais). Quem preferir a cópia rápida pode escolher **Opções › Com cache no disco**, com tamanho e pasta do cache (até em outro disco).
- **Limpeza automática:** as versões anteriores deixavam pastas de cache antigas esquecidas no disco (em um dos testes, mais de 40 GB). Agora elas são apagadas sozinhas ao montar a unidade (menos as que têm envio pendente).
- **Criptografia opcional:** em Opções, cada arquivo é cifrado no seu PC (AES-256) antes de ir para o Telegram. Lá fica só um arquivo embaralhado com nome aleatório: ninguém abre, nem o próprio Telegram. Só abre pelo InfinityDisk, com a sua conta e a sua senha. Vem desligada.
- **Agenda de sincronização:** a cada 5 minutos até 1 vez por dia, ou todo dia no horário que você escolher.
- **Cache de carregamento com tamanho escolhível** (de desligado a 10 GB).
- **Login salvo ainda mais resistente:** cópia de segurança da configuração e o login não se perde se o Windows falhar ao abri-lo uma vez.
- Correções: o pré-carregador de miniaturas não repete mais um arquivo travado; substituir um arquivo enquanto ele é lido não quebra a leitura; registro de cada envio com tamanho e tempo.

Se o Windows mostrar "O Windows protegeu o computador", clique em **Mais informações › Executar assim mesmo** (o programa não tem assinatura digital paga).

"@
$tag = "v$Versao"
gh release view $tag --repo "$login/$Repo" 2>$null | Out-Null
if ($LASTEXITCODE -eq 0) { gh release upload $tag $a1 $a2 --repo "$login/$Repo" --clobber; $nf = Join-Path $tmp "notas.md"; [IO.File]::WriteAllText($nf, $notas, (New-Object Text.UTF8Encoding $false)); gh release edit $tag --repo "$login/$Repo" --notes-file $nf }
else { $nf = Join-Path $tmp "notas.md"; [IO.File]::WriteAllText($nf, $notas, (New-Object Text.UTF8Encoding $false)); gh release create $tag $a1 $a2 --repo "$login/$Repo" --title "InfinityDisk $Versao (beta)" --notes-file $nf --latest }
Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue

"PRONTO: https://github.com/$login/$Repo"
"RELEASE: https://github.com/$login/$Repo/releases/tag/$tag"
"LINK1: https://github.com/$login/$Repo/releases/latest/download/InfinityDisk-Instalador.exe"
"LINK2: https://github.com/$login/$Repo/releases/latest/download/InfinityDisk-Portatil.exe"
