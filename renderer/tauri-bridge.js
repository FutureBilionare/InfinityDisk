(() => {
  if (window.api || !window.__TAURI__) return;
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const call = (cmd) => (arg) => arg === undefined ? invoke(cmd) : invoke(cmd, { payload: arg });

  window.api = {
    estado: call("estado"),
    enviarCodigo: call("enviar_codigo"),
    entrar: call("entrar"),
    senha: call("senha"),
    qrIniciar: call("qr_iniciar"),
    qrCancelar: call("qr_cancelar"),
    pararReconexao: call("parar_reconexao"),
    limparPrevias: call("limpar_previas"),
    aoErro: (fn) => listen("erro", (e) => fn(e.payload)),
    montar: call("montar"),
    desmontar: call("desmontar"),
    instalarWinfsp: call("instalar_winfsp"),
    abrirUnidade: call("abrir_unidade"),
    letras: call("letras"),
    backup: call("backup"),
    conversas: call("conversas"),
    salvarSync: call("salvar_sync"),
    sincronizar: call("sincronizar"),
    buscarMudancas: call("buscar_mudancas"),
    reativarPasta: call("reativar_pasta"),
    sair: call("sair"),
    abrirDados: call("abrir_dados"),
    opcoes: call("opcoes"),
    salvarOpcoes: call("salvar_opcoes"),
    escolherPastaCache: call("escolher_pasta_cache"),
    cifraLigar: call("cifra_ligar"),
    cifraDesligar: call("cifra_desligar"),
    cifraDesbloquear: call("cifra_desbloquear"),
    cifraTrocar: call("cifra_trocar"),
    aoMudarEstado: (fn) => listen("estado", (e) => fn(e.payload)),
  };
})();
