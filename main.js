'use strict';
const { app, BrowserWindow, ipcMain, Tray, Menu, shell, safeStorage, nativeImage, dialog } = require('electron');
const os = require('os');
const path = require('path');
const fs = require('fs');
const crypto = require('crypto');
const { Engine } = require('./src/engine');
const { spawn } = require('child_process');
const { winfspInstalled } = require('./src/mount');


if (!app.requestSingleInstanceLock()) { app.quit(); process.exit(0); }

// Versão portátil: guarda tudo ao lado do .exe
const portableDir = process.env.PORTABLE_EXECUTABLE_DIR;
const dataDir = portableDir ? path.join(portableDir, 'InfinityDisk-dados') : path.join(app.getPath('userData'), 'dados');
fs.mkdirSync(dataDir, { recursive: true });
const configFile = path.join(dataDir, 'config.json');
const isLinux = process.platform === 'linux';
const rclonePath = isLinux ? 'rclone' : (app.isPackaged ? path.join(process.resourcesPath, 'vendor', 'rclone.exe') : path.join(__dirname, 'vendor', 'rclone.exe'));
const iconPath = path.join(__dirname, 'assets', isLinux ? 'icon.png' : 'icon.ico');
if (isLinux && typeof app.setDesktopName === 'function') app.setDesktopName('infinitydisk.desktop');
const winfspMsi = app.isPackaged ? path.join(process.resourcesPath, 'vendor', 'winfsp.msi') : path.join(__dirname, 'vendor', 'winfsp.msi');

// ---------- Config com segredos cifrados (safeStorage / DPAPI do Windows) ----------
// Login salvo à prova de falhas:
//  - segredos cifrados pelo Windows (DPAPI, só este usuário deste PC abre);
//  - se o DPAPI não estiver disponível, cifra com uma chave local (AES-256-GCM) em vez de texto puro;
//  - se a decifragem falhar uma vez, o valor original é mantido no arquivo (o login não se perde);
//  - cópia de segurança (config.json.bak) usada se o config.json corromper (ex.: queda de energia).
const SECRET_KEYS = ['apiHash', 'session', 'chaveCifra'];
const naoLidos = {}; // segredos que não consegui decifrar: preservados como estavam
// Registro em arquivo (dados\registro.log) — ajuda a entender problemas sem precisar de console.
const arqRegistro = path.join(dataDir, 'registro.log');
function registrar(line) {
  try {
    const st = fs.statSync(arqRegistro);
    if (st.size > 1024 * 1024) fs.renameSync(arqRegistro, arqRegistro + '.1');
  } catch {}
  try { fs.appendFileSync(arqRegistro, line + '\r\n'); } catch {}
}

function chaveLocal() {
  const p = path.join(dataDir, 'chave-local.bin');
  try { const k = fs.readFileSync(p); if (k.length === 32) return k; } catch {}
  const k = crypto.randomBytes(32);
  fs.writeFileSync(p, k);
  return k;
}
function cifrarSegredo(v) {
  if (safeStorage.isEncryptionAvailable()) return safeStorage.encryptString(v).toString('base64');
  const iv = crypto.randomBytes(12), c = crypto.createCipheriv('aes-256-gcm', chaveLocal(), iv);
  const d = Buffer.concat([c.update(v, 'utf8'), c.final()]);
  return 'l1:' + Buffer.concat([iv, c.getAuthTag(), d]).toString('base64');
}
function decifrarSegredo(enc) {
  if (enc.startsWith('l1:')) {
    const b = Buffer.from(enc.slice(3), 'base64');
    const d = crypto.createDecipheriv('aes-256-gcm', chaveLocal(), b.subarray(0, 12));
    d.setAuthTag(b.subarray(12, 28));
    return Buffer.concat([d.update(b.subarray(28)), d.final()]).toString('utf8');
  }
  return safeStorage.decryptString(Buffer.from(enc, 'base64'));
}

function lerArquivoConfig() {
  for (const f of [configFile, configFile + '.bak']) {
    try { const j = JSON.parse(fs.readFileSync(f, 'utf8')); if (f !== configFile) registrar('config.json ilegível: usando a cópia de segurança'); return j; }
    catch (e) { if (e.code !== 'ENOENT') registrar(`${path.basename(f)} ilegível: ${e.message}`); }
  }
  return {};
}

function loadConfig() {
  const raw = lerArquivoConfig();
  const cfg = { ...raw };
  registrar(`--- Iniciando v${app.getVersion()} (${app.isPackaged ? 'instalado' : 'dev'}) dados=${dataDir} cifra=${safeStorage.isEncryptionAvailable()}`);
  for (const k of SECRET_KEYS) {
    if (raw[k + 'Enc']) {
      try { cfg[k] = decifrarSegredo(raw[k + 'Enc']); registrar(`${k}: lido (${cfg[k].length})`); }
      catch (e) { cfg[k] = ''; naoLidos[k] = raw[k + 'Enc']; registrar(`${k}: NÃO consegui decifrar (mantido no arquivo): ${e.message}`); }
      delete cfg[k + 'Enc'];
    } else if (raw[k]) registrar(`${k}: em texto (será cifrado)`);
  }
  return cfg;
}
function saveConfig(cfg) {
  const out = { ...cfg };
  for (const k of SECRET_KEYS) {
    if (out[k]) { out[k + 'Enc'] = cifrarSegredo(out[k]); delete naoLidos[k]; }
    else if (naoLidos[k]) out[k + 'Enc'] = naoLidos[k]; // não apaga o que não consegui ler
    delete out[k];
  }
  const txt = JSON.stringify(out, null, 2);
  const tmp = configFile + '.tmp';
  fs.writeFileSync(tmp, txt);
  fs.renameSync(tmp, configFile);
  try { fs.writeFileSync(configFile + '.bak', txt); } catch {}
}

let win = null;
let tray = null;
let engine = null;
let quitting = false;
let config = {};

function send(ch, data) { if (win && !win.isDestroyed()) win.webContents.send(ch, data); }

function createWindow() {
  win = new BrowserWindow({
    width: 1040, height: 700, minWidth: 760, minHeight: 540,
    backgroundColor: '#070b12',
    title: 'InfinityDisk',
    icon: iconPath,
    autoHideMenuBar: true,
    show: !process.argv.includes('--oculto'),
    webPreferences: { preload: path.join(__dirname, 'preload.js'), contextIsolation: true, nodeIntegration: false, sandbox: true },
  });
  win.loadFile(path.join(__dirname, 'renderer', 'index.html'));
  win.webContents.setWindowOpenHandler(({ url }) => { if (/^https:\/\//.test(url)) shell.openExternal(url); return { action: 'deny' }; });
  win.webContents.on('will-navigate', (e) => e.preventDefault());
  if (process.env.INFINITYDISK_SHOT && !app.isPackaged) { // teste: salva print da janela e fecha
    win.webContents.on('did-finish-load', () => setTimeout(async () => {
      fs.writeFileSync(process.env.INFINITYDISK_SHOT, (await win.webContents.capturePage()).toPNG());
      quitting = true; app.exit(0);
    }, 2500));
  }
  win.on('close', (e) => {
    if (quitting) return;
    e.preventDefault();
    win.hide();
    if (!config.trayHintShown && tray && !isLinux && typeof tray.displayBalloon === 'function') {
      tray.displayBalloon({ title: 'InfinityDisk', content: 'Continua rodando aqui na bandeja. A unidade segue montada.', iconType: 'info' });
      config.trayHintShown = true; saveConfig(config);
    }
  });
}

function updateTray(state) {
  if (!tray) return;
  const m = state && state.mounted;
  const fmtAlvo = (v) => (isLinux ? v : `${v}:`);
  const pathAlvo = (v) => (isLinux ? v : `${v}:\\`);
  tray.setToolTip(m ? `InfinityDisk — ${fmtAlvo(m.letter)} montado` : 'InfinityDisk');
  tray.setContextMenu(Menu.buildFromTemplate([
    { label: 'Abrir InfinityDisk', click: () => { win.show(); win.focus(); } },
    m ? { label: `Abrir unidade ${fmtAlvo(m.letter)}`, click: () => shell.openPath(pathAlvo(m.letter)) } : { label: 'Montar unidade', enabled: state && state.status === 'conectado', click: () => doMount() },
    m ? { label: 'Desmontar', click: () => engine.unmount() } : { type: 'separator' },
    { type: 'separator' },
    { label: 'Sair', click: () => quitApp() },
  ]));
}

// ---------- WinFsp (vem junto no app): sem ele a unidade fica limitada a arquivos de 50 MB ----------
let instalandoWinfsp = null;
let ultimoErroWinfsp = null;
function isWindowsAdmin() {
  return new Promise((resolve) => {
    const cmd = '$id = [Security.Principal.WindowsIdentity]::GetCurrent(); $pr = New-Object Security.Principal.WindowsPrincipal($id); if ($pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { exit 0 } exit 1';
    const p = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', cmd], { windowsHide: true });
    p.on('error', () => resolve(false));
    p.on('exit', (code) => resolve(code === 0));
  });
}
function ensureWindowsInstallerDirs() {
  if (isLinux) return;
  const dirs = [
    path.join(process.env.SystemRoot || 'C:\\Windows', 'SystemTemp'),
    path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'config', 'systemprofile', 'AppData', 'Local', 'Temp'),
    path.join(process.env.SystemRoot || 'C:\\Windows', 'Installer'),
  ];
  for (const d of dirs) {
    try { fs.mkdirSync(d, { recursive: true }); } catch {}
  }
}
function runMsi(msiPath, logPath, elevated) {
  return new Promise((resolve) => {
    const msiexec = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'msiexec.exe');
    const args = ['/i', msiPath, '/passive', '/norestart', '/l*v', logPath];
    if (elevated) {
      // Já está como Administrador (inclui conta Administrator nativa): roda direto sem -Verb RunAs
      const p = spawn(msiexec, args, { windowsHide: false });
      p.on('error', () => resolve(-1));
      p.on('exit', (code) => resolve(code == null ? -1 : code));
      return;
    }
    const esc = (v) => String(v).replace(/'/g, "''");
    const mk = `'C:\\Windows\\SystemTemp','C:\\Windows\\System32\\config\\systemprofile\\AppData\\Local\\Temp','C:\\Windows\\Installer' | ForEach-Object { if (-not (Test-Path $_)) { New-Item -ItemType Directory -Force -Path $_ | Out-Null } }; `;
    const cmd = `try { ${mk}$p = Start-Process -FilePath '${esc(msiexec)}' -ArgumentList @('/i', '"${esc(msiPath)}"', '/passive', '/norestart', '/l*v', '"${esc(logPath)}"') -Verb RunAs -Wait -PassThru; exit $p.ExitCode } catch { if ($_.Exception.NativeErrorCode) { exit $_.Exception.NativeErrorCode } exit 1223 }`;
    const p = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-Command', cmd], { windowsHide: true });
    p.on('error', () => resolve(-1));
    p.on('exit', (code) => resolve(code == null ? -1 : code));
  });
}
function lerDetalheLogMsi(logPath) {
  try {
    const raw = fs.readFileSync(logPath);
    const txt = raw.length >= 2 && raw[0] === 0xff && raw[1] === 0xfe ? raw.toString('utf16le') : raw.toString('utf8');
    const lines = txt.split(/\r?\n/);
    const hits = lines.filter((l) => /MSI \(s\).*Error |Product:.*-- Installation failed|Return value 3|erro /i.test(l));
    return hits.slice(-2).map((l) => l.trim().slice(0, 180)).join(' | ');
  } catch { return ''; }
}
function runWingetWinfsp() {
  return new Promise((resolve) => {
    const p = spawn('winget.exe', ['install', '--id', 'WinFsp.WinFsp', '-e', '--accept-package-agreements', '--accept-source-agreements'], { windowsHide: false });
    p.on('error', () => resolve(-1));
    p.on('exit', (code) => resolve(code == null ? -1 : code));
  });
}
function instalarWinfsp() {
  if (isLinux) return Promise.resolve(true);
  if (winfspInstalled()) return Promise.resolve(true);
  if (instalandoWinfsp) return instalandoWinfsp;
  ultimoErroWinfsp = null;
  engine.log('Instalando o WinFsp (componente da unidade)...');
  instalandoWinfsp = (async () => {
    let code = -1;
    let detalhe = '';
    const tmpMsi = path.join(os.tmpdir(), 'infinitydisk-winfsp.msi');
    const logPath = path.join(os.tmpdir(), 'infinitydisk-winfsp.log');
    if (fs.existsSync(winfspMsi)) {
      let alvoMsi = winfspMsi;
      try { fs.copyFileSync(winfspMsi, tmpMsi); alvoMsi = tmpMsi; } catch {}
      ensureWindowsInstallerDirs();
      const elevated = await isWindowsAdmin();
      engine.log(elevated ? 'Executando msiexec direto (já é Administrador).' : 'Solicitando permissão de Administrador (UAC) para o WinFsp...');
      code = await runMsi(alvoMsi, logPath, elevated);
      if (winfspInstalled()) return { ok: true, code, detalhe };
      // Se não estava elevado e deu 1603/1625/1925, não precisa repetir; coleta detalhe real do log
      detalhe = lerDetalheLogMsi(logPath);
      if (detalhe) engine.log('Detalhe WinFsp:', detalhe);
    } else {
      engine.log('Instalador WinFsp local não encontrado; tentando via winget...');
    }
    if (code !== 1223 && !winfspInstalled()) {
      const wgCode = await runWingetWinfsp();
      if (winfspInstalled()) return { ok: true, code: wgCode, detalhe };
      if (code === -1) code = wgCode;
    }
    return { ok: winfspInstalled(), code, detalhe };
  })().then(({ ok, code, detalhe }) => {
    if (!ok) {
      if (code === 1223) {
        ultimoErroWinfsp = 'Permissão negada ou cancelada pelo Windows (1223). Clique em "Instalar WinFsp" e depois em "Sim".';
      } else {
        ultimoErroWinfsp = `O WinFsp não foi instalado (código ${code}).${detalhe ? ' ' + detalhe : ''} Instale manualmente pelo site winfsp.dev se persistir.`;
      }
    }
    engine.log(ok ? 'WinFsp instalado: unidade sem limite de tamanho.' : `${ultimoErroWinfsp} A unidade vai funcionar no modo limitado.`);
    instalandoWinfsp = null;
    engine._emit();
    return ok;
  });
  return instalandoWinfsp;
}

async function doMount(letter) {
  if (engine.mounter.letter) return engine.state();
  // primeira montagem sem WinFsp: instala sozinho (uma vez; depois só pelo botão)
  if (!winfspInstalled() && !config.winfspPerguntado) {
    config.winfspPerguntado = true; saveConfig(config);
    await instalarWinfsp();
  }
  try { return await engine.mount(letter); }
  catch (e) { engine.log('Erro ao montar:', e.message); throw e; }
}

async function quitApp() {
  const busy = engine && engine.server && [...engine.server.active.values()].some((a) => a.type === 'enviando' || a.type === 'recebendo');
  if (busy) {
    const r = await dialog.showMessageBox(win, { type: 'warning', buttons: ['Esperar', 'Sair mesmo assim'], defaultId: 0, cancelId: 0, title: 'Envio em andamento', message: 'Há arquivos sendo enviados ao Telegram agora. Se sair, essas cópias são interrompidas e o Windows avisa que não terminaram: é só copiar de novo depois.' });
    if (r.response === 0) return;
  }
  quitting = true;
  try { await engine.shutdown(); } catch {}
  app.quit();
}

app.whenReady().then(async () => {
  app.setAppUserModelId('app.infinitydisk');
  config = loadConfig();
  engine = new Engine({
    dataDir, rclonePath, config,
    saveConfig: (c) => { config = c; saveConfig(c); },
    log: (line) => { console.log(line); registrar(line); },
    onState: (s) => { send('estado', s); updateTray(s); },
  });
  // depois de qualquer login (QR, telefone ou reconexão) monta a unidade sozinho
  engine.onLoggedIn = () => { if (config.autoMount !== false) doMount().then(() => engine.refreshLetters()).catch(() => {}); };
  createWindow();
  tray = new Tray(nativeImage.createFromPath(iconPath));
  tray.on('click', () => { win.show(); win.focus(); });
  updateTray(engine.state());
  engine.refreshLetters();

  // reconecta sozinho e monta se estava configurado
  try {
    await engine.resume();
  } catch (e) { engine.log('Não reconectou:', e.message); }
  engine.refreshLetters();
});

app.on('second-instance', () => { if (win) { win.show(); win.focus(); } });
app.on('before-quit', (e) => { if (!quitting) { e.preventDefault(); quitApp(); } });

// ---------- IPC (só invoke; o renderer não tem Node) ----------
const wrap = (fn) => async (_e, ...args) => {
  try { return { ok: true, data: await fn(...args) }; }
  catch (e) { const m = traduz(e); if (engine) engine.log('Erro:', m); return { ok: false, error: m }; }
};
function traduz(e) {
  const m = e.errorMessage || e.message || String(e);
  const map = {
    PHONE_NUMBER_INVALID: 'Número de telefone inválido. Digite com DDD, ex.: +55 00 00000-0000',
    PHONE_CODE_INVALID: 'Código incorreto.',
    PHONE_CODE_EXPIRED: 'Código expirou. Peça outro.',
    PASSWORD_HASH_INVALID: 'Senha de verificação em duas etapas incorreta.',
    API_ID_INVALID: 'Esta cópia do InfinityDisk está com a chave do app inválida. Baixe a versão mais nova.',
    FLOOD_WAIT: 'Muitas tentativas. Aguarde alguns minutos.',
    PHONE_NUMBER_BANNED: 'Esse número está banido pelo Telegram.',
  };
  for (const k of Object.keys(map)) if (m.includes(k)) return map[k];
  return m;
}

ipcMain.handle('estado', wrap(async () => engine.state()));
ipcMain.handle('enviarCodigo', wrap((phone) => engine.sendCode(phone)));
ipcMain.handle('entrar', wrap((code) => engine.signIn(code)));
ipcMain.handle('senha', wrap((pw) => engine.checkPassword(pw)));
ipcMain.handle('qrIniciar', wrap(() => { engine.startQr().catch((e) => send('erro', traduz(e))); return true; }));
ipcMain.handle('qrCancelar', wrap(() => engine.cancelQr()));
ipcMain.handle('pararReconexao', wrap(() => engine.pararReconexao()));
ipcMain.handle('limparPrevias', wrap(() => engine.limparPrevias()));
ipcMain.handle('montar', wrap((letter) => doMount(letter)));
ipcMain.handle('desmontar', wrap(() => engine.unmount()));
ipcMain.handle('instalarWinfsp', wrap(async () => {
  const ok = await instalarWinfsp();
  if (!ok) throw new Error(ultimoErroWinfsp || 'O WinFsp não foi instalado. Tente de novo e clique em "Sim" quando o Windows pedir permissão.');
  // estava no modo limitado: remonta no modo completo
  if (engine.mounter.letter && engine.mounter.mode !== 'rclone') { const L = engine.mounter.letter; await engine.unmount(); await doMount(L); }
  return true;
}));
ipcMain.handle('abrirUnidade', wrap(() => { if (engine.mounter.letter) shell.openPath(isLinux ? engine.mounter.letter : `${engine.mounter.letter}:\\`); }));
ipcMain.handle('letras', wrap(() => engine.refreshLetters()));
ipcMain.handle('backup', wrap(() => engine.backupNow()));
ipcMain.handle('conversas', wrap(() => engine.listarConversas()));
ipcMain.handle('salvarSync', wrap((o) => engine.salvarSync(o)));
ipcMain.handle('sincronizar', wrap(() => { engine.sincronizar().catch((e) => send('erro', traduz(e))); return true; }));
ipcMain.handle('buscarMudancas', wrap(() => engine.buscarMudancas()));
ipcMain.handle('reativarPasta', wrap((k) => engine.reativarPasta(k)));
ipcMain.handle('sair', wrap(async () => { await engine.logout(); }));
ipcMain.handle('abrirDados', wrap(() => shell.openPath(dataDir)));
ipcMain.handle('opcoes', wrap(() => ({
  autoMount: config.autoMount !== false,
  autoStart: app.getLoginItemSettings().openAtLogin,
  cacheSizeGB: config.cacheSizeGB || 10,
  miniaturas: config.miniaturas !== false,
  modoEnvio: config.modoEnvio === 'cache' ? 'cache' : 'direto',
  cachePreviasMB: engine._limitePrevias(),
  pastaCache: engine._pastaCache(),
  pastaCachePadrao: !config.pastaCache,
  portable: !!portableDir,
})));
ipcMain.handle('salvarOpcoes', wrap(async (o) => {
  if ('autoMount' in o) config.autoMount = !!o.autoMount;
  if ('cacheSizeGB' in o) engine.setCacheSize(o.cacheSizeGB);
  if ('miniaturas' in o) engine.setMiniaturas(o.miniaturas);
  if ('autoStart' in o) app.setLoginItemSettings({ openAtLogin: !!o.autoStart, path: process.env.PORTABLE_EXECUTABLE_FILE || process.execPath, args: ['--oculto'] });
  saveConfig(config);
  const remontar = engine.setOpcoesCache({ modoEnvio: o.modoEnvio, cachePreviasMB: o.cachePreviasMB, pastaCache: o.pastaCache });
  if (remontar) {
    const ocupado = engine.server && [...engine.server.active.values()].some((a) => a.type === 'enviando');
    if (ocupado) return { remontar: 'depois' };
    const L = engine.mounter.letter;
    await engine.unmount();
    await doMount(L);
    return { remontar: 'feito' };
  }
  return true;
}));
ipcMain.handle('escolherPastaCache', wrap(async () => {
  const r = await dialog.showOpenDialog(win, { title: 'Pasta do cache do InfinityDisk', properties: ['openDirectory', 'createDirectory'], defaultPath: engine._pastaCache() });
  if (r.canceled || !r.filePaths[0]) return null;
  const p = r.filePaths[0];
  if (engine.mounter.letter && (isLinux ? p.startsWith(engine.mounter.letter) : p.toUpperCase().startsWith(engine.mounter.letter + ':'))) throw new Error('O cache não pode ficar dentro da própria unidade do InfinityDisk.');
  return path.join(p, 'InfinityDisk-cache');
}));
ipcMain.handle('cifraLigar', wrap((senha) => engine.ligarCifra(senha)));
ipcMain.handle('cifraDesligar', wrap(() => engine.desligarCifra()));
ipcMain.handle('cifraDesbloquear', wrap((senha) => engine.desbloquearCifra(senha)));
ipcMain.handle('cifraTrocar', wrap((atual, nova) => engine.trocarSenhaCifra(atual, nova)));
