'use strict';
// Monta o servidor WebDAV local como letra de unidade.
// Modo principal: rclone + WinFsp (rápido, com cache, sem limite de tamanho).
// Modo reserva: cliente WebDAV nativo do Windows (net use) — limite de 50 MB por arquivo.
const { spawn, execFile, execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const IS_LINUX = process.platform === 'linux';
const DEFAULT_LINUX_MOUNT = path.join(os.homedir(), 'InfinityDisk');

function findRclone(hint) {
  if (hint && fs.existsSync(hint)) return hint;
  if (!IS_LINUX) return hint;
  for (const c of ['/usr/bin/rclone', '/usr/local/bin/rclone', path.join(os.homedir(), '.local/bin/rclone')]) {
    if (fs.existsSync(c)) return c;
  }
  try {
    const out = execFileSync('which', ['rclone'], { encoding: 'utf8' }).trim();
    if (out) return out;
  } catch {}
  return 'rclone';
}

function findFusermount() {
  for (const c of ['fusermount3', 'fusermount']) {
    try {
      const out = execFileSync('which', [c], { encoding: 'utf8' }).trim();
      if (out) return out;
    } catch {}
  }
  return null;
}

function isLinuxMount(target) {
  try {
    const norm = path.resolve(target);
    const mounts = fs.readFileSync('/proc/mounts', 'utf8');
    return mounts.split('\n').some((line) => {
      const parts = line.split(' ');
      return parts[1] && parts[1].replace(/\\040/g, ' ') === norm;
    });
  } catch {
    return false;
  }
}

function winfspInstalled() {
  if (IS_LINUX) return !!findFusermount() && fs.existsSync(findRclone());
  const candidates = [
    'C:\\Program Files (x86)\\WinFsp\\bin\\winfsp-x64.dll',
    'C:\\Program Files\\WinFsp\\bin\\winfsp-x64.dll',
  ];
  return candidates.some((p) => fs.existsSync(p));
}

// IMPORTANTE: nunca usar fs.*Sync em letras de unidade — este mesmo processo serve
// os arquivos da unidade montada e uma chamada síncrona trava tudo (deadlock).
const driveExists = (L) => {
  if (IS_LINUX) return Promise.resolve(isLinuxMount(L || DEFAULT_LINUX_MOUNT));
  return new Promise((resolve) => {
    let done = false;
    const finish = (v) => { if (!done) { done = true; clearTimeout(t); resolve(v); } };
    const t = setTimeout(() => finish(true), 3000); // sem resposta = considera ocupada
    fs.promises.access(`${L}:\\`).then(() => finish(true), (e) => finish(e.code !== 'ENOENT'));
  });
};

async function freeLetters(skip) {
  if (IS_LINUX) return [DEFAULT_LINUX_MOUNT];
  const letters = [];
  for (let c = 68; c <= 90; c++) letters.push(String.fromCharCode(c));
  const used = await Promise.all(letters.map((L) => (L === skip ? true : driveExists(L))));
  return letters.filter((L, i) => !used[i]);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/**
 * O rclone cria uma pasta de cache por montagem (o endereço muda a cada vez), e as antigas nunca eram
 * reaproveitadas: em versões anteriores isso enchia o disco C:. Apaga as pastas antigas que não têm
 * nenhum envio pendente ("Dirty"). Devolve {apagados, bytes, mantidas}.
 */
async function limparCacheAntigo(cacheDir, manter) {
  const fsp = fs.promises;
  const r = { apagados: 0, bytes: 0, mantidas: 0 };
  const meta = path.join(cacheDir, 'vfsMeta'), dados = path.join(cacheDir, 'vfs');
  let pastas = [];
  try { pastas = await fsp.readdir(dados); } catch { return r; }
  const tamanho = async (d) => { let t = 0; try { for (const e of await fsp.readdir(d, { withFileTypes: true, recursive: true })) if (e.isFile()) { try { t += (await fsp.stat(path.join(e.parentPath || e.path, e.name))).size; } catch {} } } catch {} return t; };
  const temPendente = async (d) => {
    try {
      for (const e of await fsp.readdir(d, { withFileTypes: true, recursive: true })) {
        if (!e.isFile()) continue;
        const txt = await fsp.readFile(path.join(e.parentPath || e.path, e.name), 'utf8').catch(() => '');
        if (/"Dirty":\s*true/.test(txt)) return true;
      }
    } catch {}
    return false;
  };
  for (const p of pastas) {
    if (manter && p === manter) continue;
    if (await temPendente(path.join(meta, p))) { r.mantidas++; continue; }
    r.bytes += await tamanho(path.join(dados, p));
    await fsp.rm(path.join(dados, p), { recursive: true, force: true }).catch(() => {});
    await fsp.rm(path.join(meta, p), { recursive: true, force: true }).catch(() => {});
    r.apagados++;
  }
  return r;
}

class Mounter {
  constructor({ rclonePath, cacheDir, log }) {
    this.rclonePath = rclonePath;
    this.cacheDir = cacheDir;
    this.log = log || (() => {});
    this.proc = null;
    this.mode = null;
    this.letter = null;
  }

  _emptyConf() { const p = path.join(this.cacheDir, 'rclone-vazio.conf'); if (!fs.existsSync(p)) fs.writeFileSync(p, ''); return p; }

  hasRclone() { const p = findRclone(this.rclonePath); return fs.existsSync(p); }

  async mount({ letter, port, token, label, cacheSizeGB, comCache }) {
    if (IS_LINUX) {
      const target = (letter && path.isAbsolute(String(letter))) ? path.resolve(String(letter)) : DEFAULT_LINUX_MOUNT;
      if (isLinuxMount(target)) {
        // Se for um mount FUSE órfão/morto (Transport endpoint is not connected), limpa automaticamente
        const vivo = await fs.promises.stat(target).then(() => true, (e) => e.code !== 'ENOTCONN' && e.code !== 'EIO');
        if (!vivo) {
          const fm = findFusermount();
          if (fm) {
            this.log('Mount FUSE antigo detectado em', target, '— limpando automaticamente.');
            await this._run(fm, ['-uz', target]);
            await sleep(300);
          }
        }
      }
      if (isLinuxMount(target)) throw new Error(`A pasta ${target} já está montada.`);
      const rcloneBin = findRclone(this.rclonePath);
      if (!fs.existsSync(rcloneBin)) {
        throw new Error('rclone não encontrado. Instale no Kubuntu com: sudo apt install rclone fuse3');
      }
      if (!findFusermount()) {
        throw new Error('fusermount3/fusermount não encontrado. Instale com: sudo apt install fuse3');
      }
      fs.mkdirSync(target, { recursive: true });
      return this._mountRclone({ letter: target, port, token, label, cacheSizeGB, comCache, rcloneBin });
    }
    letter = String(letter || 'T').replace(/[^A-Za-z]/g, '').toUpperCase().slice(0, 1) || 'T';
    if (await driveExists(letter)) throw new Error(`A letra ${letter}: já está em uso. Escolha outra.`);
    if (this.hasRclone() && winfspInstalled()) return this._mountRclone({ letter, port, token, label, cacheSizeGB, comCache, rcloneBin: this.rclonePath });
    if (!winfspInstalled()) this.log('WinFsp não encontrado — usando modo nativo do Windows (limite de 50 MB por arquivo).');
    return this._mountNetUse({ letter, port });
  }

  async _mountRclone({ letter, port, token, label, cacheSizeGB, comCache, rcloneBin }) {
    fs.mkdirSync(this.cacheDir, { recursive: true });
    const mountTarget = IS_LINUX ? letter : `${letter}:`;
    const args = [
      'mount', ':webdav:', mountTarget,
      `--webdav-url=http://127.0.0.1:${port}/`,
      `--webdav-bearer-token=${token}`,
      '--webdav-vendor=other',
      // Padrão: envio direto (cache desligado). A cópia vai direto para o Telegram, sem gravar
      // nada no disco local. "Com cache" (opção) guarda cópias no disco e permite editar arquivos na unidade.
      ...(comCache ? ['--vfs-cache-mode=full', `--vfs-cache-max-size=${cacheSizeGB || 10}G`, '--vfs-cache-max-age=168h', '--vfs-write-back=3s'] : ['--vfs-cache-mode=off']),
      '--vfs-read-chunk-size=16M',
      '--vfs-read-chunk-size-limit=256M',
      '--buffer-size=1M', // ícones/miniaturas leem pouco: não puxar 16 MB adiantados de cada arquivo
      '--dir-cache-time=2s',
      '--poll-interval=0',
      '--timeout=2h',
      '--contimeout=30s',
      '--low-level-retries=20',
      '--transfers=2',
      `--cache-dir=${this.cacheDir}`,
      ...(IS_LINUX ? [] : [`--volname=${label || 'InfinityDisk'}`, '-o', 'FileSystemName=InfinityDisk']),
      '--log-level=NOTICE',
      '--no-checksum',
      `--config=${this._emptyConf()}`,
    ];
    this.log('Montando com rclone em', mountTarget, comCache ? '(com cache no disco)' : '(envio direto, sem cache no disco)');
    const proc = spawn(rcloneBin || this.rclonePath, args, { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] });
    this.proc = proc;
    let lastErr = '';
    // avisos normais do modo direto (o Windows tenta reservar o tamanho do arquivo antes de copiar)
    const RUIDO = /can't change size without --vfs-cache-mode|is recommended for this remote|symlinks not supported|have no hashes in common/i;
    const onData = (d) => { for (const s of d.toString().split(/\r?\n/).map((x) => x.trim()).filter(Boolean)) { if (RUIDO.test(s)) continue; lastErr = s; this.log('[rclone]', s); } };
    proc.stdout.on('data', onData);
    proc.stderr.on('data', onData);
    let exited = false;
    proc.on('exit', (code) => { exited = true; this.log('rclone saiu com código', code); if (this.proc === proc) { this.proc = null; this.mode = null; this.letter = null; if (this.onUnexpectedExit) this.onUnexpectedExit(code); } });
    for (let i = 0; i < 60; i++) {
      if (exited) throw new Error('rclone não conseguiu montar: ' + lastErr);
      if (await driveExists(letter)) { this.mode = 'rclone'; this.letter = letter; return { mode: 'rclone', letter }; }
      await sleep(500);
    }
    this.unmount();
    throw new Error('Tempo esgotado esperando a unidade aparecer. ' + lastErr);
  }

  _run(cmd, args) {
    return new Promise((resolve) => execFile(cmd, args, { windowsHide: true }, (err, stdout, stderr) => resolve({ ok: !err, out: String(stdout) + String(stderr) })));
  }

  async _mountNetUse({ letter, port }) {
    await this._run('sc', ['start', 'WebClient']);
    const r = await this._run('net', ['use', `${letter}:`, `http://127.0.0.1:${port}/`, '/persistent:no']);
    if (!r.ok) throw new Error('Falha no modo nativo (net use): ' + r.out.trim() + '\nInstale o WinFsp (winfsp.dev) para o modo completo.');
    this.mode = 'netuse'; this.letter = letter;
    return { mode: 'netuse', letter };
  }

  async unmount() {
    const letter = this.letter;
    if (this.mode === 'netuse' && letter) await this._run('net', ['use', `${letter}:`, '/delete', '/y']);
    if (IS_LINUX && letter) {
      const fm = findFusermount();
      if (fm) {
        const r = await this._run(fm, ['-u', letter]);
        if (!r.ok) await this._run(fm, ['-uz', letter]);
      }
    }
    if (this.proc) {
      const p = this.proc;
      this.proc = null;
      try { p.kill(); } catch {}
      if (!IS_LINUX) {
        // garante que o processo saiu (o WinFsp desmonta junto)
        await this._run('taskkill', ['/PID', String(p.pid), '/T', '/F']);
      }
    }
    this.mode = null; this.letter = null;
  }
}

module.exports = { Mounter, winfspInstalled, freeLetters, driveExists, limparCacheAntigo };
