const _ID_CMDS = {
  estado: "estado", enviarCodigo: "enviar_codigo", entrar: "entrar", senha: "senha",
  qrIniciar: "qr_iniciar", qrCancelar: "qr_cancelar", pararReconexao: "parar_reconexao",
  limparPrevias: "limpar_previas", montar: "montar", desmontar: "desmontar",
  instalarWinfsp: "instalar_winfsp", abrirUnidade: "abrir_unidade", letras: "letras",
  backup: "backup", conversas: "conversas", salvarSync: "salvar_sync",
  sincronizar: "sincronizar", buscarMudancas: "buscar_mudancas", reativarPasta: "reativar_pasta",
  listarArquivosPasta: "listar_arquivos_pasta", apagarArquivosBulk: "apagar_arquivos_bulk",
  sair: "sair", abrirDados: "abrir_dados", opcoes: "opcoes", salvarOpcoes: "salvar_opcoes",
  escolherPastaCache: "escolher_pasta_cache", cifraLigar: "cifra_ligar",
  cifraDesligar: "cifra_desligar", cifraDesbloquear: "cifra_desbloquear",
  verificarAtualizacao: "verificar_atualizacao", instalarAtualizacao: "instalar_atualizacao",
};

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

function _idLigarBotaoUpdate(bt, bar) {
  if (!bt) throw new Error("Botao de atualizacao ausente");
  if (!bar) throw new Error("Banner de atualizacao ausente");
  bt.onclick = async () => {
    bt.disabled = true;
    bt.textContent = "Baixando...";
    const r = await window.api.instalarAtualizacao();
    if (!r || !r.ok) {
      bt.disabled = false;
      bt.textContent = "Atualizar agora";
      const txt = bar.querySelector("#updTxt");
      if (txt) txt.textContent = (r && r.error) || "Falha ao atualizar";
    }
  };
}

function _idAtualizarBanner(info) {
  if (!info || typeof info !== "object") return;
  if (!info.disponivel || !info.versaoNova) return;
  let bar = document.getElementById("bannerUpdate");
  if (!bar) {
    const mainEl = document.querySelector("main");
    if (!mainEl) return;
    bar = document.createElement("div");
    bar.id = "bannerUpdate";
    bar.className = "aviso compact-aviso banner-update";
    bar.innerHTML = "<span id=\"updTxt\"></span><button class=\"prim mini\" id=\"btUpdAgora\">Atualizar agora</button>";
    mainEl.prepend(bar);
    const bt = bar.querySelector("#btUpdAgora");
    if (bt) _idLigarBotaoUpdate(bt, bar);
  }
  const txt = bar.querySelector("#updTxt");
  if (!txt) return;
  txt.textContent = info.baixando
    ? `Baixando atualizacao v${info.versaoNova}... (${info.progressoPct || 0}%)`
    : `Atualizacao disponivel: v${info.versaoNova} (atual: v${info.versaoAtual})`;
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
  api.aoErro = (fn) => listen("erro", (e) => fn(e.payload));
  api.aoAtualizar = (fn) => listen("atualizacao", (e) => fn(e.payload));
  api.aoMudarEstado = (fn) => listen("estado", (e) => {
    if (e.payload && e.payload.update) _idAtualizarBanner(e.payload.update);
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
  listen("atualizacao", (e) => _idAtualizarBanner(e.payload)).catch((err) => {
    console.warn("Ouvinte de atualizacao indisponivel:", err);
  });
}

_idInitTauriBridge();
