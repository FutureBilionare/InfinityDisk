// Interface do InfinityDisk (sem Node: só window.api via preload)
const $ = (id) => document.getElementById(id);
const api = window.api;
let estado = null;
let telaAtual = 'painel';
let aba = 'qr';
let qrPedido = false;
let conversas = null;
let convsCarregando = false;

// ---------- tema (fundo sempre preto, cor de destaque editável) ----------
const COR_KEY = 'infinitydisk-accent';
function contrastText(hex) {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex);
  if (!m) return '#ffffff';
  const n = parseInt(m[1], 16);
  const r = (n >> 16) & 255, g = (n >> 8) & 255, b = n & 255;
  return (0.299 * r + 0.587 * g + 0.114 * b) > 165 ? '#050505' : '#ffffff';
}
function aplicarCor(cor) {
  if (!/^#[0-9a-f]{6}$/i.test(cor)) return;
  const root = document.documentElement.style;
  root.setProperty('--accent', cor);
  root.setProperty('--accent-text', contrastText(cor));
  const inp = $('corAccent');
  if (inp && inp.value.toLowerCase() !== cor.toLowerCase()) inp.value = cor;
  document.querySelectorAll('.swatch').forEach((s) => s.classList.toggle('ativo', s.dataset.cor.toLowerCase() === cor.toLowerCase()));
  try { localStorage.setItem(COR_KEY, cor); } catch {}
}
try { aplicarCor(localStorage.getItem(COR_KEY) || '#ef233c'); } catch { aplicarCor('#ef233c'); }
document.querySelectorAll('.swatch').forEach((s) => s.addEventListener('click', () => aplicarCor(s.dataset.cor)));
if ($('corAccent')) $('corAccent').addEventListener('input', (e) => aplicarCor(e.target.value));

const fmt = (b) => {
  if (!b) return '0 B';
  const u = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
  const i = Math.min(Math.floor(Math.log(b) / Math.log(1024)), u.length - 1);
  return (b / 1024 ** i).toFixed(i ? 1 : 0).replace('.', ',') + ' ' + u[i];
};

function toast(msg, erro) {
  const t = $('toast');
  t.textContent = msg; t.className = 'toast' + (erro ? ' erro' : '');
  clearTimeout(toast.t); toast.t = setTimeout(() => t.classList.add('oculto'), erro ? 7000 : 3500);
}

async function chamar(botao, fn, ...args) {
  if (botao) botao.disabled = true;
  const erroEl = botao && botao.closest('.cartao') ? botao.closest('.cartao').querySelector('.erro-inline') : null;
  if (erroEl) erroEl.classList.add('oculto');
  try {
    const r = await api[fn](...args);
    if (!r.ok) { toast(r.error, true); if (erroEl) { erroEl.textContent = r.error; erroEl.classList.remove('oculto'); } return null; }
    return r.data === undefined ? true : r.data;
  } finally { if (botao) botao.disabled = false; }
}

function mostrar(id) {
  for (const s of document.querySelectorAll('.tela')) s.classList.toggle('oculto', s.id !== id);
}

function render(s) {
  estado = s;
  const logado = s.status === 'conectado' || s.status === 'montado';
  document.querySelector('nav').classList.toggle('oculto', !logado);
  $('usuario').innerHTML = s.user ? `<i class="dot"></i><div>Conectado como<b></b></div>` : '';
  if (s.user) $('usuario').querySelector('b').textContent = s.user.name || s.user.phone;

  $('semChave').classList.toggle('oculto', !!s.hasApi);
  if (!logado) {
    mostrar('telaLogin');
    const reconectando = s.status === 'reconectando';
    $('passoReconectando').classList.toggle('oculto', !reconectando);
    $('dicaReconectando').textContent = s.semRede ? 'Sem internet ou o Telegram não respondeu. Tentando de novo sozinho... (o login continua salvo)' : 'Usando o login salvo. Não precisa escanear de novo.';
    const inicio = s.status === 'desconectado' || s.status === 'aguardando-qr';
    $('abas').classList.toggle('oculto', !inicio);
    $('passoQr').classList.toggle('oculto', !(inicio && aba === 'qr'));
    $('passoTel').classList.toggle('oculto', !(inicio && aba === 'tel'));
    $('passoCod').classList.toggle('oculto', s.status !== 'aguardando-codigo');
    $('passoSenha').classList.toggle('oculto', s.status !== 'aguardando-senha');
    document.querySelectorAll('.aba').forEach((x) => x.classList.toggle('ativo', x.dataset.aba === aba));
    if (s.qr) { $('qrImg').src = s.qr.dataUrl; $('qrCarregando').classList.add('oculto'); }
    else { $('qrImg').removeAttribute('src'); $('qrCarregando').classList.remove('oculto'); }
    if (s.hasApi && aba === 'qr' && s.status === 'desconectado' && !qrPedido) { qrPedido = true; api.qrIniciar(); }
    if (s.status === 'aguardando-qr') qrPedido = true;
  } else {
    qrPedido = false;
    mostrar({ painel: 'telaPainel', opcoes: 'telaOpcoes' }[telaAtual] || 'telaPainel');
    renderSync(s.sync);
    if (!conversas && !convsCarregando) carregarConversas();
  }

  // painel da unidade (barra superior compacta)
  const m = s.mounted;
  const fmtAlvo = (v) => (v && (v.startsWith('/') || v.includes('/'))) ? v : `${v}:`;
  const modoTxt = m ? (m.mode === 'rclone' ? 'Completo' : 'Nativo') : '';
  $('disco').classList.toggle('montado', !!m);
  $('discoTitulo').textContent = 'InfinityDisk';
  $('discoPath').textContent = m ? fmtAlvo(m.letter) : (s.letter ? fmtAlvo(s.letter) : '—');
  $('discoPath').title = m ? fmtAlvo(m.letter) : '';
  $('discoSub').textContent = m ? `Montado · ${modoTxt}` : (logado ? 'Pronto para montar' : 'Desconectado');
  $('btMontar').classList.toggle('oculto', !!m);
  $('btAbrir').classList.toggle('oculto', !m);
  $('btDesmontar').classList.toggle('oculto', !m);
  $('letra').disabled = !!m;
  const sel = $('letra');
  const letras = [...new Set([...(m ? [m.letter] : []), ...s.freeLetters])].sort();
  const atual = m ? m.letter : (sel.value || s.letter);
  if (sel.dataset.l !== letras.join()) {
    sel.innerHTML = letras.map((L) => `<option value="${L}">${fmtAlvo(L)}</option>`).join('');
    sel.dataset.l = letras.join();
  }
  sel.value = letras.includes(atual) ? atual : (letras.includes(s.letter) ? s.letter : letras[letras.length - 1] || '');
  $('nArq').textContent = s.stats.files.toLocaleString('pt-BR');
  $('nPastas').textContent = s.stats.dirs.toLocaleString('pt-BR');
  $('nUso').textContent = fmt(s.stats.bytes);
  $('avisoWinfsp').classList.toggle('oculto', s.winfsp);
  if (s.channel) $('nomeCanal').textContent = s.channel.title;
  const mi = s.miniaturas;
  $('infoMiniaturas').textContent = !mi || !mi.ligado ? 'Desligado.' : !s.mounted ? 'Começa quando a unidade estiver montada.'
    : mi.total ? `${mi.feitos.toLocaleString('pt-BR')} de ${mi.total.toLocaleString('pt-BR')} prontos${mi.rodando ? ' — preparando...' : mi.feitos >= mi.total ? ' ✓' : ''}` : (mi.ativo ? 'Começando...' : '');
  $('infoPrevias').textContent = s.previas ? `Em uso: ${fmt(s.previas.bytes)} de ${fmt(s.previas.limite)} (${s.previas.arquivos.toLocaleString('pt-BR')} prévias)` : (s.cachePreviasMB === 0 ? 'Desligado: nada é guardado no disco.' : '');
  $('infoPastaCache').textContent = s.pastaCache || '';
  renderCifra(s.cifra);

  const at = $('atividade');
  if (!s.activity.length) at.innerHTML = '<p class="vazio">Nenhuma transferência ativa</p><div class="barra idle"><i></i></div>';
  else {
    at.innerHTML = '';
    for (const a of s.activity) {
      const pct = a.total ? Math.min(100, (a.done / a.total) * 100) : 0;
      const el = document.createElement('div');
      el.className = 'item';
      el.innerHTML = `<span class="tipo"></span><span class="nome"></span><span></span><div class="barra"><i style="width:${pct.toFixed(1)}%"></i></div>`;
      el.children[0].textContent = a.type;
      el.children[1].textContent = a.name;
      el.children[2].textContent = a.total ? `${fmt(a.done)} / ${fmt(a.total)}` : fmt(a.done);
      at.appendChild(el);
    }
  }
  const log = $('log');
  const fim = log.scrollTop + log.clientHeight >= log.scrollHeight - 10;
  log.textContent = s.log.join('\n');
  if (fim) log.scrollTop = log.scrollHeight;
}

// ---------- navegação ----------
document.querySelectorAll('.nav').forEach((b) => b.addEventListener('click', async () => {
  document.querySelectorAll('.nav').forEach((x) => x.classList.toggle('ativo', x === b));
  telaAtual = b.dataset.tela;
  if (telaAtual === 'opcoes') carregarOpcoes();
  if (telaAtual === 'painel' && !conversas && !convsCarregando) carregarConversas();
  if (estado) render(estado);
}));

function normalizaTelefone(p) {
  let s = String(p || '').trim();
  const temMais = s.startsWith('+') || s.startsWith('00');
  let d = s.replace(/[^0-9]/g, '');
  if (s.startsWith('00')) d = d.slice(2);
  if (!temMais) { d = d.replace(/^0+/, ''); if (d.length === 10 || d.length === 11) d = '55' + d; }
  if (d.startsWith('55')) {
    d = '55' + d.slice(2).replace(/^0+/, '');
    const resto = d.slice(2);
    if (resto.length !== 10 && resto.length !== 11) return null;
  }
  if (d.length < 8) return null;
  return '+' + d;
}

const previa = () => { const v = $('tel').value.trim(); const n = normalizaTelefone(v); $('telPrevia').textContent = v ? (n ? 'O código vai para: ' + n : 'Número incompleto: digite DDD + número.') : ''; };
$('tel').addEventListener('input', previa);
document.querySelectorAll('.aba').forEach((b) => b.addEventListener('click', () => {
  aba = b.dataset.aba;
  document.querySelectorAll('.aba').forEach((x) => x.classList.toggle('ativo', x === b));
  if (aba === 'tel') { api.qrCancelar(); setTimeout(() => $('tel').focus(), 50); }
  else qrPedido = false;
  if (estado) render(estado);
}));
api.aoErro((m) => { toast(m, true); qrPedido = aba === 'qr'; setTimeout(() => { qrPedido = false; if (estado) render(estado); }, 5000); });
$('btCodigo').onclick = async () => {
  const r = await chamar($('btCodigo'), 'enviarCodigo', $('tel').value);
  if (r) { $('dicaCod').textContent = r.viaApp ? 'O código chegou no app do Telegram (conversa "Telegram").' : 'O código foi enviado por SMS.'; setTimeout(() => $('cod').focus(), 50); }
};
$('btVoltarTel').onclick = () => { aba = 'tel'; render({ ...estado, status: 'desconectado' }); };
$('btEntrar').onclick = async () => {
  const r = await chamar($('btEntrar'), 'entrar', $('cod').value);
  if (r && !r.needPassword) toast('Conectado! Montando a unidade...');
  if (r && r.needPassword) setTimeout(() => $('senha').focus(), 50);
};
$('btSenha').onclick = async () => {
  const r = await chamar($('btSenha'), 'senha', $('senha').value);
  $('senha').value = '';
  if (r) toast('Conectado! Montando a unidade...');
};
for (const [inp, bt] of [['tel', 'btCodigo'], ['cod', 'btEntrar'], ['senha', 'btSenha']]) {
  $(inp).addEventListener('keydown', (e) => { if (e.key === 'Enter') $(bt).click(); });
}

$('btMontar').onclick = async () => {
  toast('Montando a unidade...');
  if (await chamar($('btMontar'), 'montar', $('letra').value)) toast('Unidade montada!');
};
$('btAbrir').onclick = () => api.abrirUnidade();
$('btOutraConta').onclick = () => { qrPedido = false; api.pararReconexao(); };
$('btWinfsp').onclick = async () => { toast('Instalando o WinFsp... confirme a permissão do Windows.'); if (await chamar($('btWinfsp'), 'instalarWinfsp')) toast('WinFsp instalado!'); };
$('btDesmontar').onclick = () => chamar($('btDesmontar'), 'desmontar');
$('letra').addEventListener('focus', () => api.letras());

// ---------- opções ----------
let pastaCacheEscolhida;
const modoEscolhido = () => (document.querySelector('input[name=modoEnvio]:checked') || {}).value || 'direto';
const atualizaModo = () => {
  const modo = modoEscolhido();
  $('lblCache').classList.toggle('oculto', modo !== 'cache');
  $('rcDireto').classList.toggle('ativo', modo === 'direto');
  $('rcCache').classList.toggle('ativo', modo === 'cache');
};
document.querySelectorAll('input[name=modoEnvio]').forEach((r) => r.addEventListener('change', atualizaModo));
async function carregarOpcoes() {
  const o = await chamar(null, 'opcoes');
  if (!o) return;
  $('optAutoMount').checked = o.autoMount;
  $('optAutoStart').checked = o.autoStart;
  $('optCache').value = o.cacheSizeGB;
  $('optMiniaturas').checked = o.miniaturas;
  document.querySelectorAll('input[name=modoEnvio]').forEach((r) => { r.checked = r.value === o.modoEnvio; });
  const sel = $('optPrevias');
  if (![...sel.options].some((x) => Number(x.value) === o.cachePreviasMB)) sel.add(new Option(`${o.cachePreviasMB} MB`, String(o.cachePreviasMB)));
  sel.value = String(o.cachePreviasMB);
  pastaCacheEscolhida = undefined;
  $('infoPastaCache').textContent = o.pastaCache;
  atualizaModo();
}
$('btPastaCache').onclick = async () => {
  const p = await chamar($('btPastaCache'), 'escolherPastaCache');
  if (p) { pastaCacheEscolhida = p; $('infoPastaCache').textContent = p + '  (clique em Salvar)'; }
};
$('btPastaPadrao').onclick = () => { pastaCacheEscolhida = ''; $('infoPastaCache').textContent = 'Pasta padrão (clique em Salvar)'; };
$('btSalvarOpc').onclick = async () => {
  const o = { autoMount: $('optAutoMount').checked, autoStart: $('optAutoStart').checked, cacheSizeGB: Number($('optCache').value), miniaturas: $('optMiniaturas').checked, modoEnvio: modoEscolhido(), cachePreviasMB: Number($('optPrevias').value) };
  if (pastaCacheEscolhida !== undefined) o.pastaCache = pastaCacheEscolhida;
  const r = await chamar($('btSalvarOpc'), 'salvarOpcoes', o);
  if (!r) return;
  pastaCacheEscolhida = undefined;
  toast(r.remontar === 'feito' ? 'Opções salvas. A unidade foi remontada com o novo modo.' : r.remontar === 'depois' ? 'Opções salvas. O novo modo vale quando os envios terminarem.' : 'Opções salvas.');
  carregarOpcoes();
};

// ---------- criptografia opcional ----------
function renderCifra(c) {
  if (!c) return;
  $('cifraNova').classList.toggle('oculto', c.existe);
  $('cifraDesbloq').classList.toggle('oculto', !c.precisaSenha);
  $('cifraAtiva').classList.toggle('oculto', !(c.existe && c.desbloqueada));
  if (document.activeElement !== $('optCifrar')) $('optCifrar').checked = c.ligado;
  $('cifraStatus').textContent = !c.existe ? 'Desligada.'
    : c.precisaSenha ? 'Esta conta tem arquivos cifrados. Digite a senha para abri-los neste computador.'
    : c.ligado ? 'Ligada: os próximos arquivos enviados vão cifrados.' : 'Desligada para os próximos envios (os arquivos já cifrados continuam abrindo).';
}
const limpaSenhas = () => ['cifraSenha1', 'cifraSenha2', 'cifraSenhaDesbloq', 'cifraAtual', 'cifraNova1', 'cifraNova2'].forEach((id) => { $(id).value = ''; });
$('btCifraLigar').onclick = async () => {
  if ($('cifraSenha1').value.length < 6) return toast('A senha precisa ter pelo menos 6 caracteres.', true);
  if ($('cifraSenha1').value !== $('cifraSenha2').value) return toast('As duas senhas não são iguais.', true);
  if (!confirm('Anote essa senha em um lugar seguro. Se esquecer, ninguém consegue abrir os arquivos cifrados. Ligar a criptografia?')) return;
  if (await chamar($('btCifraLigar'), 'cifraLigar', $('cifraSenha1').value)) { limpaSenhas(); toast('Criptografia ligada.'); }
};
$('btCifraDesbloq').onclick = async () => {
  if (await chamar($('btCifraDesbloq'), 'cifraDesbloquear', $('cifraSenhaDesbloq').value)) { limpaSenhas(); toast('Senha aceita: os arquivos cifrados já abrem aqui.'); }
};
$('optCifrar').onchange = async () => {
  const r = await chamar(null, $('optCifrar').checked ? 'cifraLigar' : 'cifraDesligar', '');
  if (r) toast($('optCifrar').checked ? 'Os próximos arquivos vão cifrados.' : 'Criptografia desligada para os próximos envios.');
};
$('btCifraTrocar').onclick = async () => {
  if ($('cifraNova1').value !== $('cifraNova2').value) return toast('As duas senhas novas não são iguais.', true);
  if (await chamar($('btCifraTrocar'), 'cifraTrocar', $('cifraAtual').value, $('cifraNova1').value)) { limpaSenhas(); toast('Senha trocada.'); }
};
$('btBackup').onclick = async () => { if (await chamar($('btBackup'), 'backup')) toast('Índice salvo no canal.'); };
$('btDados').onclick = () => api.abrirDados();
$('btLimparPrevias').onclick = async () => { if (await chamar($('btLimparPrevias'), 'limparPrevias')) toast('Cache de carregamento limpo.'); };
$('btSair').onclick = async () => {
  if (!confirm('Sair da conta? A unidade será desmontada. Os arquivos continuam no canal do Telegram.')) return;
  await chamar($('btSair'), 'sair');
};

// ---------- sincronização ----------
const quando = (t) => (t ? new Date(t).toLocaleString('pt-BR', { dateStyle: 'short', timeStyle: 'short' }) : '');
function rotuloAuto(sy) {
  if (!sy.auto) return 'Auto · off';
  if (sy.modo === 'horario') return `Auto · ${sy.horario}`;
  const m = Number(sy.intervaloMin) || 15;
  return m >= 60 && m % 60 === 0 ? `Auto · ${m / 60} h` : `Auto · ${m} min`;
}
function renderSync(sy) {
  if (!sy) return;
  const st = $('syncStatus');
  if (sy.rodando) {
    const p = sy.progresso;
    st.textContent = p ? `"${p.conversa}" · ${p.vistos} vist., ${p.novos} novos` : 'Sincronizando...';
  } else if (sy.ultimo) st.textContent = `Último: ${quando(sy.ultimo)}`;
  else st.textContent = sy.marcadas ? 'Pronto para sincronizar' : 'Sem sincronização';
  $('syncBarra').classList.toggle('oculto', !sy.rodando);
  $('btSincronizar').disabled = !!sy.rodando;
  if (document.activeElement !== $('optSyncAuto')) $('optSyncAuto').checked = sy.auto;
  $('lblSyncAuto').textContent = rotuloAuto(sy);
  if (!agendaMexida) {
    $('syncModo').value = sy.modo;
    const si = $('syncIntervalo');
    if (![...si.options].some((x) => Number(x.value) === sy.intervaloMin)) si.add(new Option(`${sy.intervaloMin} min`, String(sy.intervaloMin)));
    si.value = String(sy.intervaloMin);
    $('syncHorario').value = sy.horario;
    atualizaAgenda();
  }
  const prox = sy.auto && sy.marcadas && sy.proxima ? `Próxima: ${quando(Math.max(sy.proxima, Date.now()))}` : '';
  $('syncProxima').textContent = prox;
  $('syncProxima').classList.toggle('oculto', !prox);
  desenharPastas(sy.pastas || []);
}

let pastasAssin = '';
const pastasAbertas = new Set();
const pastasConfirm = new Set();
const pastaArqsCache = new Map();
const pastaSel = new Map();
const FOLDER_SVG = '<svg class="pasta-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/></svg>';

function selSet(chave) {
  if (typeof chave !== 'string' || !chave) throw new Error('Chave de pasta ausente');
  let s = pastaSel.get(chave);
  if (!s) {
    s = new Set();
    pastaSel.set(chave, s);
  }
  return s;
}

async function recarregarArquivosPasta(chave) {
  if (typeof chave !== 'string' || !chave) return;
  if (!api.listarArquivosPasta) return;
  const r = await chamar(null, 'listarArquivosPasta', chave);
  if (!Array.isArray(r)) return;
  pastaArqsCache.set(chave, r);
  const validos = new Set(r.map((a) => a.path));
  const sel = selSet(chave);
  for (const p of [...sel]) {
    if (!validos.has(p)) sel.delete(p);
  }
  pastasAssin = '';
  if (estado && estado.sync) desenharPastas(estado.sync.pastas || []);
}

function criarBarraBulk(chave, arqs, sel) {
  if (!chave || !Array.isArray(arqs)) throw new Error('Dados da pasta invalidos');
  if (!(sel instanceof Set)) throw new Error('Selecao invalida');
  const bar = document.createElement('div');
  bar.className = 'pasta-bulk-bar';
  const lbl = document.createElement('label');
  lbl.className = 'pasta-sel-all';
  const chkAll = document.createElement('input');
  chkAll.type = 'checkbox';
  chkAll.checked = arqs.length > 0 && sel.size === arqs.length;
  chkAll.onchange = () => {
    if (!arqs.length) return;
    sel.clear();
    if (chkAll.checked) arqs.forEach((a) => sel.add(a.path));
    pastasAssin = '';
    if (estado && estado.sync) desenharPastas(estado.sync.pastas || []);
  };
  lbl.append(chkAll, document.createTextNode(sel.size > 0 ? `${sel.size} selecionado(s)` : 'Selecionar todos'));
  const btBulk = document.createElement('button');
  btBulk.className = 'perigo mini';
  btBulk.textContent = sel.size > 0 ? `Apagar selecionados (${sel.size})` : 'Apagar selecionados';
  btBulk.disabled = sel.size === 0;
  btBulk.onclick = async () => {
    const lista = [...sel];
    if (lista.length === 0) return;
    if (!confirm(`Apagar ${lista.length} arquivo(s) selecionado(s) do disco e do Telegram?`)) return;
    const res = await chamar(btBulk, 'apagarArquivosBulk', lista);
    if (!res) return;
    sel.clear();
    toast(`${res.removidos} arquivo(s) apagado(s).`);
    await recarregarArquivosPasta(chave);
  };
  bar.append(lbl, btBulk);
  return bar;
}

function criarListaArquivosPasta(chave) {
  if (typeof chave !== 'string' || !chave) throw new Error('Chave ausente');
  const box = document.createElement('div');
  box.className = 'pasta-arqs';
  const arqs = pastaArqsCache.get(chave);
  if (!arqs) {
    box.innerHTML = '<p class="vazio">Carregando arquivos...</p>';
    return box;
  }
  if (arqs.length === 0) {
    box.innerHTML = '<p class="vazio">Nenhum arquivo nesta pasta.</p>';
    return box;
  }
  const sel = selSet(chave);
  box.appendChild(criarBarraBulk(chave, arqs, sel));
  const maxItens = Math.min(arqs.length, 300);
  for (let i = 0; i < maxItens; i += 1) {
    const a = arqs[i];
    if (!a || !a.path) continue;
    const item = document.createElement('label');
    item.className = 'pasta-arq-item';
    const chk = document.createElement('input');
    chk.type = 'checkbox';
    chk.checked = sel.has(a.path);
    chk.onchange = () => {
      if (!a.path) return;
      if (chk.checked) sel.add(a.path);
      else sel.delete(a.path);
      pastasAssin = '';
      if (estado && estado.sync) desenharPastas(estado.sync.pastas || []);
    };
    const nm = document.createElement('span');
    nm.className = 't';
    nm.textContent = a.relPath || a.nome;
    nm.title = a.path;
    const sz = document.createElement('span');
    sz.className = 'tag';
    sz.textContent = fmt(a.size);
    item.append(chk, nm, sz);
    box.appendChild(item);
  }
  return box;
}

function criarBarraConfirmarPasta(p, nome) {
  if (!p || !p.chave) throw new Error('Pasta invalida para confirmacao');
  if (!nome) throw new Error('Nome da pasta ausente');
  const bar = document.createElement('div');
  bar.className = 'pasta-confirm';
  const btDisco = document.createElement('button');
  btDisco.className = 'sec mini';
  btDisco.textContent = 'Só do disco';
  btDisco.onclick = async () => {
    if (!p.chave) return;
    const ok = await chamar(btDisco, 'apagarPastaCompleto', { chave: p.chave, apagarNoTelegram: false });
    if (!ok) return;
    pastasConfirm.delete(p.chave);
    pastasAbertas.delete(p.chave);
    toast(`Pasta "${nome}" removida do disco (canal preservado).`);
  };
  const btTudo = document.createElement('button');
  btTudo.className = 'perigo mini';
  btTudo.textContent = 'Apagar 100% (+ Telegram)';
  btTudo.onclick = async () => {
    if (!p.chave) return;
    const msg = `Apagar 100% a pasta "${nome}"?\n\nIsso remove a pasta do computador E apaga o canal privado "${p.title}" com todos os arquivos no Telegram. Essa ação não pode ser desfeita.`;
    if (!confirm(msg)) return;
    const ok = await chamar(btTudo, 'apagarPastaCompleto', { chave: p.chave, apagarNoTelegram: true });
    if (!ok) return;
    pastasConfirm.delete(p.chave);
    pastasAbertas.delete(p.chave);
    pastaArqsCache.delete(p.chave);
    toast(`Pasta "${nome}" e canal apagados 100%.`);
  };
  const btCanc = document.createElement('button');
  btCanc.className = 'sec mini';
  btCanc.textContent = 'Cancelar';
  btCanc.onclick = () => {
    if (!pastasConfirm.has(p.chave)) return;
    pastasConfirm.delete(p.chave);
    pastasAssin = '';
    if (estado && estado.sync) desenharPastas(estado.sync.pastas || []);
  };
  bar.append(btDisco, btTudo, btCanc);
  return bar;
}

function criarLinhaPasta(p) {
  if (!p || !p.chave || !p.path) throw new Error('Item de pasta invalido');
  const wrap = document.createElement('div');
  wrap.className = 'pasta-wrap';
  const row = document.createElement('div');
  row.className = 'conv pasta-row';
  const nome = p.path.slice(1);
  const aberta = pastasAbertas.has(p.chave);
  if (!p.off && !p.apagado && api.listarArquivosPasta) {
    const btExp = document.createElement('button');
    btExp.className = 'pasta-toggle';
    btExp.textContent = aberta ? '▾' : '▸';
    btExp.title = aberta ? 'Recolher arquivos' : 'Expandir arquivos';
    btExp.onclick = async () => {
      if (!p.chave) return;
      if (pastasAbertas.has(p.chave)) pastasAbertas.delete(p.chave);
      else {
        pastasAbertas.add(p.chave);
        await recarregarArquivosPasta(p.chave);
      }
      pastasAssin = '';
      if (estado && estado.sync) desenharPastas(estado.sync.pastas || []);
    };
    row.appendChild(btExp);
  }
  row.insertAdjacentHTML('beforeend', `${FOLDER_SVG}<span class="t"></span><span class="tag"></span><i class="pasta-dot"></i>`);
  row.querySelector('.t').textContent = nome;
  row.querySelector('.t').title = p.title && p.title !== nome ? `Canal "${p.title}"` : nome;
  row.querySelector('.tag').textContent = p.apagado ? 'apagado' : p.off ? 'fora' : `${p.arquivos.toLocaleString('pt-BR')} arq.`;
  if (p.off || p.apagado) row.querySelector('.pasta-dot').classList.add('off');
  if (p.off && !p.apagado) {
    const btRest = document.createElement('button');
    btRest.className = 'sec mini';
    btRest.textContent = 'Restaurar';
    btRest.onclick = async () => {
      if (!p.chave) return;
      if (await chamar(btRest, 'reativarPasta', p.chave)) toast('Pasta restaurada.');
    };
    row.appendChild(btRest);
  }
  if (api.apagarPastaCompleto) {
    const btDel = document.createElement('button');
    btDel.className = 'perigo mini';
    btDel.textContent = 'Apagar';
    btDel.title = 'Apagar pasta (só do disco ou 100% com o canal no Telegram)';
    btDel.onclick = () => {
      if (!p.chave) return;
      if (pastasConfirm.has(p.chave)) pastasConfirm.delete(p.chave);
      else pastasConfirm.add(p.chave);
      pastasAssin = '';
      if (estado && estado.sync) desenharPastas(estado.sync.pastas || []);
    };
    row.appendChild(btDel);
  }
  wrap.appendChild(row);
  if (pastasConfirm.has(p.chave)) wrap.appendChild(criarBarraConfirmarPasta(p, nome));
  if (aberta && !p.off && !p.apagado) wrap.appendChild(criarListaArquivosPasta(p.chave));
  return wrap;
}

function podarEstadoPastas(lista) {
  if (!Array.isArray(lista)) return;
  const ativas = new Set(lista.map((p) => p.chave));
  for (const k of [...pastaSel.keys()]) if (!ativas.has(k)) pastaSel.delete(k);
  for (const k of [...pastaArqsCache.keys()]) if (!ativas.has(k)) pastaArqsCache.delete(k);
}

function desenharPastas(lista) {
  if (!Array.isArray(lista)) return;
  podarEstadoPastas(lista);
  const estadoUi = JSON.stringify([lista, [...pastasAbertas], [...pastasConfirm]]);
  if (estadoUi === pastasAssin) return;
  pastasAssin = estadoUi;
  const el = $('listaPastas');
  if (!el) return;
  if (!lista.length) { el.innerHTML = '<p class="vazio">Nenhuma pasta ainda.</p>'; return; }
  el.innerHTML = '';
  for (const p of lista) el.appendChild(criarLinhaPasta(p));
}

const rotulo = { salvas: 'Mensagens Salvas', canal: 'Canal', grupo: 'Grupo' };
function atualizarContagem() {
  const n = (conversas || []).filter((c) => c.on).length;
  $('syncContagem').textContent = `${n} ${n === 1 ? 'conversa marcada' : 'conversas marcadas'}`;
}
function desenharConversas() {
  const lista = $('listaConv');
  const f = $('filtroConv').value.trim().toLowerCase();
  lista.innerHTML = '';
  const items = (conversas || []).filter((c) => !f || c.title.toLowerCase().includes(f));
  if (!items.length) { lista.innerHTML = '<p class="vazio">Nenhuma conversa encontrada.</p>'; atualizarContagem(); return; }
  for (const c of items) {
    const el = document.createElement('label');
    el.className = 'conv';
    el.innerHTML = '<input type="checkbox"><span class="t"></span><span class="tag"></span>';
    el.querySelector('input').checked = c.on;
    el.querySelector('input').onchange = (e) => { c.on = e.target.checked; atualizarContagem(); };
    el.querySelector('.t').textContent = c.title;
    el.querySelector('.tag').textContent = [rotulo[c.kind], c.kind !== 'salvas' && c.criador ? 'seu' : '', c.jaSincronizada ? 'ok' : ''].filter(Boolean).join(' · ');
    lista.appendChild(el);
  }
  atualizarContagem();
}
async function carregarConversas() {
  if (convsCarregando) return;
  convsCarregando = true;
  $('listaConv').innerHTML = '<p class="vazio">Carregando conversas...</p>';
  try {
    const r = await chamar(null, 'conversas');
    if (!r) { $('listaConv').innerHTML = '<p class="vazio">Não consegui carregar as conversas.</p>'; return; }
    conversas = r;
    desenharConversas();
  } finally { convsCarregando = false; }
}
const escolha = () => (conversas || []).map(({ key, title, kind, ref, on }) => ({ key, title, kind, ref, on }));
$('filtroConv').addEventListener('input', () => conversas && desenharConversas());
$('btMarcarMeus').onclick = () => { if (!conversas) return; conversas.forEach((c) => { c.on = c.kind === 'salvas' || c.criador; }); desenharConversas(); };
$('btDesmarcar').onclick = () => { if (!conversas) return; conversas.forEach((c) => { c.on = false; }); desenharConversas(); };
$('btSalvarConv').onclick = async () => { if (conversas && await chamar($('btSalvarConv'), 'salvarSync', { conversas: escolha() })) toast('Escolha salva.'); };
$('optSyncAuto').onchange = () => chamar(null, 'salvarSync', { conversas: [], auto: $('optSyncAuto').checked });
let agendaMexida = false;
function atualizaAgenda() {
  $('syncIntervalo').classList.toggle('oculto', $('syncModo').value !== 'intervalo');
  $('syncHorario').classList.toggle('oculto', $('syncModo').value !== 'horario');
}
for (const id of ['syncModo', 'syncIntervalo', 'syncHorario']) $(id).addEventListener('input', () => { agendaMexida = true; atualizaAgenda(); });
$('btSalvarAgenda').onclick = async () => {
  const r = await chamar($('btSalvarAgenda'), 'salvarSync', { conversas: [], auto: $('optSyncAuto').checked, modo: $('syncModo').value, intervaloMin: Number($('syncIntervalo').value), horario: $('syncHorario').value });
  if (r) { agendaMexida = false; toast($('syncModo').value === 'horario' ? `Agenda salva: todo dia às ${$('syncHorario').value}.` : 'Agenda salva.'); }
};
$('btSincronizar').onclick = async () => {
  if (conversas && !(await chamar($('btSincronizar'), 'salvarSync', { conversas: escolha() }))) return;
  if (conversas && !conversas.some((c) => c.on)) return toast('Marque pelo menos uma conversa.', true);
  if (await chamar($('btSincronizar'), 'sincronizar')) toast('Sincronizando...');
};
$('btBuscar').onclick = async () => {
  const r = await chamar($('btBuscar'), 'buscarMudancas');
  if (r !== null) toast(r === true ? 'Mudanças aplicadas.' : 'Já está tudo igual.');
};

api.aoMudarEstado(render);
chamar(null, 'estado').then((s) => s && render(s));
