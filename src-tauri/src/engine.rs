//! Motor principal do `InfinityDisk` em Rust: coordena `TelegramStorage`, `IndexStore`,
//! `DriveServer` (`WebDAV`), `Mounter` (`rclone`/`WinFsp`), `sync`, `pastas`, `cifra` e `updater`.

use crate::cifra::{self, Cofre};
use crate::config::{
    autostart_ativo, carregar_config, configurar_autostart, ler_chave_api, registrar_log,
    salvar_config, CaminhosApp, CanalConfig, ConfigApp,
};
use crate::index_store::{base_of, ChatRef, EstatisticasIndice, IndexStore, IndiceJson, Parte};
use crate::mount::{
    free_letters, instalar_winfsp, limpar_cache_antigo, mount_padrao_linux, winfsp_installed,
    ModoMontagem, Mounter, OpcoesMontagem,
};
use crate::pastas::{self, ArquivoPasta, ResultadoApagarBulk, ResumoPasta};
use crate::sync::{self, ChatSyncConfig, ProgressoSync};
use crate::telegram::{
    ConversaTg, InfoPrevias, ResultadoQr, StorageBackend, TelegramStorage, UsuarioTg,
};
use crate::updater::{self, InfoAtualizacao};
use crate::webdav::{AtividadeTransferencia, DriveContext, DriveServer, EventoDrive};
use chrono::{Local, TimeZone};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex as AsyncMutex, Notify};

const MAX_LOG_LINES: usize = 300;
const LOG_VISIVEIS: usize = 80;
const MIN_BYTES_ATIVIDADE_DOWNLOAD: u64 = 8 * 1024 * 1024;
const MAX_TENTATIVAS_RECONEXAO: usize = 10_000;

/// Estado explicito da maquina de estados da aplicacao (P10 R8).
#[derive(Debug, Clone)]
pub enum StatusApp {
    Reconectando { sem_rede: bool },
    Desconectado,
    AguardandoQr { data_url: String, expires: u64 },
    AguardandoCodigo,
    AguardandoSenha,
    Conectado,
    Montado,
}

impl StatusApp {
    #[must_use]
    pub const fn rotulo(&self) -> &'static str {
        match self {
            Self::Reconectando { .. } => "reconectando",
            Self::Desconectado => "desconectado",
            Self::AguardandoQr { .. } => "aguardando-qr",
            Self::AguardandoCodigo => "aguardando-codigo",
            Self::AguardandoSenha => "aguardando-senha",
            Self::Conectado => "conectado",
            Self::Montado => "montado",
        }
    }
}

/// Estado do cofre de criptografia neste PC.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstadoCofreLocal {
    pub desbloqueada: bool,
    pub precisa_senha: bool,
}

/// Resumo de criptografia exibido na tela Opcoes.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CifraInfo {
    pub ligado: bool,
    pub existe: bool,
    #[serde(flatten)]
    pub local: EstadoCofreLocal,
}

/// Resumo de sincronizacao enviado ao renderer.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncInfo {
    pub rodando: bool,
    pub progresso: Option<ProgressoSync>,
    pub ultimo: Option<u64>,
    pub marcadas: usize,
    pub auto: bool,
    pub ultima_busca: Option<u64>,
    pub modo: String,
    pub intervalo_min: u32,
    pub horario: String,
    pub proxima: Option<u64>,
    pub pastas: Vec<ResumoPasta>,
}

/// Resumo de montagem ativa.
#[derive(Debug, Clone, Serialize)]
pub struct MountedInfo {
    pub letter: String,
    pub mode: String,
}

/// QR Code atual para exibicao no login.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrInfo {
    pub data_url: String,
    pub expires: u64,
}

/// Informacoes de miniaturas (compatibilidade com `renderer/app.js`).
#[derive(Debug, Clone, Serialize)]
pub struct MiniaturasInfo {
    pub ligado: bool,
    pub ativo: bool,
    pub rodando: bool,
    pub feitos: usize,
    pub total: usize,
}

/// Titulo do canal principal para o renderer.
#[derive(Debug, Clone, Serialize)]
pub struct ChannelInfo {
    pub title: String,
}

/// Capacidades do sistema operacional para montagem local.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct FlagsSistema {
    pub winfsp: bool,
    pub rclone: bool,
}

/// Estado completo serializado para `renderer/app.js` (`window.api.estado` e evento `estado`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstadoRenderer {
    pub status: String,
    pub sem_rede: bool,
    pub user: Option<UsuarioTg>,
    pub has_api: bool,
    pub phone: String,
    pub qr: Option<QrInfo>,
    pub channel: Option<ChannelInfo>,
    pub mounted: Option<MountedInfo>,
    pub letter: String,
    #[serde(rename = "cacheSizeGB")]
    pub cache_size_gb: u32,
    pub modo_envio: String,
    pub pasta_cache: String,
    #[serde(rename = "cachePreviasMB")]
    pub cache_previas_mb: u32,
    pub cifra: CifraInfo,
    pub free_letters: Vec<String>,
    #[serde(flatten)]
    pub sistema: FlagsSistema,
    pub stats: EstatisticasIndice,
    pub activity: Vec<AtividadeTransferencia>,
    pub log: Vec<String>,
    pub data_dir: String,
    pub sync: SyncInfo,
    pub previas: Option<InfoPrevias>,
    pub miniaturas: MiniaturasInfo,
    pub update: InfoAtualizacao,
    pub modo_backend: String,
}

/// Flags de inicializacao automatica.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlagsInicioOpcoes {
    pub auto_mount: bool,
    pub auto_start: bool,
    pub miniaturas: bool,
}

/// Payload do comando `opcoes`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpcoesRenderer {
    #[serde(flatten)]
    pub inicio: FlagsInicioOpcoes,
    #[serde(rename = "cacheSizeGB")]
    pub cache_size_gb: u32,
    pub modo_envio: String,
    #[serde(rename = "cachePreviasMB")]
    pub cache_previas_mb: u32,
    pub pasta_cache: String,
    pub pasta_cache_padrao: bool,
    pub portable: bool,
}

/// Payload do comando `salvar_opcoes`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SalvarOpcoesPayload {
    pub auto_mount: Option<bool>,
    pub auto_start: Option<bool>,
    #[serde(rename = "cacheSizeGB")]
    pub cache_size_gb: Option<u32>,
    pub miniaturas: Option<bool>,
    pub modo_envio: Option<String>,
    #[serde(rename = "cachePreviasMB")]
    pub cache_previas_mb: Option<u32>,
    pub pasta_cache: Option<String>,
}

/// Item de conversa enviado pelo comando `salvar_sync`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversaEscolha {
    pub key: String,
    pub title: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub chat_ref: ChatRef,
    pub on: bool,
}

/// Payload do comando `salvar_sync`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SalvarSyncPayload {
    #[serde(default)]
    pub conversas: Vec<ConversaEscolha>,
    pub auto: Option<bool>,
    pub modo: Option<String>,
    pub intervalo_min: Option<u32>,
    pub horario: Option<String>,
}

struct EngineRuntime {
    config: ConfigApp,
    status: StatusApp,
    usuario: Option<UsuarioTg>,
    phone: String,
    free_letters: Vec<String>,
    logs: VecDeque<String>,
    tg: Option<Arc<TelegramStorage>>,
    storage: Option<StorageBackend>,
    server: Option<DriveServer>,
    token_webdav: String,
    mounter: Mounter,
    qr_cancel: Option<(Arc<AtomicBool>, Arc<Notify>)>,
    sync_rodando: bool,
    sync_progresso: Option<ProgressoSync>,
    ultima_busca: Option<u64>,
    ultima_auto: Option<u64>,
    inicio_timers: Option<u64>,
    pendentes_pastas: HashSet<String>,
    indice_sujo: bool,
    atualizacao: InfoAtualizacao,
    app_handle: Option<AppHandle>,
}

/// Orquestrador completo do `InfinityDisk` (compartilhado via `Arc` pelo runtime Tauri).
pub struct Engine {
    pub caminhos: CaminhosApp,
    pub indice: Arc<AsyncMutex<IndexStore>>,
    pub cifrar_envios: Arc<AtomicBool>,
    pub sync_cancel: Arc<AtomicBool>,
    login_lock: AsyncMutex<()>,
    op_serial: AsyncMutex<()>,
    sync_lock: AsyncMutex<()>,
    rt: AsyncMutex<EngineRuntime>,
}

/// Snapshot leve de campos de `EngineRuntime` usados para montar `SyncInfo` sem aninhar locks.
struct SyncRuntimeSnap {
    sync_rodando: bool,
    sync_progresso: Option<ProgressoSync>,
    ultima_busca: Option<u64>,
    ultima_auto: Option<u64>,
    inicio_timers: Option<u64>,
    auto: bool,
    modo: String,
    intervalo_min: u32,
    horario: String,
}

impl SyncRuntimeSnap {
    fn de(rt: &EngineRuntime) -> Self {
        Self {
            sync_rodando: rt.sync_rodando,
            sync_progresso: rt.sync_progresso.clone(),
            ultima_busca: rt.ultima_busca,
            ultima_auto: rt.ultima_auto,
            inicio_timers: rt.inicio_timers,
            auto: rt.config.sync_auto.unwrap_or(true),
            modo: if rt.config.sync_modo.as_deref() == Some("horario") {
                "horario".to_string()
            } else {
                "intervalo".to_string()
            },
            intervalo_min: rt.config.intervalo_sync_min(),
            horario: rt
                .config
                .sync_horario
                .clone()
                .unwrap_or_else(|| "03:00".to_string()),
        }
    }
}

fn agora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

fn letra_padrao() -> String {
    if cfg!(target_os = "linux") {
        mount_padrao_linux()
    } else {
        "T".to_string()
    }
}

fn rclone_hint_padrao() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let cand = dir
        .join("vendor")
        .join(concat!("rclone-", env!("CARGO_PKG_VERSION"), ".exe"));
    cand.exists().then_some(cand)
}

fn winfsp_msi_padrao() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("vendor").join("winfsp.msi"),
        dir.join("resources").join("vendor").join("winfsp.msi"),
    ]
    .into_iter()
    .find(|c| c.exists())
}

impl Engine {
    /// Cria o motor carregando `config.json` e `infinitydisk-indice.json` do disco.
    #[must_use]
    pub fn novo(caminhos: CaminhosApp) -> Arc<Self> {
        let config = carregar_config(&caminhos);
        let mut indice = IndexStore::new(caminhos.arquivo_indice.clone());
        let _ = indice.load(Some(&caminhos.arquivo_indice_legado));
        let tem_api = ler_chave_api(&config, &caminhos).is_some();
        let tem_sessao = config
            .session
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let status = if tem_api && tem_sessao {
            StatusApp::Reconectando { sem_rede: false }
        } else {
            StatusApp::Desconectado
        };
        let cache_dir = config
            .pasta_cache_efetiva(&caminhos.pasta_dados)
            .join("cache");
        let cifrar_envios = Arc::new(AtomicBool::new(config.cifrar.unwrap_or(false)));
        let mut logs = VecDeque::with_capacity(MAX_LOG_LINES);
        logs.push_back(format!(
            "[{}] Backend Rust (Tauri v2) inicializado.",
            Local::now().format("%H:%M:%S")
        ));
        Arc::new(Self {
            caminhos,
            indice: Arc::new(AsyncMutex::new(indice)),
            cifrar_envios,
            sync_cancel: Arc::new(AtomicBool::new(false)),
            login_lock: AsyncMutex::new(()),
            op_serial: AsyncMutex::new(()),
            sync_lock: AsyncMutex::new(()),
            rt: AsyncMutex::new(EngineRuntime {
                config,
                status,
                usuario: None,
                phone: String::new(),
                free_letters: vec![letra_padrao()],
                logs,
                tg: None,
                storage: None,
                server: None,
                token_webdav: String::new(),
                mounter: Mounter::novo(rclone_hint_padrao(), cache_dir),
                qr_cancel: None,
                sync_rodando: false,
                sync_progresso: None,
                ultima_busca: None,
                ultima_auto: None,
                inicio_timers: None,
                pendentes_pastas: HashSet::new(),
                indice_sujo: false,
                atualizacao: updater::info_inicial(),
                app_handle: None,
            }),
        })
    }

    /// Associa o `AppHandle` do Tauri para emissao de eventos `estado`, `erro` e `atualizacao`.
    pub async fn associar_app(&self, app: AppHandle) {
        self.rt.lock().await.app_handle = Some(app);
    }

    /// Registra linha de log em memoria e no arquivo `registro.log`, emitindo estado.
    pub async fn log(&self, msg: impl Into<String>) {
        let linha = format!("[{}] {}", Local::now().format("%H:%M:%S"), msg.into());
        registrar_log(&self.caminhos, &linha);
        {
            let mut rt = self.rt.lock().await;
            if rt.logs.len() >= MAX_LOG_LINES {
                rt.logs.pop_front();
            }
            rt.logs.push_back(linha);
        }
        self.emitir_estado().await;
    }

    /// Emite o snapshot `EstadoRenderer` no evento Tauri `estado`.
    pub async fn emitir_estado(&self) {
        let st = self.estado().await;
        let handle = self.rt.lock().await.app_handle.clone();
        if let Some(app) = handle {
            let _ = app.emit("estado", &st);
        }
    }

    /// Emite um erro assincrono para o toast do renderer no evento Tauri `erro`.
    pub async fn emitir_erro(&self, msg: &str) {
        let handle = self.rt.lock().await.app_handle.clone();
        if let Some(app) = handle {
            let _ = app.emit("erro", msg);
        }
    }

    /// Monta o estado completo esperado por `renderer/app.js` sem nunca aninhar locks `indice`/`rt`.
    pub async fn estado(&self) -> EstadoRenderer {
        let snap = {
            let rt = self.rt.lock().await;
            SyncRuntimeSnap::de(&rt)
        };
        let (stats, cofre_existe, sync_info) = {
            let idx = self.indice.lock().await;
            let st = idx.stats();
            let cofre_ok = idx.meta.get("cifra").is_some_and(Value::is_object);
            let sy = montar_sync_info(&idx, &snap);
            (st, cofre_ok, sy)
        };
        let rt = self.rt.lock().await;
        construir_estado_renderer(&rt, &self.caminhos, stats, cofre_existe, sync_info)
    }

    async fn salvar_config_atual(&self) -> Result<(), String> {
        let cfg = self.rt.lock().await.config.clone();
        salvar_config(&cfg, &self.caminhos)
    }

    async fn criar_cliente_tg(
        &self,
        sessao: Option<String>,
    ) -> Result<Arc<TelegramStorage>, String> {
        let (chave_api, cache_dir, limite_bytes, chave_cifra_b64) = {
            let mut rt = self.rt.lock().await;
            if let Some(antigo) = rt.tg.take() {
                antigo.disconnect();
            }
            let api = ler_chave_api(&rt.config, &self.caminhos)
                .ok_or_else(|| "Chave do app nao configurada.".to_string())?;
            let lim_mb = u64::from(rt.config.limite_previas_mb());
            let dir = (lim_mb > 0).then(|| {
                rt.config
                    .pasta_cache_efetiva(&self.caminhos.pasta_dados)
                    .join("previas")
            });
            (
                api,
                dir,
                lim_mb * 1024 * 1024,
                rt.config.chave_cifra.clone(),
            )
        };
        let tg = Arc::new(TelegramStorage::iniciar(
            chave_api.api_id,
            chave_api.api_hash,
            sessao.as_deref(),
            cache_dir,
            limite_bytes,
        )?);
        let cofre_id = self
            .indice
            .lock()
            .await
            .meta
            .get("cifra")
            .and_then(|c| c.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        if let Some(ref b64) = chave_cifra_b64 {
            if let Ok(k) = cifra::decodificar_chave(b64) {
                if cofre_id.is_none_or(|id| id == cifra::id_chave(&k)) {
                    tg.definir_chave_cifra(Some(k));
                }
            }
        }
        let mut rt = self.rt.lock().await;
        rt.tg = Some(Arc::clone(&tg));
        rt.storage = Some(StorageBackend::Telegram(Arc::clone(&tg)));
        Ok(tg)
    }

    async fn tentar_uma_reconexao(
        self: &Arc<Self>,
        sessao: Option<String>,
    ) -> Result<bool, String> {
        let tg = {
            let _lg = self.login_lock.lock().await;
            match self.criar_cliente_tg(sessao).await {
                Ok(t) => t,
                Err(e) if e.starts_with("Sessao salva invalida:") => {
                    self.log("Sessao salva de versao anterior (Electron) precisa de novo login.")
                        .await;
                    let mut rt = self.rt.lock().await;
                    rt.config.session = None;
                    rt.status = StatusApp::Desconectado;
                    drop(rt);
                    let _ = self.salvar_config_atual().await;
                    self.emitir_estado().await;
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        };
        if !tg.sessao_valida().await? {
            self.log("O Telegram encerrou esta sessao. Entre de novo.")
                .await;
            let mut rt = self.rt.lock().await;
            rt.config.session = None;
            rt.status = StatusApp::Desconectado;
            drop(rt);
            let _ = self.salvar_config_atual().await;
            self.emitir_estado().await;
            return Ok(false);
        }
        self.after_login().await?;
        Ok(true)
    }

    /// Tenta reconectar automaticamente usando a sessao salva ao iniciar o app.
    pub async fn resume(self: &Arc<Self>) -> bool {
        let sessao = {
            let rt = self.rt.lock().await;
            let tem_api = ler_chave_api(&rt.config, &self.caminhos).is_some();
            let s = rt.config.session.clone().filter(|v| !v.trim().is_empty());
            if !tem_api || s.is_none() {
                drop(rt);
                self.rt.lock().await.status = StatusApp::Desconectado;
                self.emitir_estado().await;
                return false;
            }
            s
        };
        self.log("Entrando com o login salvo...").await;
        for tentativa in 0..MAX_TENTATIVAS_RECONEXAO {
            if !matches!(self.rt.lock().await.status, StatusApp::Reconectando { .. }) {
                return false;
            }
            match self.tentar_uma_reconexao(sessao.clone()).await {
                Ok(resultado) => return resultado,
                Err(e) => {
                    let seg = ((tentativa as u64 + 1) * 5).min(30);
                    self.rt.lock().await.status = StatusApp::Reconectando { sem_rede: true };
                    self.log(format!(
                        "Sem conexao com o Telegram ({e}). Tentando em {seg}s..."
                    ))
                    .await;
                    tokio::time::sleep(Duration::from_secs(seg)).await;
                }
            }
        }
        false
    }

    /// Cancela a reconexao automatica para entrar com outra conta.
    pub async fn parar_reconexao(&self) {
        let tg = {
            let mut rt = self.rt.lock().await;
            if !matches!(rt.status, StatusApp::Reconectando { .. }) {
                return;
            }
            rt.status = StatusApp::Desconectado;
            rt.tg.take()
        };
        if let Some(t) = tg {
            t.disconnect();
        }
        self.emitir_estado().await;
    }

    async fn finalizar_qr(self: &Arc<Self>, res: Result<ResultadoQr, String>) {
        self.rt.lock().await.qr_cancel = None;
        match res {
            Ok(ResultadoQr::Logado) => {
                if let Err(e) = self.after_login().await {
                    self.emitir_erro(&e).await;
                }
            }
            Ok(ResultadoQr::PrecisaSenha) => {
                self.rt.lock().await.status = StatusApp::AguardandoSenha;
                self.emitir_estado().await;
            }
            Ok(ResultadoQr::Cancelado) => {
                let mut rt = self.rt.lock().await;
                if matches!(rt.status, StatusApp::AguardandoQr { .. }) {
                    rt.status = StatusApp::Desconectado;
                }
                drop(rt);
                self.emitir_estado().await;
            }
            Err(e) => {
                let mut rt = self.rt.lock().await;
                if matches!(rt.status, StatusApp::AguardandoQr { .. }) {
                    rt.status = StatusApp::Desconectado;
                }
                drop(rt);
                self.log(format!("Erro no login QR: {e}")).await;
                self.emitir_erro(&e).await;
                self.emitir_estado().await;
            }
        }
    }

    /// Inicia o fluxo de login por QR Code em segundo plano (serializado contra corridas no `SenderPoolRunner`).
    ///
    /// # Errors
    /// Retorna erro se a chave da API nao estiver configurada.
    pub async fn start_qr(self: &Arc<Self>) -> Result<bool, String> {
        let _lg = self.login_lock.lock().await;
        let cancelado = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        {
            let mut rt = self.rt.lock().await;
            if rt.qr_cancel.is_some()
                || matches!(
                    rt.status,
                    StatusApp::Reconectando { .. } | StatusApp::Conectado | StatusApp::Montado
                )
            {
                return Ok(true);
            }
            rt.qr_cancel = Some((Arc::clone(&cancelado), Arc::clone(&cancel_notify)));
            rt.status = StatusApp::AguardandoQr {
                data_url: String::new(),
                expires: 0,
            };
        }
        let tg = match self.criar_cliente_tg(None).await {
            Ok(t) => t,
            Err(e) => {
                let mut rt = self.rt.lock().await;
                rt.qr_cancel = None;
                rt.status = StatusApp::Desconectado;
                return Err(e);
            }
        };
        self.emitir_estado().await;
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let eng_qr = Arc::clone(&engine);
            let res = tg
                .qr_login(
                    move |data_url, expires| {
                        let eng_inner = Arc::clone(&eng_qr);
                        tokio::spawn(async move {
                            eng_inner.rt.lock().await.status =
                                StatusApp::AguardandoQr { data_url, expires };
                            eng_inner.emitir_estado().await;
                        });
                    },
                    cancelado,
                    cancel_notify,
                )
                .await;
            engine.finalizar_qr(res).await;
        });
        Ok(true)
    }

    /// Cancela o login por QR Code em andamento.
    pub async fn cancel_qr(&self) {
        let cancel = {
            let mut rt = self.rt.lock().await;
            if matches!(rt.status, StatusApp::AguardandoQr { .. }) {
                rt.status = StatusApp::Desconectado;
            }
            rt.qr_cancel.take()
        };
        if let Some((flag, notify)) = cancel {
            flag.store(true, Ordering::Release);
            notify.notify_waiters();
        }
        self.emitir_estado().await;
    }

    /// Solicita o codigo de login por telefone.
    ///
    /// # Errors
    /// Retorna erro se o numero for invalido ou o Telegram rejeitar.
    pub async fn send_code(&self, phone: &str) -> Result<Value, String> {
        let normalizado = crate::telegram::normaliza_telefone(phone)?;
        let _lg = self.login_lock.lock().await;
        self.cancel_qr().await;
        let tg = self.criar_cliente_tg(None).await?;
        let via_app = tg.send_code(&normalizado).await?;
        {
            let mut rt = self.rt.lock().await;
            rt.phone.clone_from(&normalizado);
            rt.status = StatusApp::AguardandoCodigo;
        }
        self.log(format!("Codigo enviado para {normalizado}")).await;
        Ok(serde_json::json!({ "viaApp": via_app }))
    }

    /// Envia o codigo recebido para concluir o login.
    ///
    /// # Errors
    /// Retorna erro se o codigo for invalido ou a sessao nao foi iniciada.
    pub async fn sign_in(self: &Arc<Self>, code: &str) -> Result<Value, String> {
        let tg = self
            .rt
            .lock()
            .await
            .tg
            .clone()
            .ok_or_else(|| "Peca o codigo primeiro.".to_string())?;
        let precisa_senha = tg.sign_in(code).await?;
        if precisa_senha {
            self.rt.lock().await.status = StatusApp::AguardandoSenha;
            self.emitir_estado().await;
            return Ok(serde_json::json!({ "needPassword": true }));
        }
        self.after_login().await?;
        Ok(serde_json::json!({ "needPassword": false }))
    }

    /// Valida a senha de verificacao em duas etapas (2FA).
    ///
    /// # Errors
    /// Retorna erro se a senha estiver incorreta.
    pub async fn check_password(self: &Arc<Self>, pw: &str) -> Result<Value, String> {
        let tg = self
            .rt
            .lock()
            .await
            .tg
            .clone()
            .ok_or_else(|| "Inicie o login primeiro.".to_string())?;
        tg.check_password(pw).await?;
        self.after_login().await?;
        Ok(serde_json::json!({ "ok": true }))
    }

    async fn after_login(self: &Arc<Self>) -> Result<(), String> {
        let (tg, saved_ch, auto_mount) = {
            let rt = self.rt.lock().await;
            let tg = rt
                .tg
                .clone()
                .ok_or_else(|| "Cliente Telegram indisponivel.".to_string())?;
            (
                tg,
                rt.config.channel.clone(),
                rt.config.auto_mount.unwrap_or(true),
            )
        };
        let sess_json = tg.exportar_sessao()?;
        let user = tg.me().await?;
        let nome_exib = if user.name.is_empty() {
            user.phone.clone()
        } else {
            user.name.clone()
        };
        self.log(format!("Conectado como {nome_exib}")).await;
        let (canal, criado) = tg.ensure_channel(saved_ch.as_ref()).await?;
        self.log(format!(
            "{}: {}",
            if criado {
                "Canal privado criado"
            } else {
                "Usando canal"
            },
            canal.title
        ))
        .await;
        {
            let mut rt = self.rt.lock().await;
            rt.config.session = Some(sess_json);
            rt.config.channel = Some(CanalConfig {
                id: canal.id,
                hash: canal.hash,
                title: canal.title,
            });
            rt.usuario = Some(user);
            rt.status = StatusApp::Conectado;
            rt.inicio_timers = Some(agora_ms());
        }
        self.salvar_config_atual().await?;
        self.carregar_indice_remoto(criado).await;
        self.garantir_inbox_usuario().await;
        self.iniciar_webdav().await?;
        self.emitir_estado().await;
        let eng_pastas = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let _ = eng_pastas.ciclo_pastas_rapido().await;
        });
        let restaurar = self.marcador_montagem();
        if auto_mount || (cfg!(windows) && restaurar.is_file()) {
            let eng = Arc::clone(self);
            tokio::spawn(async move {
                if eng.mount(None).await.is_ok() && cfg!(windows) {
                    let _ = std::fs::remove_file(restaurar);
                }
                let _ = eng.refresh_letters().await;
            });
        }
        Ok(())
    }

    async fn carregar_indice_remoto(&self, canal_novo: bool) {
        let storage = self.rt.lock().await.storage.clone();
        let Some(st) = storage else {
            return;
        };
        let has_local =
            self.caminhos.arquivo_indice.exists() || self.caminhos.arquivo_indice_legado.exists();
        if canal_novo {
            if !has_local {
                let _ = self.indice.lock().await.save_now();
            }
            return;
        }
        let conhecido = has_local
            .then_some(self.rt.lock().await.config.last_backup_msg_id)
            .flatten();
        if let Ok(Some(remoto)) = st.find_latest_index(conhecido).await {
            if !remoto.igual {
                if let Some(data) = remoto.data {
                    self.aplicar_remoto(remoto.msg_id, data, !has_local).await;
                }
            }
        }
    }

    async fn aplicar_remoto(&self, msg_id: i64, data: IndiceJson, substituir_tudo: bool) {
        let base = std::fs::read_to_string(&self.caminhos.arquivo_base)
            .ok()
            .and_then(|s| serde_json::from_str::<IndiceJson>(&s).ok());
        let (igual_remoto, delta) = {
            let mut idx = self.indice.lock().await;
            let antes = idx.stats().files;
            let igual = if substituir_tudo {
                let _ = idx.carregar_json(data.clone());
                true
            } else {
                let merge = sync::mesclar_indices(base.as_ref(), &idx.to_json(), &data);
                let _ = idx.carregar_json(merge.json);
                merge.igual_ao_remoto
            };
            let _ = idx.save_now();
            let depois = idx.stats().files;
            (
                igual,
                isize::try_from(depois).unwrap_or(0) - isize::try_from(antes).unwrap_or(0),
            )
        };
        if let Ok(raw) = serde_json::to_string(&data) {
            let _ = std::fs::write(&self.caminhos.arquivo_base, raw);
        }
        {
            let mut rt = self.rt.lock().await;
            rt.config.last_backup_msg_id = Some(msg_id);
            if !igual_remoto {
                rt.indice_sujo = true;
            }
        }
        let _ = self.salvar_config_atual().await;
        self.log(format!(
            "Indice sincronizado com o Telegram (delta {delta:+} arquivos)."
        ))
        .await;
    }

    async fn garantir_inbox_usuario(&self) {
        let Some(storage) = self.rt.lock().await.storage.clone() else {
            return;
        };
        match pastas::garantir_pasta_inbox_lock_safe(&storage, &self.indice).await {
            Ok((ent, true)) => {
                self.rt.lock().await.indice_sujo = true;
                self.log(format!(
                    "Canal de uso \"{}\" criado -> pasta {} na unidade.",
                    ent.title, ent.path
                ))
                .await;
            }
            Ok((ent, false)) => {
                self.log(format!("Pasta de uso {} pronta.", ent.path)).await;
            }
            Err(e) => {
                self.log(format!("Nao consegui preparar pasta /InfinityDisk/: {e}"))
                    .await;
            }
        }
    }

    async fn iniciar_webdav(self: &Arc<Self>) -> Result<(), String> {
        let storage = {
            let rt = self.rt.lock().await;
            if rt.server.is_some() {
                return Ok(());
            }
            rt.storage
                .clone()
                .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?
        };
        let mut tok_bytes = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut tok_bytes);
        let token = hex::encode(tok_bytes);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let ctx = DriveContext::novo(
            Arc::clone(&self.indice),
            storage,
            Some(token.clone()),
            Arc::clone(&self.cifrar_envios),
            ev_tx,
        );
        let srv = DriveServer::iniciar(ctx).await?;
        let port = srv.port;
        {
            let mut rt = self.rt.lock().await;
            rt.token_webdav = token;
            rt.server = Some(srv);
        }
        let eng = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                eng.tratar_evento_drive(ev).await;
            }
        });
        self.log(format!("Servidor WebDAV local pronto na porta {port}."))
            .await;
        Ok(())
    }

    async fn tratar_evento_drive(&self, ev: EventoDrive) {
        match ev {
            EventoDrive::Log(m) => self.log(m).await,
            EventoDrive::IndiceAlterado => {
                let _ = self.indice.lock().await.save_now();
                self.rt.lock().await.indice_sujo = true;
                self.emitir_estado().await;
            }
            EventoDrive::AtividadeMudou => self.emitir_estado().await,
            EventoDrive::PastaPendente(top) => {
                self.rt.lock().await.pendentes_pastas.insert(top);
            }
            EventoDrive::RenomearCanal { chat_ref, titulo } => {
                let st = self.rt.lock().await.storage.clone();
                if let Some(s) = st {
                    if let Err(e) = s.renomear_canal(&chat_ref, &titulo).await {
                        self.log(format!("Nao consegui renomear canal: {e}")).await;
                    }
                }
            }
        }
    }

    async fn preparar_opcoes_mount(
        &self,
        letter_opt: Option<String>,
    ) -> Result<Option<(OpcoesMontagem, Option<PathBuf>, PathBuf)>, String> {
        let escolhido_win = if !cfg!(target_os = "linux")
            && letter_opt
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
        {
            let pref = self
                .rt
                .lock()
                .await
                .config
                .letter
                .clone()
                .unwrap_or_else(letra_padrao);
            let livres = free_letters(None).await;
            if !livres.contains(&pref) && !livres.is_empty() {
                livres
                    .iter()
                    .find(|l| l.as_str() == "T")
                    .or_else(|| livres.last())
                    .cloned()
            } else {
                None
            }
        } else {
            None
        };
        let mut rt = self.rt.lock().await;
        if rt.mounter.letter.is_some() {
            return Ok(None);
        }
        let port = rt
            .server
            .as_ref()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?
            .port;
        if let Some(l) = letter_opt
            .filter(|s| !s.trim().is_empty())
            .or(escolhido_win)
        {
            rt.config.letter = Some(l);
        }
        let opts = OpcoesMontagem {
            letter: rt.config.letter.clone().unwrap_or_else(letra_padrao),
            port,
            token: rt.token_webdav.clone(),
            label: "InfinityDisk".to_string(),
            cache_size_gb: rt.config.cache_size_gb.unwrap_or(10),
            com_cache: rt.config.modo_envio.as_deref() == Some("cache"),
        };
        Ok(Some((
            opts,
            rt.mounter.rclone_hint.clone(),
            rt.mounter.cache_dir.clone(),
        )))
    }

    /// Monta a unidade virtual local (`rclone mount` ou `net use` no Windows).
    ///
    /// # Errors
    /// Retorna erro se o servidor `WebDAV` nao estiver ativo ou o `rclone` falhar.
    pub async fn mount(&self, letter_opt: Option<String>) -> Result<EstadoRenderer, String> {
        let Some((opts, rclone_hint, cache_dir)) = self.preparar_opcoes_mount(letter_opt).await?
        else {
            return Ok(self.estado().await);
        };
        let com_cache = opts.com_cache;
        let _ = self.salvar_config_atual().await;
        let mut mounter_tmp = Mounter::novo(rclone_hint, cache_dir.clone());
        let (mode, mounted_letter) = mounter_tmp.mount(opts).await?;
        {
            let mut rt = self.rt.lock().await;
            rt.mounter = mounter_tmp;
            rt.status = StatusApp::Montado;
        }
        let cache_clean = cache_dir.clone();
        let em_uso = mode == ModoMontagem::Rclone && com_cache;
        let resumo = tokio::task::spawn_blocking(move || {
            let manter = em_uso
                .then(|| pasta_vfs_mais_recente(&cache_clean))
                .flatten();
            limpar_cache_antigo(&cache_clean, manter.as_deref())
        })
        .await
        .unwrap_or_default();
        if resumo.apagados > 0 {
            self.log(format!(
                "Cache antigo limpo: {} pasta(s) ({} bytes).",
                resumo.apagados, resumo.bytes
            ))
            .await;
        }
        let desc = if mode == ModoMontagem::Rclone {
            "modo completo"
        } else {
            "modo nativo"
        };
        self.log(format!("Unidade {mounted_letter} montada ({desc})."))
            .await;
        Ok(self.estado().await)
    }

    pub(crate) fn marcador_montagem(&self) -> PathBuf {
        self.caminhos.pasta_config.join("remontar-apos-atualizacao")
    }

    pub(crate) async fn preparar_atualizacao(&self) -> Result<bool, String> {
        let letra = {
            let rt = self.rt.lock().await;
            if rt.server.as_ref().is_some_and(|s| !s.ativas().is_empty()) {
                return Err("Aguarde as transferencias terminarem antes de atualizar.".into());
            }
            rt.mounter.letter.clone()
        };
        let Some(letra) = letra else { return Ok(false) };
        std::fs::write(self.marcador_montagem(), &letra).map_err(|e| e.to_string())?;
        self.unmount().await?;
        for _ in 0..20 {
            if !crate::mount::drive_exists(&letra).await {
                return Ok(true);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(format!(
            "A unidade {letra}: ainda esta em uso. Atualizacao interrompida."
        ))
    }

    /// Desmonta a unidade virtual local.
    pub async fn unmount(&self) -> Result<(), String> {
        let mut mounter = {
            let mut rt = self.rt.lock().await;
            let cache_dir = rt.mounter.cache_dir.clone();
            let hint = rt.mounter.rclone_hint.clone();
            std::mem::replace(&mut rt.mounter, Mounter::novo(hint, cache_dir))
        };
        if let Err(e) = mounter.unmount().await {
            self.rt.lock().await.mounter = mounter;
            return Err(e);
        }
        {
            let mut rt = self.rt.lock().await;
            if matches!(rt.status, StatusApp::Montado) {
                rt.status = StatusApp::Conectado;
            }
        }
        self.log("Unidade desmontada.").await;
        Ok(())
    }

    /// Atualiza letras/pontos livres e emite estado.
    pub async fn refresh_letters(&self) -> Vec<String> {
        let atual = self.rt.lock().await.mounter.letter.clone();
        let livres = free_letters(atual.as_deref()).await;
        self.rt.lock().await.free_letters.clone_from(&livres);
        self.emitir_estado().await;
        livres
    }

    /// Instala `WinFsp` no Windows (com `ensure_windows_installer_dirs` e execucao direta se admin).
    ///
    /// # Errors
    /// Retorna erro se a instalacao falhar.
    pub async fn instalar_winfsp(&self) -> Result<bool, String> {
        let hint = self.rt.lock().await.mounter.rclone_hint.clone();
        let msi = winfsp_msi_padrao();
        let ok = instalar_winfsp(hint.as_deref(), msi.as_deref()).await?;
        let precisa_remontar = {
            let rt = self.rt.lock().await;
            rt.mounter
                .letter
                .clone()
                .filter(|_| rt.mounter.mode != Some(ModoMontagem::Rclone))
        };
        if let Some(letra) = precisa_remontar {
            self.unmount().await?;
            let _ = self.mount(Some(letra)).await?;
        }
        self.emitir_estado().await;
        Ok(ok)
    }

    /// Retorna o caminho montado atual (para abrir no gerenciador de arquivos).
    pub async fn caminho_montado(&self) -> Option<String> {
        let letter = self.rt.lock().await.mounter.letter.clone()?;
        if cfg!(target_os = "linux") {
            Some(letter)
        } else {
            Some(format!("{letter}:\\"))
        }
    }

    /// Limpa cache de previas em disco.
    pub async fn limpar_previas(&self) {
        let st = self.rt.lock().await.storage.clone();
        if let Some(s) = st {
            s.limpar_previas();
        }
        self.log("Cache de carregamento limpo.").await;
    }

    /// Salva backup do indice no canal principal do Telegram (mesclando mudancas remotas antes).
    ///
    /// # Errors
    /// Retorna erro se nao estiver conectado ou o envio falhar.
    pub async fn backup_now(&self) -> Result<(), String> {
        let _guard = self.op_serial.lock().await;
        let (storage, old_id) = {
            let rt = self.rt.lock().await;
            let st = rt
                .storage
                .clone()
                .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?;
            (st, rt.config.last_backup_msg_id)
        };
        if let Ok(Some(remoto)) = storage.find_latest_index(old_id).await {
            if !remoto.igual {
                if let Some(data) = remoto.data {
                    self.aplicar_remoto(remoto.msg_id, data, false).await;
                }
            }
        }
        let json = {
            let idx = self.indice.lock().await;
            let _ = idx.save_now();
            idx.to_json()
        };
        let rev = json.rev;
        let novo_id = storage.backup_index(&json).await?;
        if let Ok(raw) = serde_json::to_string(&json) {
            let _ = std::fs::write(&self.caminhos.arquivo_base, raw);
        }
        {
            let mut rt = self.rt.lock().await;
            rt.config.last_backup_msg_id = Some(novo_id);
            rt.indice_sujo = false;
        }
        self.salvar_config_atual().await?;
        if let Some(antigo) = old_id.filter(|&id| id != novo_id) {
            let _ = storage.delete_messages(&[antigo], None).await;
        }
        self.log(format!("Indice salvo no Telegram (rev {rev})."))
            .await;
        Ok(())
    }

    /// Procura e aplica mudancas salvas por outro computador no canal principal.
    ///
    /// # Errors
    /// Retorna erro se a busca falhar.
    pub async fn buscar_mudancas(&self) -> Result<bool, String> {
        let _guard = self.op_serial.lock().await;
        let (storage, conhecido) = {
            let rt = self.rt.lock().await;
            let Some(st) = rt.storage.clone() else {
                return Ok(false);
            };
            (st, rt.config.last_backup_msg_id)
        };
        let remoto = storage.find_latest_index(conhecido).await?;
        self.rt.lock().await.ultima_busca = Some(agora_ms());
        let Some(r) = remoto else {
            self.emitir_estado().await;
            return Ok(false);
        };
        if r.igual {
            self.emitir_estado().await;
            return Ok(false);
        }
        if let Some(data) = r.data {
            self.aplicar_remoto(r.msg_id, data, false).await;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) async fn telegram_clonador(&self) -> Result<Arc<TelegramStorage>, String> {
        self.rt
            .lock()
            .await
            .tg
            .clone()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())
    }

    /// Lista conversas disponiveis na conta (excluindo canais ja geridos como pastas).
    ///
    /// # Errors
    /// Retorna erro se nao estiver conectado ou a consulta falhar.
    pub async fn listar_conversas(&self) -> Result<Vec<ConversaTg>, String> {
        let storage = self
            .rt
            .lock()
            .await
            .storage
            .clone()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?;
        let bruto = storage.listar_conversas().await?;
        let idx = self.indice.lock().await;
        let pasta_ids: HashSet<String> = pastas::ler_mapa(&idx)
            .values()
            .filter_map(|e| e.chat_ref.id.clone())
            .collect();
        let salvas = idx
            .meta
            .get("sync")
            .and_then(|s| s.get("chats"))
            .and_then(Value::as_object);
        let mut saida = Vec::new();
        for mut c in bruto {
            let eh_pasta_privada = c.chat_ref.kind == "channel"
                && (c
                    .chat_ref
                    .id
                    .as_deref()
                    .is_some_and(|id| pasta_ids.contains(id))
                    || (c.kind == "canal" && c.acesso.criador && c.acesso.privado));
            if eh_pasta_privada {
                continue;
            }
            if let Some(s) = salvas.and_then(|m| m.get(&c.key)) {
                c.sync.on = s.get("on").and_then(Value::as_bool).unwrap_or(false);
                c.sync.ja_sincronizada = s.get("lastId").and_then(Value::as_i64).unwrap_or(0) > 0;
            } else {
                c.sync.on = false;
            }
            saida.push(c);
        }
        Ok(saida)
    }

    /// Salva selecao de conversas e agenda de sincronizacao.
    ///
    /// # Errors
    /// Retorna erro se falhar ao persistir configuracao ou indice.
    pub async fn salvar_sync(&self, payload: SalvarSyncPayload) -> Result<SyncInfo, String> {
        {
            let mut rt = self.rt.lock().await;
            if let Some(ref m) = payload.modo {
                rt.config.sync_modo = Some(if m == "horario" {
                    "horario".to_string()
                } else {
                    "intervalo".to_string()
                });
            }
            if let Some(min) = payload.intervalo_min {
                rt.config.sync_intervalo_min = Some(min.clamp(5, 24 * 60));
            }
            if let Some(ref h) = payload.horario {
                if h.contains(':') && h.len() <= 5 {
                    rt.config.sync_horario = Some(h.clone());
                }
            }
            if let Some(auto) = payload.auto {
                rt.config.sync_auto = Some(auto);
            }
        }
        self.salvar_config_atual().await?;
        let snap = {
            let mut rt = self.rt.lock().await;
            rt.indice_sujo = true;
            SyncRuntimeSnap::de(&rt)
        };
        let sync_info = {
            let mut idx = self.indice.lock().await;
            atualizar_chats_sync_meta(&mut idx, &payload.conversas);
            let _ = idx.save_now();
            montar_sync_info(&idx, &snap)
        };
        self.emitir_estado().await;
        Ok(sync_info)
    }

    /// Executa sincronizacao rapida e paralela (4 permissoes, cursor incremental, save em lote).
    /// `verificar_apagados` roda em segundo plano sem travar este fluxo.
    ///
    /// # Errors
    /// Retorna erro se nao estiver conectado ou a varredura falhar.
    pub async fn sincronizar(self: &Arc<Self>) -> Result<usize, String> {
        let _sync_guard = self.sync_lock.lock().await;
        let storage = self
            .rt
            .lock()
            .await
            .storage
            .clone()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?;
        self.rt.lock().await.sync_rodando = true;
        self.emitir_estado().await;

        let res = self.executar_sync_interno(&storage).await;

        {
            let mut rt = self.rt.lock().await;
            rt.sync_rodando = false;
            rt.sync_progresso = None;
        }
        self.emitir_estado().await;

        // Verificacao de apagados roda em background, nunca travando o sync rapido.
        let eng_bg = Arc::clone(self);
        tokio::spawn(async move {
            let _ = eng_bg.verificar_apagados_bg().await;
        });
        res
    }

    async fn executar_sync_interno(&self, storage: &StorageBackend) -> Result<usize, String> {
        let _ = self.buscar_mudancas().await;
        let _ = self.ciclo_pastas_rapido().await;
        let mut chats = {
            let idx = self.indice.lock().await;
            extrair_chats_marcados(&idx)
        };
        if chats.is_empty() {
            let mut idx = self.indice.lock().await;
            marcar_ultimo_sync(&mut idx);
            let _ = idx.save_now();
            return Ok(0);
        }
        self.log(format!(
            "Sincronizando {} conversa(s) em paralelo...",
            chats.len()
        ))
        .await;
        let lotes = sync::buscar_midias_paralelo(storage, &chats, &self.sync_cancel).await?;
        let mut total = 0usize;
        for (idx_c, msgs) in lotes {
            if self.sync_cancel.load(Ordering::Acquire) {
                break;
            }
            let Some(conv) = chats.get_mut(idx_c) else {
                continue;
            };
            let vistos = msgs.len();
            self.rt.lock().await.sync_progresso = Some(ProgressoSync {
                conversa: conv.title.clone(),
                novos: 0,
                vistos,
            });
            self.emitir_estado().await;
            let novos = {
                let mut idx = self.indice.lock().await;
                sync::aplicar_lote_conversa(&mut idx, conv, msgs, &self.sync_cancel, |_| {})?
            };
            total += novos;
            self.rt.lock().await.sync_progresso = Some(ProgressoSync {
                conversa: conv.title.clone(),
                novos,
                vistos,
            });
            self.emitir_estado().await;
        }
        {
            let mut idx = self.indice.lock().await;
            gravar_chats_marcados(&mut idx, &chats);
            marcar_ultimo_sync(&mut idx);
            let _ = idx.save_now();
        }
        self.rt.lock().await.indice_sujo = true;
        self.log(format!(
            "Sincronizacao concluida: {total} arquivo(s) novo(s) na raiz da unidade."
        ))
        .await;
        Ok(total)
    }

    /// Ciclo rapido de pastas-canais sem segurar lock de `IndexStore` durante chamadas de rede.
    ///
    /// # Errors
    /// Retorna erro se a comunicacao com o Telegram falhar.
    pub async fn ciclo_pastas_rapido(&self) -> Result<(), String> {
        let _guard = self.op_serial.lock().await;
        let (storage, pendentes) = {
            let mut rt = self.rt.lock().await;
            let Some(st) = rt.storage.clone() else {
                return Ok(());
            };
            let pend: Vec<String> = rt.pendentes_pastas.drain().collect();
            (st, pend)
        };
        for top in pendentes {
            let ignorar = pastas::eh_pasta_oculta_sistema(&top) || {
                let idx = self.indice.lock().await;
                pastas::eh_pasta_sync(&idx, &top)
            };
            if ignorar {
                continue;
            }
            if let Ok(Some(canal)) =
                pastas::canal_para_lock_safe(&storage, &self.indice, &format!("{top}/_")).await
            {
                if let Ok((_mov, antigos)) =
                    pastas::realocar_lock_safe(&storage, &self.indice, &top, &canal).await
                {
                    if !antigos.is_empty() {
                        self.apagar_partes_orfas(antigos).await;
                    }
                }
            }
        }
        let evs = pastas::detectar_lock_safe(&storage, &self.indice).await?;
        let (novos, logs_imp) = pastas::importar_lock_safe(&storage, &self.indice).await?;
        if !evs.is_empty() || novos > 0 {
            let _ = self.indice.lock().await.save_now();
            self.rt.lock().await.indice_sujo = true;
            for l in evs.into_iter().chain(logs_imp) {
                self.log(l).await;
            }
        }
        Ok(())
    }

    /// Verificacao periodica em background de arquivos apagados direto nos canais do Telegram.
    ///
    /// # Errors
    /// Retorna erro se a consulta ao Telegram falhar.
    pub async fn verificar_apagados_bg(&self) -> Result<(), String> {
        let _guard = self.op_serial.lock().await;
        let Some(storage) = self.rt.lock().await.storage.clone() else {
            return Ok(());
        };
        let (orfas, logs) = pastas::verificar_apagados_lock_safe(&storage, &self.indice).await?;
        if !logs.is_empty() {
            let _ = self.indice.lock().await.save_now();
            self.rt.lock().await.indice_sujo = true;
        }
        if !orfas.is_empty() {
            self.apagar_partes_orfas(orfas).await;
        }
        for l in logs {
            self.log(l).await;
        }
        Ok(())
    }

    async fn apagar_partes_orfas(&self, partes: Vec<Parte>) {
        let ctx_opt = self.rt.lock().await.server.as_ref().map(|s| s.ctx.clone());
        if let Some(ctx) = ctx_opt {
            crate::webdav::apagar_orfas_agora(&ctx, partes).await;
        }
    }

    /// Reativa uma pasta-canal removida anteriormente.
    ///
    /// # Errors
    /// Retorna erro se a pasta nao existir ou tiver sido apagada no Telegram.
    pub async fn reativar_pasta(&self, chave: &str) -> Result<SyncInfo, String> {
        let snap = {
            let mut rt = self.rt.lock().await;
            rt.indice_sujo = true;
            SyncRuntimeSnap::de(&rt)
        };
        let (ent, sync_info) = {
            let mut idx = self.indice.lock().await;
            let ent = pastas::reativar(&mut idx, chave)?;
            let _ = idx.save_now();
            (ent, montar_sync_info(&idx, &snap))
        };
        self.log(format!(
            "Pasta {} de volta na unidade (canal \"{}\").",
            ent.path, ent.title
        ))
        .await;
        Ok(sync_info)
    }

    /// Apaga uma pasta especifica (so do disco/indice ou 100% incluindo o canal no Telegram).
    ///
    /// # Errors
    /// Retorna erro se a pasta nao existir ou a exclusao no Telegram falhar.
    pub async fn apagar_pasta_completo(
        &self,
        chave: &str,
        apagar_no_telegram: bool,
    ) -> Result<SyncInfo, String> {
        let storage = self
            .rt
            .lock()
            .await
            .storage
            .clone()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?;
        let (ent, restos) =
            pastas::apagar_pasta_lock_safe(&storage, &self.indice, chave, apagar_no_telegram)
                .await?;
        let snap = {
            let mut rt = self.rt.lock().await;
            rt.indice_sujo = true;
            SyncRuntimeSnap::de(&rt)
        };
        let sync_info = {
            let idx = self.indice.lock().await;
            montar_sync_info(&idx, &snap)
        };
        if !restos.is_empty() {
            self.apagar_partes_orfas(restos).await;
        }
        let msg = if apagar_no_telegram {
            format!(
                "Pasta {} e canal \"{}\" apagados 100% (disco + Telegram).",
                ent.path, ent.title
            )
        } else {
            format!(
                "Pasta {} removida do disco (canal \"{}\" preservado no Telegram).",
                ent.path, ent.title
            )
        };
        self.log(msg).await;
        Ok(sync_info)
    }

    /// Lista os arquivos contidos em uma pasta-canal para selecao granular/bulk na interface.
    ///
    /// # Errors
    /// Retorna erro se a pasta nao existir.
    pub async fn listar_arquivos_pasta(&self, chave: &str) -> Result<Vec<ArquivoPasta>, String> {
        let idx = self.indice.lock().await;
        pastas::listar_arquivos_pasta(&idx, chave)
    }

    /// Obtem miniatura em data URL de um arquivo de imagem no indice (lazy, cacheada, semaforo 4).
    ///
    /// # Errors
    /// Retorna erro se nao estiver conectado ou se a leitura falhar.
    pub async fn obter_miniatura(&self, caminho: &str) -> Result<Option<String>, String> {
        let storage = self
            .rt
            .lock()
            .await
            .storage
            .clone()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?;
        let parte_opt = {
            let idx = self.indice.lock().await;
            idx.get(caminho)
                .and_then(|n| n.parts.as_ref())
                .and_then(|pts| pts.first().cloned())
        };
        let Some(parte) = parte_opt else {
            return Ok(None);
        };
        storage
            .obter_miniatura_data_url(&parte, &base_of(caminho))
            .await
    }

    /// Apaga em lote os arquivos selecionados do indice local e do Telegram (`deleteMessages`).
    ///
    /// # Errors
    /// Retorna erro se a lista estiver vazia ou se a exclusao falhar.
    pub async fn apagar_arquivos_bulk(&self, caminhos: &[String]) -> Result<Value, String> {
        let storage = self
            .rt
            .lock()
            .await
            .storage
            .clone()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?;
        let res: ResultadoApagarBulk =
            pastas::apagar_arquivos_bulk_lock_safe(&storage, &self.indice, caminhos).await?;
        let snap = {
            let mut rt = self.rt.lock().await;
            rt.indice_sujo = true;
            SyncRuntimeSnap::de(&rt)
        };
        let sync_info = {
            let idx = self.indice.lock().await;
            montar_sync_info(&idx, &snap)
        };
        self.log(format!(
            "Exclusao em lote: {} arquivo(s) removido(s), {} mensagem(ns) apagada(s) no Telegram.",
            res.removidos, res.mensagens_apagadas
        ))
        .await;
        Ok(serde_json::json!({
            "removidos": res.removidos,
            "mensagensApagadas": res.mensagens_apagadas,
            "sync": sync_info,
        }))
    }

    // ---------- Criptografia opcional ----------

    /// Liga a criptografia dos proximos envios (criando cofre na 1a vez ou abrindo com a senha).
    ///
    /// # Errors
    /// Retorna erro se a senha for curta ou incorreta.
    pub async fn ligar_cifra(&self, senha: &str) -> Result<CifraInfo, String> {
        let storage = self
            .rt
            .lock()
            .await
            .storage
            .clone()
            .ok_or_else(|| "Conecte ao Telegram primeiro.".to_string())?;
        let _ = self.buscar_mudancas().await;
        let chave = {
            let mut idx = self.indice.lock().await;
            let cofre_opt: Option<Cofre> = idx
                .meta
                .get("cifra")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            match cofre_opt {
                Some(_) if senha.is_empty() && storage.chave_cifra().is_some() => storage
                    .chave_cifra()
                    .ok_or_else(|| "Chave indisponivel.".to_string())?,
                Some(cofre) => cifra::abrir_cofre(&cofre, senha)?,
                None => {
                    let (k, cofre) = cifra::criar_cofre(senha)?;
                    let val = serde_json::to_value(&cofre).map_err(|e| e.to_string())?;
                    idx.meta.insert("cifra".to_string(), val);
                    idx.rev = idx.rev.saturating_add(1);
                    let _ = idx.save_now();
                    k
                }
            }
        };
        storage.definir_chave_cifra(Some(chave));
        self.cifrar_envios.store(true, Ordering::Release);
        {
            let mut rt = self.rt.lock().await;
            rt.config.chave_cifra = Some(cifra::codificar_chave(&chave));
            rt.config.cifrar = Some(true);
            rt.indice_sujo = true;
        }
        self.salvar_config_atual().await?;
        self.log("Criptografia ligada: os proximos arquivos enviados vao cifrados.")
            .await;
        Ok(self.estado().await.cifra)
    }

    /// Desliga a criptografia para novos envios (mantendo leitura dos arquivos ja cifrados).
    ///
    /// # Errors
    /// Retorna erro se a gravacao da configuracao falhar.
    pub async fn desligar_cifra(&self) -> Result<CifraInfo, String> {
        self.cifrar_envios.store(false, Ordering::Release);
        self.rt.lock().await.config.cifrar = Some(false);
        self.salvar_config_atual().await?;
        self.log("Criptografia desligada para os proximos envios.")
            .await;
        Ok(self.estado().await.cifra)
    }

    /// Desbloqueia arquivos cifrados neste computador digitando a senha do cofre.
    ///
    /// # Errors
    /// Retorna erro se nao houver cofre ou se a senha estiver incorreta.
    pub async fn desbloquear_cifra(&self, senha: &str) -> Result<CifraInfo, String> {
        let cofre: Cofre = self
            .indice
            .lock()
            .await
            .meta
            .get("cifra")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .ok_or_else(|| "Nenhum arquivo cifrado nesta conta.".to_string())?;
        let chave = cifra::abrir_cofre(&cofre, senha)?;
        {
            let mut rt = self.rt.lock().await;
            if let Some(ref st) = rt.storage {
                st.definir_chave_cifra(Some(chave));
            }
            rt.config.chave_cifra = Some(cifra::codificar_chave(&chave));
        }
        self.salvar_config_atual().await?;
        self.log("Senha de criptografia aceita neste computador.")
            .await;
        Ok(self.estado().await.cifra)
    }

    /// Troca a senha do cofre (re-embrulha a mesma chave-mestra).
    ///
    /// # Errors
    /// Retorna erro se a senha atual estiver incorreta ou a nova for invalida.
    pub async fn trocar_senha_cifra(&self, atual: &str, nova: &str) -> Result<CifraInfo, String> {
        let chave = {
            let mut idx = self.indice.lock().await;
            let cofre: Cofre = idx
                .meta
                .get("cifra")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .ok_or_else(|| "A criptografia ainda nao foi ligada.".to_string())?;
            let k = cifra::abrir_cofre(&cofre, atual)?;
            let novo_cofre = cifra::embrulhar(&k, nova)?;
            let val = serde_json::to_value(&novo_cofre).map_err(|e| e.to_string())?;
            idx.meta.insert("cifra".to_string(), val);
            idx.rev = idx.rev.saturating_add(1);
            let _ = idx.save_now();
            k
        };
        {
            let mut rt = self.rt.lock().await;
            if let Some(ref st) = rt.storage {
                st.definir_chave_cifra(Some(chave));
            }
            rt.config.chave_cifra = Some(cifra::codificar_chave(&chave));
            rt.indice_sujo = true;
        }
        self.salvar_config_atual().await?;
        self.log("Senha de criptografia trocada.").await;
        Ok(self.estado().await.cifra)
    }

    // ---------- Opcoes ----------

    /// Retorna as opcoes atuais para a tela Opcoes.
    pub async fn opcoes(&self) -> OpcoesRenderer {
        let rt = self.rt.lock().await;
        OpcoesRenderer {
            inicio: FlagsInicioOpcoes {
                auto_mount: rt.config.auto_mount.unwrap_or(true),
                auto_start: rt.config.auto_start.unwrap_or_else(autostart_ativo),
                miniaturas: rt.config.miniaturas.unwrap_or(true),
            },
            cache_size_gb: rt.config.cache_size_gb.unwrap_or(10),
            modo_envio: if rt.config.modo_envio.as_deref() == Some("cache") {
                "cache".to_string()
            } else {
                "direto".to_string()
            },
            cache_previas_mb: rt.config.limite_previas_mb(),
            pasta_cache: rt
                .config
                .pasta_cache_efetiva(&self.caminhos.pasta_dados)
                .to_string_lossy()
                .to_string(),
            pasta_cache_padrao: rt.config.pasta_cache.is_none(),
            portable: self.caminhos.portable,
        }
    }

    /// Salva opcoes de montagem/cache/autostart e remonta se necessario.
    ///
    /// # Errors
    /// Retorna erro se falhar ao criar pasta de cache, configurar autostart ou gravar configuracao.
    pub async fn salvar_opcoes(&self, o: SalvarOpcoesPayload) -> Result<Value, String> {
        let auto_start_opt = o.auto_start;
        let (remontar, ocupado, letra_atual) = {
            let mut rt = self.rt.lock().await;
            let mudou = aplicar_opcoes_em_runtime(&mut rt, &self.caminhos, &o)?;
            let ocupado = rt
                .server
                .as_ref()
                .is_some_and(|s| s.ativas().iter().any(|a| a.kind == "enviando"));
            (
                mudou && rt.mounter.letter.is_some(),
                ocupado,
                rt.mounter.letter.clone(),
            )
        };
        if let Some(v) = auto_start_opt {
            if let Err(e) = configurar_autostart(v) {
                self.log(format!("Aviso ao configurar autostart no SO: {e}"))
                    .await;
            }
        }
        self.salvar_config_atual().await?;
        self.emitir_estado().await;
        if remontar {
            if ocupado {
                return Ok(serde_json::json!({ "remontar": "depois" }));
            }
            self.unmount().await?;
            let _ = self.mount(letra_atual).await?;
            return Ok(serde_json::json!({ "remontar": "feito" }));
        }
        Ok(Value::Bool(true))
    }

    /// Valida a pasta escolhida no dialogo nativo (nao pode ficar dentro da unidade montada).
    ///
    /// # Errors
    /// Retorna erro se o usuario selecionou um caminho dentro da unidade montada.
    pub async fn validar_pasta_cache_escolhida(&self, escolhida: &Path) -> Result<String, String> {
        let montada = self.rt.lock().await.mounter.letter.clone();
        if let Some(m) = montada {
            let p_str = escolhida.to_string_lossy();
            let dentro = if cfg!(target_os = "linux") {
                p_str.starts_with(&m)
            } else {
                p_str
                    .to_ascii_uppercase()
                    .starts_with(&format!("{}:", m.to_ascii_uppercase()))
            };
            if dentro {
                return Err(
                    "O cache nao pode ficar dentro da propria unidade do InfinityDisk.".to_string(),
                );
            }
        }
        Ok(escolhida
            .join("InfinityDisk-cache")
            .to_string_lossy()
            .to_string())
    }

    /// Registra o status de atualizacao verificado pelo `updater.rs`.
    pub async fn definir_atualizacao(&self, info: InfoAtualizacao) {
        self.rt.lock().await.atualizacao = info;
        self.emitir_estado().await;
    }

    /// Tique periodico chamado pelo scheduler de fundo sem aninhar locks `rt`/`indice`.
    pub async fn tick_fundo(self: &Arc<Self>, contador_min: u64) {
        let (logado, sujo, morreu_mount, snap) = {
            let mut rt = self.rt.lock().await;
            let logado = matches!(rt.status, StatusApp::Conectado | StatusApp::Montado);
            let morreu = matches!(rt.status, StatusApp::Montado) && !rt.mounter.verificar_vivo();
            if morreu {
                rt.status = StatusApp::Conectado;
            }
            (logado, rt.indice_sujo, morreu, SyncRuntimeSnap::de(&rt))
        };
        if morreu_mount {
            self.log("A unidade foi desmontada inesperadamente.").await;
        }
        if !logado {
            return;
        }
        let auto_vencido = {
            let idx = self.indice.lock().await;
            let sy = montar_sync_info(&idx, &snap);
            !snap.sync_rodando && sy.marcadas > 0 && sy.proxima.is_some_and(|p| agora_ms() >= p)
        };
        if sujo {
            let _ = self.backup_now().await;
        } else {
            let _ = self.buscar_mudancas().await;
        }
        if contador_min % 2 == 0 {
            let _ = self.ciclo_pastas_rapido().await;
        }
        if contador_min % 10 == 0 {
            let _ = self.verificar_apagados_bg().await;
        }
        if auto_vencido {
            self.rt.lock().await.ultima_auto = Some(agora_ms());
            let _ = self.sincronizar().await;
        }
    }

    /// Sai da conta, desmonta a unidade e limpa sessao/indice locais (arquivos seguem no Telegram).
    pub async fn logout(&self) {
        self.shutdown().await;
        let tg = self.rt.lock().await.tg.take();
        if let Some(t) = tg {
            t.logout().await;
            t.disconnect();
        }
        {
            let mut rt = self.rt.lock().await;
            rt.storage = None;
            rt.usuario = None;
            rt.config.session = None;
            rt.config.channel = None;
            rt.config.last_backup_msg_id = None;
            rt.config.chave_cifra = None;
            rt.config.cifrar = Some(false);
            rt.status = StatusApp::Desconectado;
        }
        self.cifrar_envios.store(false, Ordering::Release);
        let _ = self.salvar_config_atual().await;
        let _ = std::fs::remove_file(&self.caminhos.arquivo_indice);
        let _ = std::fs::remove_file(&self.caminhos.arquivo_base);
        self.indice.lock().await.reset();
        self.emitir_estado().await;
    }

    /// Encerramento limpo ao fechar o aplicativo: desmonta unidade, salva indice e encerra `WebDAV`.
    pub async fn shutdown(&self) {
        self.sync_cancel.store(true, Ordering::Release);
        self.cancel_qr().await;
        if let Err(e) = self.unmount().await {
            self.log(e).await;
        }
        let sujo = self.rt.lock().await.indice_sujo;
        if sujo {
            let _ = self.backup_now().await;
        }
        let _ = self.indice.lock().await.save_now();
        let srv = self.rt.lock().await.server.take();
        if let Some(mut s) = srv {
            s.encerrar().await;
        }
    }
}

fn pasta_vfs_mais_recente(cache_dir: &Path) -> Option<String> {
    let dir = cache_dir.join("vfs");
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut melhor: Option<(SystemTime, String)> = None;
    for ent in entries.flatten().take(200) {
        let Ok(md) = ent.metadata() else {
            continue;
        };
        let Ok(modif) = md.modified() else {
            continue;
        };
        let nome = ent.file_name().to_string_lossy().to_string();
        if melhor.as_ref().is_none_or(|(t, _)| modif > *t) {
            melhor = Some((modif, nome));
        }
    }
    melhor.map(|(_, n)| n)
}

fn calcular_proxima_sync_horario(horario: &str, base_ultimo: u64, agora: u64) -> u64 {
    let mut partes = horario.split(':');
    let h: u32 = partes
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
        .min(23);
    let m: u32 = partes
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
        .min(59);
    let hoje = Local::now().date_naive();
    let alvo_dt = hoje
        .and_hms_opt(h, m, 0)
        .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
        .map_or(agora, |dt| {
            u64::try_from(dt.timestamp_millis()).unwrap_or(agora)
        });
    if base_ultimo >= alvo_dt || agora.saturating_sub(alvo_dt) > 6 * 3600 * 1000 {
        alvo_dt.saturating_add(24 * 3600 * 1000)
    } else {
        alvo_dt
    }
}

fn montar_sync_info(idx: &IndexStore, rt: &SyncRuntimeSnap) -> SyncInfo {
    let sy = idx.meta.get("sync");
    let ultimo = sy.and_then(|s| s.get("ultimo")).and_then(Value::as_u64);
    let marcadas = sy
        .and_then(|s| s.get("chats"))
        .and_then(Value::as_object)
        .map_or(0, |m| {
            m.values()
                .filter(|c| c.get("on").and_then(Value::as_bool).unwrap_or(false))
                .count()
        });
    let proxima = if rt.auto {
        let base_ultimo = rt.ultima_auto.or(ultimo).unwrap_or(0);
        if rt.modo == "horario" {
            Some(calcular_proxima_sync_horario(
                &rt.horario,
                base_ultimo,
                agora_ms(),
            ))
        } else {
            let espera = base_ultimo.saturating_add(u64::from(rt.intervalo_min) * 60 * 1000);
            let min_inicio = rt.inicio_timers.unwrap_or(0).saturating_add(20_000);
            Some(espera.max(min_inicio))
        }
    } else {
        None
    };
    SyncInfo {
        rodando: rt.sync_rodando,
        progresso: rt.sync_progresso.clone(),
        ultimo,
        marcadas,
        auto: rt.auto,
        ultima_busca: rt.ultima_busca,
        modo: rt.modo.clone(),
        intervalo_min: rt.intervalo_min,
        horario: rt.horario.clone(),
        proxima,
        pastas: pastas::lista(idx),
    }
}

fn atualizar_chats_sync_meta(idx: &mut IndexStore, conversas: &[ConversaEscolha]) {
    let sync_obj = idx
        .meta
        .entry("sync".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(sync_map) = sync_obj.as_object_mut() else {
        return;
    };
    let chats_val = sync_map
        .entry("chats".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(chats_map) = chats_val.as_object_mut() else {
        return;
    };
    let agora = agora_ms();
    for c in conversas {
        let old = chats_map.get(&c.key).and_then(Value::as_object).cloned();
        if old.is_none() && !c.on {
            continue;
        }
        let mut obj = old.unwrap_or_default();
        obj.insert("key".to_string(), Value::String(c.key.clone()));
        obj.insert("title".to_string(), Value::String(c.title.clone()));
        obj.insert("kind".to_string(), Value::String(c.kind.clone()));
        if let Ok(r_val) = serde_json::to_value(&c.chat_ref) {
            obj.insert("ref".to_string(), r_val);
        }
        obj.insert("on".to_string(), Value::Bool(c.on));
        obj.insert("at".to_string(), Value::from(agora));
        chats_map.insert(c.key.clone(), Value::Object(obj));
    }
    idx.rev = idx.rev.saturating_add(1);
}

fn extrair_chats_marcados(idx: &IndexStore) -> Vec<ChatSyncConfig> {
    let Some(chats) = idx
        .meta
        .get("sync")
        .and_then(|s| s.get("chats"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    chats
        .values()
        .filter_map(|v| serde_json::from_value::<ChatSyncConfig>(v.clone()).ok())
        .filter(|c| c.on)
        .collect()
}

fn gravar_chats_marcados(idx: &mut IndexStore, chats: &[ChatSyncConfig]) {
    let sync_obj = idx
        .meta
        .entry("sync".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(sync_map) = sync_obj.as_object_mut() else {
        return;
    };
    let chats_val = sync_map
        .entry("chats".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(chats_map) = chats_val.as_object_mut() else {
        return;
    };
    for c in chats {
        if let Ok(v) = serde_json::to_value(c) {
            chats_map.insert(c.key.clone(), v);
        }
    }
}

fn marcar_ultimo_sync(idx: &mut IndexStore) {
    let sync_obj = idx
        .meta
        .entry("sync".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(m) = sync_obj.as_object_mut() {
        m.insert("ultimo".to_string(), Value::from(agora_ms()));
    }
    idx.rev = idx.rev.saturating_add(1);
}

fn construir_cifra_info(rt: &EngineRuntime, cofre_existe: bool) -> CifraInfo {
    let tem_chave = rt
        .storage
        .as_ref()
        .and_then(StorageBackend::chave_cifra)
        .is_some();
    CifraInfo {
        ligado: rt.config.cifrar.unwrap_or(false) && tem_chave,
        existe: cofre_existe,
        local: EstadoCofreLocal {
            desbloqueada: tem_chave,
            precisa_senha: cofre_existe && !tem_chave,
        },
    }
}

fn construir_atividades_e_qr(
    rt: &EngineRuntime,
) -> (
    Option<QrInfo>,
    Option<MountedInfo>,
    Vec<AtividadeTransferencia>,
    Vec<String>,
) {
    let qr = match &rt.status {
        StatusApp::AguardandoQr { data_url, expires } => Some(QrInfo {
            data_url: data_url.clone(),
            expires: *expires,
        }),
        _ => None,
    };
    let mounted = rt.mounter.letter.as_ref().map(|l| MountedInfo {
        letter: l.clone(),
        mode: rt
            .mounter
            .mode
            .map_or("rclone", ModoMontagem::as_str)
            .to_string(),
    });
    let activity = rt
        .server
        .as_ref()
        .map_or_default(DriveServer::ativas)
        .into_iter()
        .filter(|a| a.kind != "baixando" || a.done >= MIN_BYTES_ATIVIDADE_DOWNLOAD)
        .collect();
    let inicio_log = rt.logs.len().saturating_sub(LOG_VISIVEIS);
    let log: Vec<String> = rt.logs.iter().skip(inicio_log).cloned().collect();
    (qr, mounted, activity, log)
}

fn construir_estado_renderer(
    rt: &EngineRuntime,
    caminhos: &CaminhosApp,
    stats: EstatisticasIndice,
    cofre_existe: bool,
    sync_info: SyncInfo,
) -> EstadoRenderer {
    let (qr, mounted, activity, log) = construir_atividades_e_qr(rt);
    let modo_envio = if rt.config.modo_envio.as_deref() == Some("cache") {
        "cache"
    } else {
        "direto"
    };
    EstadoRenderer {
        status: rt.status.rotulo().to_string(),
        sem_rede: matches!(rt.status, StatusApp::Reconectando { sem_rede: true }),
        user: rt.usuario.clone(),
        has_api: ler_chave_api(&rt.config, caminhos).is_some(),
        phone: rt.phone.clone(),
        qr,
        channel: rt.config.channel.as_ref().map(|c| ChannelInfo {
            title: c.title.clone(),
        }),
        mounted,
        letter: rt.config.letter.clone().unwrap_or_else(letra_padrao),
        cache_size_gb: rt.config.cache_size_gb.unwrap_or(10),
        modo_envio: modo_envio.to_string(),
        pasta_cache: rt
            .config
            .pasta_cache_efetiva(&caminhos.pasta_dados)
            .to_string_lossy()
            .to_string(),
        cache_previas_mb: rt.config.limite_previas_mb(),
        cifra: construir_cifra_info(rt, cofre_existe),
        free_letters: rt.free_letters.clone(),
        sistema: FlagsSistema {
            winfsp: winfsp_installed(rt.mounter.rclone_hint.as_deref()),
            rclone: rt.mounter.has_rclone(),
        },
        stats,
        activity,
        log,
        data_dir: caminhos.pasta_dados.to_string_lossy().to_string(),
        sync: sync_info,
        previas: rt.storage.as_ref().and_then(StorageBackend::info_previas),
        miniaturas: MiniaturasInfo {
            ligado: rt.config.miniaturas.unwrap_or(true),
            ativo: false,
            rodando: false,
            feitos: 0,
            total: 0,
        },
        update: rt.atualizacao.clone(),
        modo_backend: "rust-tauri-v2".to_string(),
    }
}

fn aplicar_opcoes_em_runtime(
    rt: &mut EngineRuntime,
    caminhos: &CaminhosApp,
    o: &SalvarOpcoesPayload,
) -> Result<bool, String> {
    let mut precisa_remontar = false;
    if let Some(v) = o.auto_mount {
        rt.config.auto_mount = Some(v);
    }
    if let Some(v) = o.auto_start {
        rt.config.auto_start = Some(v);
    }
    if let Some(gb) = o.cache_size_gb {
        rt.config.cache_size_gb = Some(gb.clamp(1, 500));
    }
    if let Some(v) = o.miniaturas {
        rt.config.miniaturas = Some(v);
    }
    if let Some(ref m) = o.modo_envio {
        let novo = if m == "cache" { "cache" } else { "direto" };
        let antigo = if rt.config.modo_envio.as_deref() == Some("cache") {
            "cache"
        } else {
            "direto"
        };
        if novo != antigo {
            precisa_remontar = true;
        }
        rt.config.modo_envio = Some(novo.to_string());
    }
    if let Some(ref pc) = o.pasta_cache {
        let limpo = pc.trim();
        let antigo = rt.config.pasta_cache.as_deref().unwrap_or("");
        if limpo != antigo {
            if !limpo.is_empty() {
                std::fs::create_dir_all(limpo)
                    .map_err(|e| format!("Falha ao criar pasta de cache: {e}"))?;
            }
            rt.config.pasta_cache = (!limpo.is_empty()).then(|| limpo.to_string());
            rt.mounter.cache_dir = rt
                .config
                .pasta_cache_efetiva(&caminhos.pasta_dados)
                .join("cache");
            if rt.config.modo_envio.as_deref() == Some("cache") {
                precisa_remontar = true;
            }
        }
    }
    if let Some(mb) = o.cache_previas_mb {
        let lim = mb.min(100 * 1024);
        rt.config.cache_previas_mb = Some(lim);
        if let Some(ref tg) = rt.tg {
            let dir = rt
                .config
                .pasta_cache_efetiva(&caminhos.pasta_dados)
                .join("previas");
            tg.configurar_previas(Some(dir), u64::from(lim) * 1024 * 1024);
        }
    }
    Ok(precisa_remontar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::MemoriaStorage;

    #[tokio::test]
    async fn engine_opcoes_cifra_e_ciclo_vida_limpo() -> Result<(), String> {
        let dir =
            std::env::temp_dir().join(format!("infinitydisk-eng-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let eng = Engine::novo(CaminhosApp::a_partir_de(dir.clone(), false));

        // Injeta backend em memoria para testar cifra e exclusao via Engine sem rede.
        let mem = Arc::new(MemoriaStorage::novo());
        eng.rt.lock().await.storage = Some(StorageBackend::Memoria(mem));

        // Cifra: cria cofre, desliga, desbloqueia, troca senha e rejeita senha errada.
        let c1 = eng.ligar_cifra("minha-senha-123").await?;
        assert!(c1.ligado && c1.existe && c1.local.desbloqueada);
        let c2 = eng.desligar_cifra().await?;
        assert!(!c2.ligado && c2.existe && c2.local.desbloqueada);
        assert!(eng
            .trocar_senha_cifra("errada", "outra-senha")
            .await
            .is_err());
        let c3 = eng
            .trocar_senha_cifra("minha-senha-123", "nova-senha-456")
            .await?;
        assert!(c3.local.desbloqueada);
        let c4 = eng.desbloquear_cifra("nova-senha-456").await?;
        assert!(c4.local.desbloqueada);

        // Salvar opcoes persiste e respeita clamp de cache.
        let _ = eng
            .salvar_opcoes(SalvarOpcoesPayload {
                cache_size_gb: Some(9999),
                modo_envio: Some("cache".to_string()),
                cache_previas_mb: Some(512),
                ..SalvarOpcoesPayload::default()
            })
            .await?;
        let opc = eng.opcoes().await;
        assert_eq!(opc.cache_size_gb, 500);
        assert_eq!(opc.modo_envio, "cache");
        assert_eq!(opc.cache_previas_mb, 512);

        // Conversas novas nao vem pre-marcadas automaticamente (usuario escolhe manualmente).
        let convs_mem = vec![crate::telegram::ConversaTg {
            key: "self".to_string(),
            title: "Mensagens Salvas".to_string(),
            kind: "salvas".to_string(),
            chat_ref: ChatRef {
                kind: "self".to_string(),
                id: None,
                hash: None,
            },
            acesso: crate::telegram::FlagsAcesso {
                criador: true,
                admin: true,
                privado: true,
            },
            sync: crate::telegram::FlagsSync::default(),
        }];
        if let Some(StorageBackend::Memoria(ref m)) = eng.rt.lock().await.storage {
            m.definir_conversas(convs_mem);
        }
        let listadas = eng.listar_conversas().await?;
        assert_eq!(listadas.len(), 1);
        assert!(!listadas[0].sync.on);

        // Agenda por horario fixo calcula timestamp valido futuro.
        let prox = calcular_proxima_sync_horario("03:30", agora_ms(), agora_ms());
        assert!(prox > agora_ms());

        // Shutdown limpo.
        eng.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
