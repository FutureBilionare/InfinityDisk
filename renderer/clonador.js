const $ = id => document.getElementById('cl' + id);
const api = window.api;
let chats = [], origem, modo, ativo = false, pausado = false;
const modos = document.querySelectorAll('#clForm [data-mode]');

function registrar(texto, feitos, total) {
  const linha = document.createElement('div');
  linha.textContent = '[' + new Date().toLocaleTimeString('pt-BR') + '] ' + texto;
  const log = $('Log');
  log.append(linha);
  if (log.childElementCount > 300) log.firstChild.remove();
  log.scrollTop = log.scrollHeight;
  if (total) {
    $('Progress').max = total;
    $('Progress').value = feitos;
    $('Status').textContent = feitos + ' de ' + total + ' mensagens';
  }
}
function listar() {
  const filtro = $('Busca').value.toLowerCase().trim();
  const lista = chats.filter(c => (c.title + ' ' + (c.ref.id || '')).toLowerCase().includes(filtro));
  $('Chats').replaceChildren();
  if (!lista.length) $('Chats').textContent = 'Nenhum chat encontrado.';
  for (const c of lista) {
    const linha = document.createElement('div');
    linha.className = 'cl-row';
    const avatar = document.createElement('b');
    avatar.textContent = c.title.slice(0, 2).toUpperCase();
    const nome = document.createElement('strong');
    nome.textContent = c.title;
    const detalhe = document.createElement('small');
    detalhe.textContent = c.kind + (c.ref.id ? '  ·  ID ' + c.ref.id : '');
    nome.append(detalhe);
    const botao = document.createElement('button');
    botao.className = 'cl-action';
    botao.textContent = 'Clonar';
    botao.disabled = ativo;
    botao.onclick = () => {
      origem = c;
      $('Avatar').textContent = avatar.textContent;
      $('Source').textContent = c.title;
      $('Nome').value = c.title.slice(0, 120) + ' (Clone)';
      $('Topic').value = '';
      escolher('novo');
      $('Dialog').showModal();
    };
    linha.append(avatar, nome, botao);
    $('Chats').append(linha);
  }
}
function escolher(tipo) {
  modo = tipo;
  $('Error').textContent = '';
  for (const b of modos) b.setAttribute('aria-pressed', b.dataset.mode === tipo);
  for (const id of ['Tipo', 'Nome', 'Target', 'Topic']) {
    const ocultar = id === 'Topic' ? tipo !== 'topico' : id === 'Target' ? tipo === 'novo' : tipo !== 'novo';
    $(id).hidden = $(id).disabled = ocultar;
  }
  $('Target').replaceChildren(new Option('Escolha o destino…', ''));
  for (const c of chats) {
    if (c.key === origem.key || (tipo === 'topico' && c.kind !== 'grupo')) continue;
    $('Target').add(new Option(c.title + (c.ref.id ? ' · ' + c.ref.id : ''), c.key));
  }
}
async function carregar() {
  if ($('Refresh').disabled) return;
  $('Refresh').disabled = true;
  $('Chats').textContent = 'Buscando conversas…';
  const r = await api.chatsClone();
  $('Refresh').disabled = false;
  chats = r.ok ? r.data : [];
  listar();
  registrar(r.ok ? chats.length + ' chats carregados' : r.error);
}
function controles(rodando) {
  ativo = rodando;
  pausado = false;
  $('Pause').textContent = 'Pausar';
  $('Pause').hidden = $('Stop').hidden = !ativo;
  for (const b of $('Chats').querySelectorAll('button')) b.disabled = ativo;
}
$('Form').onsubmit = async e => {
  e.preventDefault();
  if (ativo) return;
  const lotes = ['Short', 'Medium', 'Long'].map(id => $(id).valueAsNumber);
  if (lotes[0] >= lotes[1] || lotes[1] >= lotes[2]) {
    $('Error').textContent = 'Informe três quantidades em ordem crescente.';
    return;
  }
  const novo = modo === 'novo';
  const nome = $('Nome').value.trim();
  if (novo && !nome) {
    $('Error').textContent = 'Informe o nome do destino.';
    return;
  }
  const destino = novo ? $('Tipo').value : $('Target').value;
  const topico = modo === 'topico' ? $('Topic').valueAsNumber : null;
  $('Dialog').close();
  controles(true);
  $('Progress').value = 0;
  $('Status').textContent = 'Preparando clonagem…';
  registrar(origem.title + ' → ' + (novo ? nome : $('Target').selectedOptions[0].text));
  const r = await api.clonar({ origem: origem.key, destino, nome, topico, lotes,
    minutos: $('Minutes').valueAsNumber });
  controles(false);
  $('Status').textContent = r.ok ? 'Clonagem concluída' : 'Clonagem interrompida';
  registrar(r.ok ? 'Concluída · ' + $('Progress').value + ' mensagens' : r.error);
};
$('Pause').onclick = async () => {
  const r = await api.controlarClone(pausado ? 'retomar' : 'pausar');
  if (!r.ok || !ativo) return;
  pausado = !pausado;
  $('Pause').textContent = pausado ? 'Retomar' : 'Pausar';
  registrar(pausado ? 'Pausa solicitada após a operação atual' : 'Clonagem retomada');
};
$('Stop').onclick = async () => {
  await api.controlarClone('cancelar');
  if (ativo) {
    $('Pause').hidden = true;
    registrar('Cancelamento solicitado…');
  }
};
$('Clear').onclick = () => $('Log').replaceChildren();
$('Back').onclick = () => $('Dialog').close();
$('Busca').oninput = listar;
$('Refresh').onclick = carregar;
for (const b of modos) b.onclick = () => escolher(b.dataset.mode);
document.querySelector('[data-tela="clonador"]').onclick = () => { if (!ativo) carregar(); };
api.aoClonar(registrar);
