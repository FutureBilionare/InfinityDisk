'use strict';
// Testa a sincronização sem Telegram: importação organizada por pastas, não duplicar,
// não apagar mensagens de outras conversas e a mesclagem do índice entre 2 computadores.
const assert = require('assert');
const os = require('os');
const path = require('path');
const fs = require('fs');
const { IndexStore } = require('../src/index-store');
const { importarConversas, mesclarIndices, categoria, nomeSeguro } = require('../src/sync');
const { DriveServer } = require('../src/webdav');

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'tdsync-'));

// mensagens falsas da conversa "Mensagens Salvas"
const msgs = [
  { id: 10, date: 1700000000, info: { name: 'foto_1.jpg', size: 1000, mime: 'image/jpeg', thumb: 'y' } },
  { id: 11, date: 1700000100, info: { name: 'App Legal.apk', size: 5000, mime: 'application/vnd.android.package-archive' } },
  { id: 12, date: 1700000200, info: { name: 'contrato.pdf', size: 300, mime: 'application/pdf' } },
  { id: 13, date: 1700000300, info: null }, // figurinha
  { id: 14, date: 1700000400, info: { name: 'contrato.pdf', size: 301, mime: 'application/pdf' } }, // mesmo nome
  { id: 15, date: 1700000500, info: { name: 'filme:parte 1?.mkv', size: 9000, mime: 'video/x-matroska' } },
];
const tg = {
  async *varrerMidia(ref, minId) { for (const m of msgs) if (m.id > minId) yield { msg: { id: m.id, date: m.date }, info: m.info }; },
};

(async () => {
  // categorias
  assert.strictEqual(categoria('a.EXE'), 'Programas');
  assert.strictEqual(categoria('x', 'video/mp4'), 'Vídeos');
  assert.strictEqual(categoria('x.rar'), 'Compactados');
  assert.strictEqual(categoria('x.qqq'), 'Outros');
  assert.strictEqual(nomeSeguro('a:b?c.'), 'a_b_c');

  const index = new IndexStore(path.join(tmp, 'i.json'));
  const chat = { key: 'self', title: 'Mensagens Salvas', kind: 'salvas', ref: { type: 'self' }, on: true };
  index.meta.sync = { chats: { self: chat } };
  const n1 = await importarConversas(tg, index, [chat]);
  assert.strictEqual(n1, 5, 'deveria importar 5 arquivos');
  const raiz = '/Telegram/Mensagens Salvas';
  assert.ok(index.get(raiz + '/Fotos/foto_1.jpg'));
  assert.ok(index.get(raiz + '/Programas/App Legal.apk'));
  assert.ok(index.get(raiz + '/Documentos/contrato.pdf'));
  assert.ok(index.get(raiz + '/Documentos/contrato (2).pdf'), 'nome repetido vira (2)');
  assert.ok(index.get(raiz + '/Vídeos/filme_parte 1_.mkv'), 'nome inválido no Windows corrigido');
  assert.strictEqual(chat.lastId, 15);
  const foto = index.get(raiz + '/Fotos/foto_1.jpg');
  assert.deepStrictEqual(foto.parts[0], { msgId: 10, size: 1000, chat: { type: 'self' }, thumb: 'y' });
  assert.strictEqual(foto.mtime, 1700000000 * 1000, 'data do arquivo = data da mensagem');
  console.log('OK: importa e organiza por pastas');

  // de novo: nada duplicado; mesmo apagando lastId (varre tudo), reconhece o que já veio
  chat.lastId = 0;
  index.move(raiz + '/Programas/App Legal.apk', '/App renomeado.apk');
  const n2 = await importarConversas(tg, index, [chat]);
  assert.strictEqual(n2, 0, 'não pode duplicar (nem o que foi movido/renomeado)');
  msgs.push({ id: 20, date: 1700001000, info: { name: 'novo.zip', size: 10, mime: 'application/zip' } });
  const n3 = await importarConversas(tg, index, [chat]);
  assert.strictEqual(n3, 1);
  assert.ok(index.get(raiz + '/Compactados/novo.zip'));
  console.log('OK: sincronização incremental sem duplicar');

  // apagar arquivo importado NÃO apaga mensagem da conversa original; do canal sim
  const apagadas = [];
  const srv = new DriveServer({ index, storage: { deleteMessages: async (ids) => apagadas.push(...ids) }, tmpDir: tmp, token: 'x', log: () => {} });
  index.putFile('/meu.txt', { size: 3, parts: [{ msgId: 999, size: 3 }] });
  await srv._deleteOrphans(index.remove(raiz + '/Fotos/foto_1.jpg'));
  await srv._deleteOrphans(index.remove('/meu.txt'));
  assert.deepStrictEqual(apagadas, [999], 'só a mensagem do canal do InfinityDisk pode ser apagada');
  console.log('OK: apagar na unidade não apaga a mensagem original');

  // mesclagem entre 2 computadores
  const mk = (nodes, meta) => ({ rev: 1, nodes: [{ path: '/', type: 'dir' }, ...nodes], meta: meta || {} });
  const f = (p, id, mtime = 1) => ({ path: p, type: 'file', size: 1, parts: [{ msgId: id, size: 1 }], mtime });
  const base = mk([f('/a.txt', 1), f('/b.txt', 2), f('/c.txt', 3), { path: '/P', type: 'dir' }]);
  const local = mk([f('/a.txt', 1), f('/c.txt', 33, 5), { path: '/P', type: 'dir' }, f('/P/local.txt', 4)]); // apagou b, mudou c
  const remoto = mk([f('/a.txt', 1), f('/b.txt', 2), f('/c.txt', 3), f('/remoto.txt', 5)], { sync: { chats: { self: { on: true, lastId: 50, at: 2 } } } }); // apagou P, criou remoto
  const { json, igualAoRemoto } = mesclarIndices(base, local, remoto);
  const paths = json.nodes.map((n) => n.path).sort();
  assert.deepStrictEqual(paths, ['/P/local.txt', '/a.txt', '/c.txt', '/remoto.txt']);
  assert.strictEqual(json.nodes.find((n) => n.path === '/c.txt').parts[0].msgId, 33, 'mudança local mantida');
  assert.strictEqual(json.meta.sync.chats.self.lastId, 50);
  assert.strictEqual(igualAoRemoto, false);
  const idx2 = new IndexStore(path.join(tmp, 'j.json'));
  idx2.fromJSON(json);
  assert.ok(idx2.get('/P/local.txt'), 'pasta recriada para o arquivo novo');
  const r2 = mesclarIndices(remoto, remoto, remoto);
  assert.strictEqual(r2.igualAoRemoto, true);
  console.log('OK: mesclagem entre computadores');

  fs.rmSync(tmp, { recursive: true, force: true });
  console.log('TUDO OK');
})().catch((e) => { console.error('FALHOU:', e); process.exit(1); });
