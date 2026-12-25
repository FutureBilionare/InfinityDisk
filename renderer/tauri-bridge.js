const _ID_CMDS = {
  chatsClone: "chats_clone", clonar: "clonar", controlarClone: "controlar_clone",
  estado: "estado", enviarCodigo: "enviar_codigo", entrar: "entrar", senha: "senha",
  qrIniciar: "qr_iniciar", qrCancelar: "qr_cancelar", pararReconexao: "parar_reconexao",
  limparPrevias: "limpar_previas", montar: "montar", desmontar: "desmontar",
  instalarWinfsp: "instalar_winfsp", abrirUnidade: "abrir_unidade", letras: "letras",
  backup: "backup", conversas: "conversas", salvarSync: "salvar_sync",
  sincronizar: "sincronizar", buscarMudancas: "buscar_mudancas", reativarPasta: "reativar_pasta",
  listarArquivosPasta: "listar_arquivos_pasta", obterMiniatura: "obter_miniatura",
  apagarArquivosBulk: "apagar_arquivos_bulk",
  sair: "sair", abrirDados: "abrir_dados", opcoes: "opcoes", salvarOpcoes: "salvar_opcoes",
  escolherPastaCache: "escolher_pasta_cache", cifraLigar: "cifra_ligar",
  cifraDesligar: "cifra_desligar", cifraDesbloquear: "cifra_desbloquear",
  verificarAtualizacao: "verificar_atualizacao", instalarAtualizacao: "instalar_atualizacao",
};

let _idUpdDispensada = null;

function _idErroMsg(erro) {
  if (typeof erro === "string" && erro.length > 0) return erro;
  if (erro && typeof erro.message === "string" && erro.message.length > 0) return erro.message;
  return String(erro || "Erro desconhecido");
}

function _idCall(invoke, cmd) {
  if (typeof invoke !== "function") throw new Error("Bridge Tauri indisponivel");
  if (typeof cmd !== "string" || cmd.length === 0) throw new Error("Comando Tauri invalido");
  return async (arg) => {
    try {
      const data = arg === undefined ? await invoke(cmd) : await invoke(cmd, { payload: arg });
      return { ok: true, data };
    } catch (e) {
      return { ok: false, error: _idErroMsg(e) };
    }
  };
}

function _idLigarBotoesUpdate(bar, info) {
  const btAgora = bar.querySelector("#btUpdAgora");
  const btDepois = bar.querySelector("#btUpdDepois");
  if (btDepois) {
    btDepois.onclick = () => {
      _idUpdDispensada = info.versaoNova || "__dispensada__";
      bar.remove();
    };
  }
  if (btAgora) {
    btAgora.onclick = async () => {
      btAgora.disabled = true;
      btAgora.textContent = info.modoAssistido ? "Abrindo..." : "Baixando...";
      const sub = bar.querySelector("#updSub");
      const r = await window.api.instalarAtualizacao();
      if (!r || !r.ok) {
        btAgora.disabled = false;
        btAgora.textContent = info.modoAssistido ? "Baixar atualização" : "Atualizar agora";
        if (sub) sub.textContent = (r && r.error) || "Falha ao atualizar";
      } else if (info.modoAssistido) {
        btAgora.disabled = false;
        btAgora.textContent = "Baixar atualização";
        if (sub) sub.textContent = "Link aberto no navegador para concluir a instalação.";
      }
    };
  }
}

function _idAtualizarBanner(info, forcar) {
  if (!info || typeof info !== "object") return;
  if (!info.disponivel || !info.versaoNova) return;
  if (!forcar && !info.baixando && _idUpdDispensada === info.versaoNova) return;
  if (forcar) _idUpdDispensada = null;

  let bar = document.getElementById("bannerUpdate");
  if (!bar) {
    const mainEl = document.querySelector("main");
    if (!mainEl) return;
    bar = document.createElement("div");
    bar.id = "bannerUpdate";
    bar.className = "banner-update";
    bar.innerHTML =
      '<div class="banner-update-top">' +
      '  <div class="banner-update-info"><b id="updTitulo"></b><small id="updSub"></small></div>' +
      '  <div class="banner-update-acoes">' +
      '    <button class="prim compact" id="btUpdAgora">Atualizar agora</button>' +
      '    <button class="sec compact" id="btUpdDepois">Depois</button>' +
      '  </div>' +
      '</div>' +
      '<div class="barra upd-barra oculto" id="updBarra"><i id="updProg"></i></div>';
    mainEl.prepend(bar);
  }
  _idLigarBotoesUpdate(bar, info);

  const tit = bar.querySelector("#updTitulo");
  const sub = bar.querySelector("#updSub");
  const btAgora = bar.querySelector("#btUpdAgora");
  const btDepois = bar.querySelector("#btUpdDepois");
  const barra = bar.querySelector("#updBarra");
  const prog = bar.querySelector("#updProg");
  const pct = Math.max(0, Math.min(100, Number(info.progressoPct) || 0));

  if (tit) tit.textContent = `Nova versão ${info.versaoNova} disponível`;
  if (info.baixando) {
    if (sub) sub.textContent = pct >= 100 ? "Instalando e reiniciando..." : `Baixando atualização v${info.versaoNova}... (${pct}%)`;
    if (btAgora) { btAgora.disabled = true; btAgora.textContent = `${pct}%`; }
    if (btDepois) btDepois.classList.add("oculto");
    if (barra) barra.classList.remove("oculto");
    if (prog) prog.style.width = `${pct}%`;
  } else {
    const detalhe = info.modoAssistido
      ? `Versão atual: v${info.versaoAtual} · Atualização assistida via GitHub Releases`
      : `Versão atual: v${info.versaoAtual} · Instalação automática com reinício`;
    if (sub) sub.textContent = detalhe;
    if (btAgora) {
      btAgora.disabled = false;
      btAgora.textContent = info.modoAssistido ? "Baixar atualização" : "Atualizar agora";
    }
    if (btDepois) btDepois.classList.remove("oculto");
    if (barra) barra.classList.add("oculto");
  }
}

function _idRegistrarEspeciais(api, invoke, listen) {
  if (!api || typeof invoke !== "function") throw new Error("Bridge invalido");
  if (typeof listen !== "function") throw new Error("Listener Tauri ausente");
  const apagarPasta = _idCall(invoke, "apagar_pasta_completo");
  const trocarCifra = _idCall(invoke, "cifra_trocar");
  api.apagarPastaCompleto = (chaveOuObj, apagarNoTelegram) => {
    if (typeof chaveOuObj === "string" && chaveOuObj.length > 0) {
      return apagarPasta({ chave: chaveOuObj, apagarNoTelegram: apagarNoTelegram !== false });
    }
    if (!chaveOuObj || typeof chaveOuObj !== "object") {
      return Promise.resolve({ ok: false, error: "Pasta invalida" });
    }
    return apagarPasta(chaveOuObj);
  };
  api.cifraTrocar = (atual, nova) => {
    if (!atual) return Promise.resolve({ ok: false, error: "Informe a senha atual" });
    if (!nova) return Promise.resolve({ ok: false, error: "Informe a nova senha" });
    return trocarCifra({ atual: String(atual), nova: String(nova) });
  };
  api.mostrarBannerAtualizacao = (info) => _idAtualizarBanner(info, true);
  api.aoClonar = (fn) => listen("clonagem", (e) => fn(...e.payload));
  api.aoErro = (fn) => listen("erro", (e) => fn(e.payload));
  api.aoAtualizar = (fn) => listen("atualizacao", (e) => fn(e.payload));
  api.aoMudarEstado = (fn) => listen("estado", (e) => {
    if (e.payload && e.payload.update) _idAtualizarBanner(e.payload.update, false);
    fn(e.payload);
  });
}

function _idInitTauriBridge() {
  if (window.api || !window.__TAURI__) return;
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  if (typeof invoke !== "function") throw new Error("invoke Tauri ausente");
  if (typeof listen !== "function") throw new Error("listen Tauri ausente");
  const api = {};
  for (const [nome, cmd] of Object.entries(_ID_CMDS)) {
    api[nome] = _idCall(invoke, cmd);
  }
  _idRegistrarEspeciais(api, invoke, listen);
  window.api = api;
  listen("atualizacao", (e) => _idAtualizarBanner(e.payload, false)).catch((err) => {
    console.warn("Ouvinte de atualizacao indisponivel:", err);
  });
}

_idInitTauriBridge();
