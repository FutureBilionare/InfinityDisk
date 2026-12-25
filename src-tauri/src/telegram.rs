//! Cliente `MTProto` real do Telegram em Rust (`grammers-client`, `grammers-mtsender`,
//! `grammers-session`, `grammers-tl-types`), cache de previas em disco e backend em memoria
//! para testes ponta a ponta.

pub(crate) mod clonador;

use crate::cifra::{aplicar_ctr, aplicar_ctr_em_lugar, novo_cifrador, CifradorFluxo};
use crate::config::CanalConfig;
use crate::index_store::{ChatRef, IndiceJson, Parte};
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine;
use chrono::{DateTime, Utc};
use grammers_client::client::{LoginToken, PasswordToken};
use grammers_client::{Client, SignInError};
use grammers_mtsender::{ConnectionParams, InvocationError, SenderPool};
use grammers_session::types::{
    ChannelState, DcOption, PeerAuth, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState,
};
use grammers_session::updates::UpdatesLike;
use grammers_session::{BoxFuture, Session, SessionData};
use grammers_tl_types as tl;
use qrcode::render::svg;
use qrcode::QrCode;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

pub const CHANNEL_TITLE: &str = "InfinityDisk Logs";
pub const INBOX_CHANNEL_TITLE: &str = "InfinityDisk";
pub const CHANNEL_MARK: &str = "#infinitydisk-v1";
pub const INBOX_CHANNEL_MARK: &str = "#infinitydisk-inbox";
pub const INDEX_FILE_NAME: &str = "infinitydisk-indice.json";
// 1 MiB estoura `Message::MAX_BODY_SIZE` do grammers (panic quando a resposta vem em container).
pub const CHUNK_DOWNLOAD: u64 = 512 * 1024;
pub const UP_PARTE: usize = 512 * 1024;
pub const UP_GRANDE: u64 = 10 * 1024 * 1024;
const UP_PARALELO: usize = 6;
const DOWN_PARALELO: usize = 4;
const THUMB_PARALELO: usize = 4;
const MAX_THUMB_BYTES_DIRETO: u64 = 6 * 1024 * 1024;
const MAX_THUMB_MEM_ITENS: usize = 200;
const MAX_DIALOGS: usize = 2000;
const MAX_MENSAGENS_VARREDURA: usize = 100_000;
const MAX_MSG_CACHE: usize = 4096;
const MAX_TENTATIVAS_REDE: usize = 6;
const MAX_CICLOS_QR: usize = 60;
const TTL_MSG_CACHE_SEG: u64 = 30 * 60;
const TIMEOUT_RPC_SEG: u64 = 45;

/// Dados do usuario autenticado no Telegram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsuarioTg {
    pub id: String,
    pub name: String,
    pub username: String,
    pub phone: String,
}

/// Informacoes de uso do cache de previas em disco.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoPrevias {
    pub arquivos: usize,
    pub bytes: u64,
    pub limite: u64,
}

/// Permissoes do usuario na conversa listada.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlagsAcesso {
    pub criador: bool,
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub privado: bool,
}

/// Estado de marcacao da conversa na sincronizacao.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlagsSync {
    #[serde(default)]
    pub on: bool,
    #[serde(default)]
    pub ja_sincronizada: bool,
}

/// Conversa listada na aba Sincronizar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversaTg {
    pub key: String,
    pub title: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub chat_ref: ChatRef,
    #[serde(flatten)]
    pub acesso: FlagsAcesso,
    #[serde(flatten)]
    pub sync: FlagsSync,
}

/// Canal privado do usuario elegivel para virar pasta na raiz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanalPrivadoTg {
    pub id: String,
    pub hash: String,
    pub title: String,
}

/// Metadados de um arquivo em uma mensagem do Telegram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoMidia {
    pub name: String,
    pub size: u64,
    pub mime: String,
    pub thumb: Option<String>,
}

/// Mensagem com midia retornada em varreduras de conversas/canais.
#[derive(Debug, Clone)]
pub struct MensagemMidia {
    pub id: i64,
    pub date_sec: i64,
    pub caption: String,
    pub info: InfoMidia,
}

/// Resultado do envio de uma parte ao Telegram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultadoEnvio {
    pub msg_id: i64,
    pub size: u64,
    pub cx: Option<String>,
}

/// Resultado da busca pelo ultimo backup de indice no canal.
#[derive(Debug, Clone)]
pub struct IndiceRemoto {
    pub msg_id: i64,
    pub igual: bool,
    pub data: Option<IndiceJson>,
}

/// Desfecho do fluxo de login por QR Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultadoQr {
    Logado,
    PrecisaSenha,
    Cancelado,
}

/// Normaliza telefone brasileiro/internacional seguindo a regra de `src/engine.js`.
///
/// # Errors
/// Retorna erro se o numero estiver incompleto.
pub fn normaliza_telefone(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let tem_mais = s.starts_with('+') || s.starts_with("00");
    let mut digitos: String = s.chars().filter(char::is_ascii_digit).collect();
    if s.starts_with("00") && digitos.len() >= 2 {
        digitos = digitos[2..].to_string();
    }
    if !tem_mais {
        digitos = digitos.trim_start_matches('0').to_string();
        if digitos.len() == 10 || digitos.len() == 11 {
            digitos = format!("55{digitos}");
        }
    }
    if let Some(resto_bruto) = digitos.strip_prefix("55") {
        let resto = resto_bruto.trim_start_matches('0');
        if resto.len() != 10 && resto.len() != 11 {
            return Err(
                "Numero incompleto. Digite DDD + numero, ex.: +55 00 00000-0000".to_string(),
            );
        }
        digitos = format!("55{resto}");
    }
    if digitos.len() < 8 {
        return Err("Numero incompleto. Digite DDD + numero, ex.: +55 00 00000-0000".to_string());
    }
    Ok(format!("+{digitos}"))
}

/// Gera uma data URL SVG (`data:image/svg+xml;base64,...`) para exibicao no `<img>` do QR Code.
///
/// # Errors
/// Retorna erro se o texto nao puder ser codificado em QR Code.
pub fn gerar_qr_data_url(url: &str) -> Result<String, String> {
    if url.trim().is_empty() {
        return Err("URL de QR vazia.".to_string());
    }
    let code = QrCode::new(url.as_bytes()).map_err(|e| format!("Falha ao gerar QR Code: {e}"))?;
    let svg_xml = code
        .render::<svg::Color>()
        .min_dimensions(280, 280)
        .dark_color(svg::Color("#04121a"))
        .light_color(svg::Color("#ffffff"))
        .quiet_zone(true)
        .build();
    Ok(format!(
        "data:image/svg+xml;base64,{}",
        B64.encode(svg_xml.as_bytes())
    ))
}

/// Traduz codigos de erro do Telegram para mensagens claras em portugues.
#[must_use]
pub fn traduzir_erro_tg(msg: &str) -> String {
    let mapa = [
        (
            "PHONE_NUMBER_INVALID",
            "Numero de telefone invalido. Digite com DDD, ex.: +55 00 00000-0000",
        ),
        ("PHONE_CODE_INVALID", "Codigo incorreto."),
        ("PHONE_CODE_EXPIRED", "Codigo expirou. Peca outro."),
        (
            "PASSWORD_HASH_INVALID",
            "Senha de verificacao em duas etapas incorreta.",
        ),
        (
            "API_ID_INVALID",
            "Esta copia do InfinityDisk esta com a chave do app invalida.",
        ),
        ("FLOOD_WAIT", "Muitas tentativas. Aguarde alguns minutos."),
        (
            "PHONE_NUMBER_BANNED",
            "Esse numero esta banido pelo Telegram.",
        ),
    ];
    for (cod, texto) in mapa {
        if msg.contains(cod) {
            return texto.to_string();
        }
    }
    msg.to_string()
}

// ---------- Sessao persistivel em JSON (zero dependencia C/SQLite) ----------

#[derive(Debug)]
pub struct ErroSessao(String);

impl fmt::Display for ErroSessao {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ErroSessao {}

#[derive(Serialize, Deserialize)]
struct SessaoSnapshot {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peer_infos: Vec<PeerInfo>,
    updates_state: UpdatesState,
}

/// Sessao `grammers` em memoria com serializacao JSON para gravacao cifrada em `config.json`.
pub struct JsonSession {
    data: Mutex<SessionData>,
}

impl JsonSession {
    /// Cria uma sessao vazia pronta para novo login.
    #[must_use]
    pub fn nova() -> Self {
        Self {
            data: Mutex::new(SessionData::default()),
        }
    }

    /// Restaura uma sessao previamente exportada via `exportar_json`.
    ///
    /// # Errors
    /// Retorna erro se o JSON estiver invalido.
    pub fn importar_json(raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() {
            return Ok(Self::nova());
        }
        let snap: SessaoSnapshot =
            serde_json::from_str(raw).map_err(|e| format!("Sessao salva invalida: {e}"))?;
        let mut data = SessionData {
            home_dc: snap.home_dc,
            dc_options: HashMap::new(),
            peer_infos: HashMap::new(),
            updates_state: snap.updates_state,
        };
        for dc in snap.dc_options {
            data.dc_options.insert(dc.id, dc);
        }
        for peer in snap.peer_infos {
            data.peer_infos.insert(peer.id(), peer);
        }
        Ok(Self {
            data: Mutex::new(data),
        })
    }

    /// Exporta todo o estado da sessao (chaves DC, peers, update state) em JSON.
    ///
    /// # Errors
    /// Retorna erro se o mutex estiver envenenado ou a serializacao falhar.
    pub fn exportar_json(&self) -> Result<String, String> {
        let guard = self
            .data
            .lock()
            .map_err(|_| "Mutex de sessao envenenado.".to_string())?;
        let snap = SessaoSnapshot {
            home_dc: guard.home_dc,
            dc_options: guard.dc_options.values().cloned().collect(),
            peer_infos: guard.peer_infos.values().cloned().collect(),
            updates_state: guard.updates_state.clone(),
        };
        serde_json::to_string(&snap).map_err(|e| format!("Falha ao serializar sessao: {e}"))
    }
}

impl Session for JsonSession {
    type Error = ErroSessao;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        let g = self
            .data
            .lock()
            .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
        Ok(g.home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut g = self
                .data
                .lock()
                .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
            g.home_dc = dc_id;
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        let g = self
            .data
            .lock()
            .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
        Ok(g.dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        let dc = dc_option.clone();
        Box::pin(async move {
            let mut g = self
                .data
                .lock()
                .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
            g.dc_options.insert(dc.id, dc);
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        Box::pin(async move {
            let g = self
                .data
                .lock()
                .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
            Ok(g.peer_infos.get(&peer).cloned())
        })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut g = self
                .data
                .lock()
                .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
            g.peer_infos
                .entry(peer.id())
                .or_insert_with(|| peer.clone())
                .extend_info(&peer);
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        Box::pin(async move {
            let g = self
                .data
                .lock()
                .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
            Ok(g.updates_state.clone())
        })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            let mut g = self
                .data
                .lock()
                .map_err(|_| ErroSessao("lock envenenado".to_string()))?;
            match update {
                UpdateState::All(st) => g.updates_state = st,
                UpdateState::Primary { pts, date, seq } => {
                    g.updates_state.pts = pts;
                    g.updates_state.date = date;
                    g.updates_state.seq = seq;
                }
                UpdateState::Secondary { qts } => g.updates_state.qts = qts,
                UpdateState::Channel { id, pts } => {
                    g.updates_state.channels.retain(|c| c.id != id);
                    g.updates_state.channels.push(ChannelState { id, pts });
                }
            }
            Ok(())
        })
    }
}

// ---------- Cache de previas em disco (primeiro e ultimo bloco de 1 MiB) ----------

struct ItemPrevia {
    tam: u64,
    uso: u64,
}

struct EstadoPrevias {
    itens: HashMap<String, ItemPrevia>,
    total: u64,
    limite: u64,
}

/// Cache LRU em disco para cabecalhos/rodapes de arquivos.
pub struct Previas {
    pub dir: PathBuf,
    estado: Mutex<EstadoPrevias>,
}

impl Previas {
    /// Abre ou cria a pasta de previas, indexando os arquivos `.bin` existentes.
    #[must_use]
    pub fn abrir(dir: PathBuf, limite: u64) -> Self {
        let mut itens = HashMap::new();
        let mut total = 0u64;
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for ent in entries.flatten().take(50_000) {
                let nome = ent.file_name().to_string_lossy().to_string();
                if !std::path::Path::new(&nome)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("bin"))
                {
                    let _ = std::fs::remove_file(ent.path());
                    continue;
                }
                if let Ok(meta) = ent.metadata() {
                    let uso = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
                    total = total.saturating_add(meta.len());
                    itens.insert(
                        nome,
                        ItemPrevia {
                            tam: meta.len(),
                            uso,
                        },
                    );
                }
            }
        }
        Self {
            dir,
            estado: Mutex::new(EstadoPrevias {
                itens,
                total,
                limite,
            }),
        }
    }

    fn nome_arquivo(chave: &str, offset: u64) -> String {
        let mut h = Sha1::new();
        h.update(format!("{chave}@{offset}").as_bytes());
        format!("{}.bin", hex::encode(h.finalize()))
    }

    fn agora_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
    }

    /// Le um bloco do cache se presente.
    #[must_use]
    pub fn ler(&self, chave: &str, offset: u64) -> Option<Vec<u8>> {
        let nome = Self::nome_arquivo(chave, offset);
        let existe = self
            .estado
            .lock()
            .is_ok_and(|g| g.itens.contains_key(&nome));
        if !existe {
            return None;
        }
        if let Ok(bytes) = std::fs::read(self.dir.join(&nome)) {
            if let Ok(mut g) = self.estado.lock() {
                if let Some(it) = g.itens.get_mut(&nome) {
                    it.uso = Self::agora_ms();
                }
            }
            Some(bytes)
        } else {
            if let Ok(mut g) = self.estado.lock() {
                if let Some(it) = g.itens.remove(&nome) {
                    g.total = g.total.saturating_sub(it.tam);
                }
            }
            None
        }
    }

    /// Grava um bloco no cache e enxuga os mais antigos se ultrapassar o limite.
    pub fn gravar(&self, chave: &str, offset: u64, dados: &[u8]) {
        let nome = Self::nome_arquivo(chave, offset);
        let ja_tem = self
            .estado
            .lock()
            .is_ok_and(|g| g.itens.contains_key(&nome));
        if ja_tem {
            return;
        }
        let tmp = self.dir.join(format!("{nome}.tmp"));
        let destino = self.dir.join(&nome);
        if std::fs::write(&tmp, dados).is_err() || std::fs::rename(&tmp, &destino).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        let remover = if let Ok(mut g) = self.estado.lock() {
            let tam = dados.len() as u64;
            g.itens.insert(
                nome,
                ItemPrevia {
                    tam,
                    uso: Self::agora_ms(),
                },
            );
            g.total = g.total.saturating_add(tam);
            Self::coletar_excedentes(&mut g)
        } else {
            Vec::new()
        };
        for arq in remover {
            let _ = std::fs::remove_file(self.dir.join(arq));
        }
    }

    fn coletar_excedentes(g: &mut EstadoPrevias) -> Vec<String> {
        if g.total <= g.limite {
            return Vec::new();
        }
        let alvo = (g.limite.saturating_mul(85)) / 100;
        let mut ordem: Vec<(String, u64)> =
            g.itens.iter().map(|(k, v)| (k.clone(), v.uso)).collect();
        ordem.sort_by_key(|(_, uso)| *uso);
        let mut apagar = Vec::new();
        for (nome, _) in ordem {
            if g.total <= alvo {
                break;
            }
            if let Some(it) = g.itens.remove(&nome) {
                g.total = g.total.saturating_sub(it.tam);
                apagar.push(nome);
            }
        }
        apagar
    }

    /// Apaga todos os blocos em cache.
    pub fn limpar(&self) {
        let nomes: Vec<String> = if let Ok(mut g) = self.estado.lock() {
            g.total = 0;
            g.itens.drain().map(|(k, _)| k).collect()
        } else {
            Vec::new()
        };
        for nome in nomes {
            let _ = std::fs::remove_file(self.dir.join(nome));
        }
    }

    /// Atualiza o teto de tamanho em bytes.
    pub fn definir_limite(&self, limite: u64) {
        let remover = if let Ok(mut g) = self.estado.lock() {
            g.limite = limite;
            Self::coletar_excedentes(&mut g)
        } else {
            Vec::new()
        };
        for arq in remover {
            let _ = std::fs::remove_file(self.dir.join(arq));
        }
    }

    /// Retorna contagem e bytes ocupados no cache.
    #[must_use]
    pub fn info(&self) -> InfoPrevias {
        self.estado.lock().map_or_else(
            |_| InfoPrevias::default(),
            |g| InfoPrevias {
                arquivos: g.itens.len(),
                bytes: g.total,
                limite: g.limite,
            },
        )
    }
}

// ---------- Cliente MTProto real ----------

#[derive(Clone)]
struct LocalizacaoCache {
    dc_id: i32,
    location: tl::enums::InputFileLocation,
    thumb_location: Option<tl::enums::InputFileLocation>,
    atualizado_em: Instant,
}

struct GuardaRunner(Arc<AtomicBool>);

impl Drop for GuardaRunner {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct PoolAtivo {
    client: Client,
    vivo: Arc<AtomicBool>,
    runner_task: JoinHandle<()>,
    updates_task: JoinHandle<()>,
}

impl PoolAtivo {
    fn iniciar(session: &Arc<JsonSession>, api_id: i32, login_token_notify: &Arc<Notify>) -> Self {
        let params = ConnectionParams {
            device_model: "InfinityDisk".to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            ..ConnectionParams::default()
        };
        let pool = SenderPool::with_configuration(Arc::clone(session), api_id, params);
        let client = Client::new(pool.handle);
        let vivo = Arc::new(AtomicBool::new(true));
        let vivo_task = Arc::clone(&vivo);
        let runner_task = tokio::spawn(async move {
            let _guarda = GuardaRunner(vivo_task);
            pool.runner.run().await;
        });
        let notify_clone = Arc::clone(login_token_notify);
        let mut updates_rx = pool.updates;
        let updates_task = tokio::spawn(async move {
            while let Some(upd) = updates_rx.recv().await {
                if contem_update_login_token(&upd) {
                    notify_clone.notify_waiters();
                }
            }
        });
        Self {
            client,
            vivo,
            runner_task,
            updates_task,
        }
    }

    fn encerrar(&self) {
        self.vivo.store(false, Ordering::Release);
        self.client.disconnect();
        self.runner_task.abort();
        self.updates_task.abort();
    }
}

/// Cliente `MTProto` real baseado na familia `grammers`, com supervisao automatica do `SenderPoolRunner`.
pub struct TelegramStorage {
    api_id: i32,
    api_hash: String,
    session: Arc<JsonSession>,
    pool: RwLock<PoolAtivo>,
    encerrado: AtomicBool,
    login_token_notify: Arc<Notify>,
    peer: RwLock<Option<CanalConfig>>,
    login_token: AsyncMutex<Option<LoginToken>>,
    password_token: AsyncMutex<Option<PasswordToken>>,
    chave_cifra: RwLock<Option<[u8; 32]>>,
    loc_cache: Mutex<HashMap<String, LocalizacaoCache>>,
    previas: RwLock<Option<Arc<Previas>>>,
    thumb_dir: RwLock<Option<PathBuf>>,
    thumb_mem: Mutex<HashMap<String, (String, Vec<u8>)>>,
    thumb_sem: Arc<Semaphore>,
}

impl TelegramStorage {
    /// Inicializa o pool `MTProto` supervisionado e escuta atualizacoes de login por QR em segundo plano.
    ///
    /// # Errors
    /// Retorna erro se a sessao salva nao puder ser desserializada.
    pub fn iniciar(
        api_id: i32,
        api_hash: String,
        session_json: Option<&str>,
        cache_dir: Option<PathBuf>,
        limite_previas_bytes: u64,
    ) -> Result<Self, String> {
        if api_id <= 0 || api_hash.len() != 32 {
            return Err("Chave da API do Telegram invalida.".to_string());
        }
        let session = match session_json {
            Some(raw) if !raw.trim().is_empty() => Arc::new(JsonSession::importar_json(raw)?),
            _ => Arc::new(JsonSession::nova()),
        };
        let login_token_notify = Arc::new(Notify::new());
        let pool = PoolAtivo::iniciar(&session, api_id, &login_token_notify);
        let thumb_dir = cache_dir
            .as_ref()
            .and_then(|d| d.parent().map(|p| p.join("thumbs")));
        let previas = cache_dir.and_then(|d| {
            (limite_previas_bytes > 0).then(|| Arc::new(Previas::abrir(d, limite_previas_bytes)))
        });
        Ok(Self {
            api_id,
            api_hash,
            session,
            pool: RwLock::new(pool),
            encerrado: AtomicBool::new(false),
            login_token_notify,
            peer: RwLock::new(None),
            login_token: AsyncMutex::new(None),
            password_token: AsyncMutex::new(None),
            chave_cifra: RwLock::new(None),
            loc_cache: Mutex::new(HashMap::new()),
            previas: RwLock::new(previas),
            thumb_dir: RwLock::new(thumb_dir),
            thumb_mem: Mutex::new(HashMap::new()),
            thumb_sem: Arc::new(Semaphore::new(THUMB_PARALELO)),
        })
    }

    /// Indica se o `SenderPoolRunner` esta ativo.
    #[must_use]
    pub fn pool_ativo(&self) -> bool {
        !self.encerrado.load(Ordering::Acquire)
            && self
                .pool
                .read()
                .is_ok_and(|g| g.vivo.load(Ordering::Acquire))
    }

    /// Retorna um `Client` saudavel, recriando o `SenderPool` atomicamente se o runner anterior tiver morrido.
    fn client_ativo(&self) -> Client {
        if let Ok(g) = self.pool.read() {
            if g.vivo.load(Ordering::Acquire) || self.encerrado.load(Ordering::Acquire) {
                return g.client.clone();
            }
        }
        self.recriar_pool()
            .unwrap_or_else(|_| self.pool.read().expect("lock de pool").client.clone())
    }

    /// Recria o `SenderPool` + `Client` sobre a mesma `JsonSession` com lock curto e atomico.
    ///
    /// # Errors
    /// Retorna erro se o cliente ja tiver sido encerrado explicitamente (`disconnect`).
    pub fn recriar_pool(&self) -> Result<Client, String> {
        if self.encerrado.load(Ordering::Acquire) {
            return Err("Conexao com o Telegram encerrada.".to_string());
        }
        let mut g = self
            .pool
            .write()
            .map_err(|_| "Lock do pool MTProto envenenado.".to_string())?;
        if self.encerrado.load(Ordering::Acquire) {
            return Err("Conexao com o Telegram encerrada.".to_string());
        }
        let novo = PoolAtivo::iniciar(&self.session, self.api_id, &self.login_token_notify);
        let antigo = std::mem::replace(&mut *g, novo);
        antigo.encerrar();
        Ok(g.client.clone())
    }

    async fn invocar_resiliente<R>(
        &self,
        req: &R,
        timeout_seg: u64,
    ) -> Result<R::Return, InvocationError>
    where
        R: tl::RemoteCall,
    {
        for tentativa in 0..2 {
            let cli = self.client_ativo();
            let res = match timeout(Duration::from_secs(timeout_seg), cli.invoke(req)).await {
                Ok(r) => r,
                Err(_) => return Err(InvocationError::Dropped("timeout")),
            };
            match res {
                Err(InvocationError::Dropped(_))
                    if tentativa == 0 && !self.encerrado.load(Ordering::Acquire) =>
                {
                    let _ = self.recriar_pool();
                }
                outro => return outro,
            }
        }
        Err(InvocationError::Dropped("pool indisponivel"))
    }

    async fn invocar_dc_resiliente<R>(
        &self,
        dc_id: i32,
        req: &R,
        timeout_seg: u64,
    ) -> Result<R::Return, InvocationError>
    where
        R: tl::RemoteCall,
    {
        for tentativa in 0..2 {
            let cli = self.client_ativo();
            let res = match timeout(
                Duration::from_secs(timeout_seg),
                cli.invoke_in_dc(dc_id, req),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => return Err(InvocationError::Dropped("timeout")),
            };
            match res {
                Err(InvocationError::Dropped(_))
                    if tentativa == 0 && !self.encerrado.load(Ordering::Acquire) =>
                {
                    let _ = self.recriar_pool();
                }
                outro => return outro,
            }
        }
        Err(InvocationError::Dropped("pool indisponivel"))
    }

    /// Exporta a sessao atual em JSON para persistencia cifrada.
    ///
    /// # Errors
    /// Retorna erro se a serializacao da sessao falhar.
    pub fn exportar_sessao(&self) -> Result<String, String> {
        self.session.exportar_json()
    }

    /// Retorna o canal principal configurado, se houver.
    #[must_use]
    pub fn canal_principal(&self) -> Option<CanalConfig> {
        self.peer.read().ok().and_then(|g| g.clone())
    }

    /// Define a chave-mestra AES-256 para leitura/escrita cifrada.
    pub fn definir_chave_cifra(&self, chave: Option<[u8; 32]>) {
        if let Ok(mut g) = self.chave_cifra.write() {
            *g = chave;
        }
    }

    /// Le a chave-mestra AES-256 ativa.
    #[must_use]
    pub fn chave_cifra(&self) -> Option<[u8; 32]> {
        self.chave_cifra.read().ok().and_then(|g| *g)
    }

    /// Retorna informacoes do cache de previas.
    #[must_use]
    pub fn info_previas(&self) -> Option<InfoPrevias> {
        self.previas
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.info()))
    }

    /// Limpa o cache de previas e miniaturas em disco e memoria.
    pub fn limpar_previas(&self) {
        if let Ok(g) = self.previas.read() {
            if let Some(p) = g.as_ref() {
                p.limpar();
            }
        }
        if let Ok(mut m) = self.thumb_mem.lock() {
            m.clear();
        }
        if let Ok(g) = self.thumb_dir.read() {
            if let Some(dir) = g.as_ref() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    /// Reconfigura a pasta/limite de previas sem reconectar.
    pub fn configurar_previas(&self, dir: Option<PathBuf>, limite_bytes: u64) {
        if let Ok(mut td) = self.thumb_dir.write() {
            *td = dir
                .as_ref()
                .and_then(|d| d.parent().map(|p| p.join("thumbs")));
        }
        if let Ok(mut g) = self.previas.write() {
            if limite_bytes == 0 {
                if let Some(p) = g.as_ref() {
                    p.limpar();
                }
                *g = None;
                return;
            }
            if let Some(nova_dir) = dir {
                match g.as_ref() {
                    Some(atual) if atual.dir == nova_dir => atual.definir_limite(limite_bytes),
                    _ => *g = Some(Arc::new(Previas::abrir(nova_dir, limite_bytes))),
                }
            }
        }
    }

    /// Verifica se a sessao esta ativa. `Ok(false)` = sessao revogada; `Err` = rede.
    ///
    /// # Errors
    /// Retorna erro quando ha falha de rede ou tempo esgotado.
    pub async fn sessao_valida(&self) -> Result<bool, String> {
        match self
            .invocar_resiliente(&tl::functions::updates::GetState {}, 25)
            .await
        {
            Ok(_) => Ok(true),
            Err(InvocationError::Rpc(rpc)) if rpc.code == 401 => Ok(false),
            Err(InvocationError::Dropped("timeout")) => {
                Err("Tempo esgotado ao validar sessao no Telegram.".to_string())
            }
            Err(e) => Err(traduzir_erro_tg(&e.to_string())),
        }
    }

    /// Dados do usuario autenticado.
    ///
    /// # Errors
    /// Retorna erro se a chamada ao Telegram falhar.
    pub async fn me(&self) -> Result<UsuarioTg, String> {
        let mut ultimo_err = String::new();
        for tentativa in 0..2 {
            let cli = self.client_ativo();
            match timeout(Duration::from_secs(30), cli.get_me()).await {
                Ok(Ok(u)) => {
                    let nome = match (u.first_name(), u.last_name()) {
                        (Some(f), Some(l)) if !l.is_empty() => format!("{f} {l}"),
                        (Some(f), _) => f.to_string(),
                        _ => String::new(),
                    };
                    return Ok(UsuarioTg {
                        id: u.id().bare_id_unchecked().to_string(),
                        name: nome,
                        username: u.username().unwrap_or_default().to_string(),
                        phone: u.phone().unwrap_or_default().to_string(),
                    });
                }
                Ok(Err(InvocationError::Dropped(_)))
                    if tentativa == 0 && !self.encerrado.load(Ordering::Acquire) =>
                {
                    let _ = self.recriar_pool();
                }
                Ok(Err(e)) => {
                    ultimo_err = traduzir_erro_tg(&e.to_string());
                    break;
                }
                Err(_) => {
                    ultimo_err = "Tempo esgotado ao consultar conta no Telegram.".to_string();
                    break;
                }
            }
        }
        Err(ultimo_err)
    }

    /// Envia codigo de login para o telefone informado.
    ///
    /// # Errors
    /// Retorna erro se o telefone for invalido ou o Telegram rejeitar.
    pub async fn send_code(&self, phone: &str) -> Result<bool, String> {
        let normalizado = normaliza_telefone(phone)?;
        let cli = self.client_ativo();
        let token = timeout(
            Duration::from_secs(30),
            cli.request_login_code(&normalizado, &self.api_hash),
        )
        .await
        .map_err(|_| "Tempo esgotado ao solicitar codigo no Telegram.".to_string())?
        .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        *self.login_token.lock().await = Some(token);
        Ok(true)
    }

    /// Conclui o login com o codigo recebido. Retorna `true` se exigir senha 2FA.
    ///
    /// # Errors
    /// Retorna erro se nenhum codigo foi pedido, o codigo for invalido ou falhar na rede.
    pub async fn sign_in(&self, code: &str) -> Result<bool, String> {
        let codigo = code.trim();
        if codigo.is_empty() {
            return Err("Digite o codigo recebido.".to_string());
        }
        let guard = self.login_token.lock().await;
        let Some(token) = guard.as_ref() else {
            return Err("Peca o codigo primeiro.".to_string());
        };
        let cli = self.client_ativo();
        match cli.sign_in(token, codigo).await {
            Ok(_) => Ok(false),
            Err(SignInError::PasswordRequired(pw_tok)) => {
                *self.password_token.lock().await = Some(pw_tok);
                Ok(true)
            }
            Err(SignInError::InvalidCode) => Err("Codigo incorreto.".to_string()),
            Err(SignInError::SignUpRequired) => Err(
                "Esse numero nao tem conta no Telegram. Crie a conta no app do Telegram primeiro."
                    .to_string(),
            ),
            Err(SignInError::InvalidPassword(_)) => {
                Err("Senha de verificacao em duas etapas incorreta.".to_string())
            }
            Err(SignInError::Other(e)) => Err(traduzir_erro_tg(&e.to_string())),
        }
    }

    /// Valida a senha 2FA (SRP) da conta.
    ///
    /// # Errors
    /// Retorna erro se a senha estiver incorreta ou a chamada falhar.
    pub async fn check_password(&self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return Err("Digite a senha da verificacao em duas etapas.".to_string());
        }
        let mut token_opt = self.password_token.lock().await.take();
        if token_opt.is_none() {
            let pwd = self
                .invocar_resiliente(&tl::functions::account::GetPassword {}, 25)
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
            token_opt = Some(PasswordToken::new(pwd.into()));
        }
        let Some(pw_tok) = token_opt else {
            return Err("Falha ao obter parametros 2FA.".to_string());
        };
        let cli = self.client_ativo();
        match cli.check_password(pw_tok, password.as_bytes()).await {
            Ok(_) => Ok(()),
            Err(SignInError::InvalidPassword(novo_tok)) => {
                *self.password_token.lock().await = Some(novo_tok);
                Err("Senha de verificacao em duas etapas incorreta.".to_string())
            }
            Err(e) => Err(traduzir_erro_tg(&e.to_string())),
        }
    }

    /// Executa login por QR Code (`auth.exportLoginToken` + `UpdateLoginToken`).
    ///
    /// # Errors
    /// Retorna erro em falhas de protocolo ou rede.
    pub async fn qr_login<F>(
        &self,
        mut on_qr: F,
        cancelado: Arc<AtomicBool>,
        cancel_notify: Arc<Notify>,
    ) -> Result<ResultadoQr, String>
    where
        F: FnMut(String, u64) + Send,
    {
        for _ in 0..MAX_CICLOS_QR {
            if cancelado.load(Ordering::Acquire) || self.encerrado.load(Ordering::Acquire) {
                return Ok(ResultadoQr::Cancelado);
            }
            let req = tl::functions::auth::ExportLoginToken {
                api_id: self.api_id,
                api_hash: self.api_hash.clone(),
                except_ids: Vec::new(),
            };
            let resp = match self.invocar_resiliente(&req, 25).await {
                Ok(r) => r,
                Err(_)
                    if cancelado.load(Ordering::Acquire)
                        || self.encerrado.load(Ordering::Acquire) =>
                {
                    return Ok(ResultadoQr::Cancelado);
                }
                Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                    self.preparar_token_2fa().await?;
                    return Ok(ResultadoQr::PrecisaSenha);
                }
                Err(InvocationError::Dropped("timeout")) => {
                    return Err("Tempo esgotado ao gerar QR Code no Telegram.".to_string());
                }
                Err(e) => return Err(traduzir_erro_tg(&e.to_string())),
            };
            match self.tratar_login_token(resp).await? {
                EstadoQrPasso::Concluido => return Ok(ResultadoQr::Logado),
                EstadoQrPasso::PrecisaSenha => return Ok(ResultadoQr::PrecisaSenha),
                EstadoQrPasso::Aguardar { token, expires } => {
                    let url = format!("tg://login?token={}", B64_URL.encode(&token));
                    let data_url = gerar_qr_data_url(&url)?;
                    let exp_ms = u64::try_from(expires).unwrap_or(0).saturating_mul(1000);
                    on_qr(data_url, exp_ms);
                    let espera_ms = calcular_espera_qr_ms(exp_ms);
                    tokio::select! {
                        () = self.login_token_notify.notified() => {}
                        () = cancel_notify.notified() => return Ok(ResultadoQr::Cancelado),
                        () = tokio::time::sleep(Duration::from_millis(espera_ms)) => {}
                    }
                }
            }
        }
        Err("Tempo limite de login por QR Code atingido.".to_string())
    }

    async fn preparar_token_2fa(&self) -> Result<(), String> {
        let pwd = self
            .invocar_resiliente(&tl::functions::account::GetPassword {}, 25)
            .await
            .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        *self.password_token.lock().await = Some(PasswordToken::new(pwd.into()));
        Ok(())
    }

    async fn tratar_login_token(
        &self,
        resp: tl::enums::auth::LoginToken,
    ) -> Result<EstadoQrPasso, String> {
        match resp {
            tl::enums::auth::LoginToken::Success(_) => Ok(EstadoQrPasso::Concluido),
            tl::enums::auth::LoginToken::Token(tok) => Ok(EstadoQrPasso::Aguardar {
                token: tok.token,
                expires: tok.expires,
            }),
            tl::enums::auth::LoginToken::MigrateTo(mig) => {
                self.session
                    .set_home_dc_id(mig.dc_id)
                    .await
                    .map_err(|e| e.to_string())?;
                let imp = self
                    .invocar_dc_resiliente(
                        mig.dc_id,
                        &tl::functions::auth::ImportLoginToken { token: mig.token },
                        25,
                    )
                    .await;
                match imp {
                    Ok(tl::enums::auth::LoginToken::Success(_)) => Ok(EstadoQrPasso::Concluido),
                    Ok(tl::enums::auth::LoginToken::Token(tok)) => Ok(EstadoQrPasso::Aguardar {
                        token: tok.token,
                        expires: tok.expires,
                    }),
                    Ok(tl::enums::auth::LoginToken::MigrateTo(_)) => {
                        Err("Migracao repetida de datacenter no login QR.".to_string())
                    }
                    Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                        self.preparar_token_2fa().await?;
                        Ok(EstadoQrPasso::PrecisaSenha)
                    }
                    Err(e) => Err(traduzir_erro_tg(&e.to_string())),
                }
            }
        }
    }

    /// Encerra a sessao no servidor do Telegram.
    pub async fn logout(&self) {
        let cli = self.client_ativo();
        let _ = timeout(Duration::from_secs(10), cli.sign_out()).await;
    }

    /// Fecha todas as conexoes e tarefas de fundo de forma definitiva.
    pub fn disconnect(&self) {
        self.encerrado.store(true, Ordering::Release);
        if let Ok(g) = self.pool.read() {
            g.encerrar();
        }
    }

    /// Garante a existencia do canal tecnico `InfinityDisk Logs` (`#infinitydisk-v1`).
    /// Migracao automatica: se existir um canal antigo chamado `InfinityDisk` com `#infinitydisk-v1`
    /// (ou salvo em `config.channel`), preserva o ID e renomeia para `InfinityDisk Logs`.
    ///
    /// # Errors
    /// Retorna erro se nao conseguir validar, procurar ou criar o canal no Telegram.
    pub async fn ensure_channel(
        &self,
        saved: Option<&CanalConfig>,
    ) -> Result<(CanalConfig, bool), String> {
        if let Some(cfg) = saved {
            if self.validar_canal_salvo(cfg).await {
                let mut migrado = cfg.clone();
                if migrado.title != CHANNEL_TITLE {
                    let chat_ref = ChatRef {
                        kind: "channel".to_string(),
                        id: Some(migrado.id.clone()),
                        hash: Some(migrado.hash.clone()),
                    };
                    if self.renomear_canal(&chat_ref, CHANNEL_TITLE).await.is_ok() {
                        migrado.title = CHANNEL_TITLE.to_string();
                    }
                }
                if let Ok(mut g) = self.peer.write() {
                    *g = Some(migrado.clone());
                }
                return Ok((migrado, false));
            }
        }
        if let Some(mut encontrado) = self.procurar_canal_principal().await? {
            if encontrado.title != CHANNEL_TITLE {
                let chat_ref = ChatRef {
                    kind: "channel".to_string(),
                    id: Some(encontrado.id.clone()),
                    hash: Some(encontrado.hash.clone()),
                };
                if self.renomear_canal(&chat_ref, CHANNEL_TITLE).await.is_ok() {
                    encontrado.title = CHANNEL_TITLE.to_string();
                }
            }
            if let Ok(mut g) = self.peer.write() {
                *g = Some(encontrado.clone());
            }
            return Ok((encontrado, false));
        }
        let criado = self
            .criar_canal_interno(
                CHANNEL_TITLE,
                &format!(
                    "Canal tecnico do InfinityDisk (indice fixado e logs). Nao apague as mensagens daqui. {CHANNEL_MARK}"
                ),
            )
            .await?;
        let cfg = CanalConfig {
            id: criado.id.unwrap_or_default(),
            hash: criado.hash.unwrap_or_default(),
            title: CHANNEL_TITLE.to_string(),
        };
        if let Ok(mut g) = self.peer.write() {
            *g = Some(cfg.clone());
        }
        Ok((cfg, true))
    }

    /// Garante a existencia do canal de uso `InfinityDisk` (caixa de entrada livre -> `/InfinityDisk/`).
    ///
    /// # Errors
    /// Retorna erro se nao conseguir localizar nem criar o canal de uso no Telegram.
    pub async fn ensure_inbox_channel(&self) -> Result<(ChatRef, bool), String> {
        let canais = self.meus_canais().await?;
        if let Some(ex) = canais
            .into_iter()
            .find(|c| c.title.eq_ignore_ascii_case(INBOX_CHANNEL_TITLE))
        {
            return Ok((
                ChatRef {
                    kind: "channel".to_string(),
                    id: Some(ex.id),
                    hash: Some(ex.hash),
                },
                false,
            ));
        }
        let criado = self
            .criar_canal_interno(
                INBOX_CHANNEL_TITLE,
                &format!(
                    "Caixa de entrada do InfinityDisk. Arquivos enviados aqui aparecem em /InfinityDisk/ no computador. {INBOX_CHANNEL_MARK} #infinitydisk-pasta"
                ),
            )
            .await?;
        Ok((criado, true))
    }

    async fn validar_canal_salvo(&self, cfg: &CanalConfig) -> bool {
        let (Ok(id), Ok(hash)) = (cfg.id.parse::<i64>(), cfg.hash.parse::<i64>()) else {
            return false;
        };
        let req = tl::functions::channels::GetChannels {
            id: vec![tl::enums::InputChannel::Channel(tl::types::InputChannel {
                channel_id: id,
                access_hash: hash,
            })],
        };
        self.invocar_resiliente(&req, 20).await.is_ok()
    }

    async fn procurar_canal_principal(&self) -> Result<Option<CanalConfig>, String> {
        let cli = self.client_ativo();
        let mut dialogs = cli.iter_dialogs();
        for _ in 0..MAX_DIALOGS {
            let Some(d) = dialogs
                .next()
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?
            else {
                break;
            };
            let grammers_client::peer::Peer::Channel(ch) = d.peer() else {
                continue;
            };
            let raw = &ch.raw;
            if !raw.creator || (raw.title != CHANNEL_TITLE && raw.title != INBOX_CHANNEL_TITLE) {
                continue;
            }
            let hash = raw.access_hash.unwrap_or(0);
            let full_req = tl::functions::channels::GetFullChannel {
                channel: tl::enums::InputChannel::Channel(tl::types::InputChannel {
                    channel_id: raw.id,
                    access_hash: hash,
                }),
            };
            if let Ok(tl::enums::messages::ChatFull::Full(cf)) =
                self.invocar_resiliente(&full_req, 20).await
            {
                if cf.full_chat.about().contains(CHANNEL_MARK) {
                    return Ok(Some(CanalConfig {
                        id: raw.id.to_string(),
                        hash: hash.to_string(),
                        title: raw.title.clone(),
                    }));
                }
            }
        }
        Ok(None)
    }

    async fn criar_canal_interno(&self, titulo: &str, sobre: &str) -> Result<ChatRef, String> {
        self.criar_destino(titulo, sobre, false).await
    }

    async fn criar_destino(
        &self,
        titulo: &str,
        sobre: &str,
        grupo: bool,
    ) -> Result<ChatRef, String> {
        let titulo_limpo: String = titulo.chars().take(128).collect();
        let req = tl::functions::channels::CreateChannel {
            broadcast: !grupo,
            megagroup: grupo,
            for_import: false,
            forum: false,
            title: titulo_limpo,
            about: sobre.to_string(),
            geo_point: None,
            address: None,
            ttl_period: None,
        };
        let upd = self
            .invocar_resiliente(&req, 30)
            .await
            .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        extrair_canal_criado(&upd)
            .ok_or_else(|| "Telegram nao retornou o canal criado.".to_string())
    }

    /// Cria um canal privado vinculado a uma pasta da raiz.
    ///
    /// # Errors
    /// Retorna erro se o Telegram recusar a criacao do canal.
    pub async fn criar_canal(&self, titulo: &str) -> Result<ChatRef, String> {
        self.criar_canal_interno(
            titulo,
            "Pasta da unidade InfinityDisk. O que voce enviar aqui aparece na pasta do computador. #infinitydisk-pasta",
        )
        .await
    }

    /// Apaga permanentemente um canal privado e todas as suas mensagens no Telegram (`channels.deleteChannel`).
    ///
    /// # Errors
    /// Retorna erro se a referencia for invalida ou o Telegram recusar a exclusao.
    pub async fn apagar_canal(&self, chat_ref: &ChatRef) -> Result<(), String> {
        let canal = input_channel_de(chat_ref)?;
        let req = tl::functions::channels::DeleteChannel { channel: canal };
        match self.invocar_resiliente(&req, 25).await {
            Ok(_) => Ok(()),
            Err(InvocationError::Dropped("timeout")) => {
                Err("Tempo esgotado ao apagar canal no Telegram.".to_string())
            }
            Err(e) => {
                let txt = e.to_string();
                if txt.contains("CHANNEL_INVALID") || txt.contains("CHANNEL_PRIVATE") {
                    Ok(())
                } else {
                    Err(traduzir_erro_tg(&txt))
                }
            }
        }
    }

    /// Renomeia um canal privado existente.
    ///
    /// # Errors
    /// Retorna erro se a referencia for invalida ou a chamada falhar.
    pub async fn renomear_canal(&self, chat_ref: &ChatRef, titulo: &str) -> Result<(), String> {
        let canal = input_channel_de(chat_ref)?;
        let req = tl::functions::channels::EditTitle {
            channel: canal,
            title: titulo.chars().take(128).collect(),
        };
        let _ = self
            .invocar_resiliente(&req, 20)
            .await
            .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        Ok(())
    }

    /// Verifica se o canal ainda existe e o usuario nao saiu dele.
    pub async fn canal_existe(&self, chat_ref: &ChatRef) -> bool {
        let Ok(canal) = input_channel_de(chat_ref) else {
            return false;
        };
        let req = tl::functions::channels::GetChannels { id: vec![canal] };
        match self.invocar_resiliente(&req, 20).await {
            Ok(tl::enums::messages::Chats::Chats(c)) => {
                matches!(
                    c.chats.first(),
                    Some(tl::enums::Chat::Channel(ch)) if !ch.left
                )
            }
            Ok(tl::enums::messages::Chats::Slice(c)) => {
                matches!(
                    c.chats.first(),
                    Some(tl::enums::Chat::Channel(ch)) if !ch.left
                )
            }
            Err(e) => {
                let txt = e.to_string();
                !(txt.contains("CHANNEL_INVALID")
                    || txt.contains("CHANNEL_PRIVATE")
                    || txt.contains("CHANNEL_PUBLIC_GROUP_NA"))
            }
        }
    }

    /// Lista todos os canais privados criados pelo usuario (exceto o canal principal).
    ///
    /// # Errors
    /// Retorna erro se a listagem de dialogos falhar.
    pub async fn meus_canais(&self) -> Result<Vec<CanalPrivadoTg>, String> {
        let principal_id = self.canal_principal().map(|c| c.id);
        let mut lista = Vec::new();
        let cli = self.client_ativo();
        let mut dialogs = cli.iter_dialogs();
        for _ in 0..MAX_DIALOGS {
            let Some(d) = dialogs
                .next()
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?
            else {
                break;
            };
            let grammers_client::peer::Peer::Channel(ch) = d.peer() else {
                continue;
            };
            let raw = &ch.raw;
            if !raw.broadcast || !raw.creator || raw.username.is_some() || raw.left {
                continue;
            }
            let id_str = raw.id.to_string();
            if principal_id.as_deref() == Some(id_str.as_str()) {
                continue;
            }
            lista.push(CanalPrivadoTg {
                id: id_str,
                hash: raw.access_hash.unwrap_or(0).to_string(),
                title: if raw.title.is_empty() {
                    "Canal".to_string()
                } else {
                    raw.title.clone()
                },
            });
        }
        Ok(lista)
    }

    /// Lista Mensagens Salvas, canais e grupos da conta (exceto o canal principal).
    ///
    /// # Errors
    /// Retorna erro se a listagem falhar.
    pub async fn listar_conversas(&self) -> Result<Vec<ConversaTg>, String> {
        let principal_id = self.canal_principal().map(|c| c.id);
        let mut lista = vec![ConversaTg {
            key: "self".to_string(),
            title: "Mensagens Salvas".to_string(),
            kind: "salvas".to_string(),
            chat_ref: ChatRef {
                kind: "self".to_string(),
                id: None,
                hash: None,
            },
            acesso: FlagsAcesso {
                criador: true,
                admin: true,
                privado: true,
            },
            sync: FlagsSync::default(),
        }];
        let cli = self.client_ativo();
        let mut dialogs = cli.iter_dialogs();
        for _ in 0..MAX_DIALOGS {
            let Some(d) = dialogs
                .next()
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?
            else {
                break;
            };
            if let Some(conv) = converter_dialogo_conversa(d.peer(), principal_id.as_deref()) {
                lista.push(conv);
            }
        }
        Ok(lista)
    }

    /// Apaga mensagens (apenas em canais do `InfinityDisk`, em lotes de 100).
    ///
    /// # Errors
    /// Retorna erro se o canal principal nao estiver pronto ou o Telegram rejeitar.
    pub async fn delete_messages(
        &self,
        ids: &[i64],
        chat_ref: Option<&ChatRef>,
    ) -> Result<(), String> {
        if let Some(r) = chat_ref {
            if r.kind != "channel" {
                return Ok(());
            }
        }
        let canal = match chat_ref {
            Some(r) => input_channel_de(r)?,
            None => self.canal_principal_input_channel()?,
        };
        let mut unicos: Vec<i32> = ids.iter().filter_map(|&x| i32::try_from(x).ok()).collect();
        unicos.sort_unstable();
        unicos.dedup();
        let pre = prefixo_cache(chat_ref);
        for lote in unicos.chunks(100) {
            let req = tl::functions::channels::DeleteMessages {
                channel: canal.clone(),
                id: lote.to_vec(),
            };
            let _ = self
                .invocar_resiliente(&req, 25)
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
            if let Ok(mut cache) = self.loc_cache.lock() {
                for id in lote {
                    cache.remove(&format!("{pre}:{id}"));
                }
            }
        }
        Ok(())
    }

    /// Encaminha mensagens entre canais sem reenviar os arquivos.
    ///
    /// # Errors
    /// Retorna erro se algum peer for invalido ou o encaminhamento falhar.
    pub async fn encaminhar(
        &self,
        de: Option<&ChatRef>,
        ids: &[i64],
        para: &ChatRef,
    ) -> Result<Vec<Option<i64>>, String> {
        let from_peer = self.peer_ref_de(de)?;
        let to_peer = self.peer_ref_de(Some(para))?;
        let ids_i32: Vec<i32> = ids
            .iter()
            .map(|&x| i32::try_from(x).map_err(|_| format!("msgId fora do limite i32: {x}")))
            .collect::<Result<Vec<_>, _>>()?;
        let cli = self.client_ativo();
        let msgs = timeout(
            Duration::from_secs(30),
            cli.forward_messages(to_peer, &ids_i32, from_peer),
        )
        .await
        .map_err(|_| "Tempo esgotado ao encaminhar mensagens.".to_string())?
        .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        Ok(msgs
            .into_iter()
            .map(|opt| opt.map(|m| i64::from(m.id())))
            .collect())
    }

    /// Verifica quais mensagens ainda existem com midia no canal informado.
    ///
    /// # Errors
    /// Retorna erro se a consulta ao Telegram falhar.
    pub async fn mensagens_existem(
        &self,
        chat_ref: &ChatRef,
        ids: &[i64],
    ) -> Result<Vec<bool>, String> {
        let peer = self.peer_ref_de(Some(chat_ref))?;
        let ids_i32: Vec<i32> = ids.iter().map(|&x| i32::try_from(x).unwrap_or(0)).collect();
        let cli = self.client_ativo();
        let msgs = timeout(
            Duration::from_secs(25),
            cli.get_messages_by_id(peer, &ids_i32),
        )
        .await
        .map_err(|_| "Tempo esgotado ao conferir mensagens.".to_string())?
        .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        Ok(msgs
            .into_iter()
            .map(|opt| opt.is_some_and(|m| m.media().is_some()))
            .collect())
    }

    /// Varre mensagens com arquivo de um canal com `id > min_id`.
    ///
    /// # Errors
    /// Retorna erro se a iteracao falhar.
    pub async fn varrer_canal(
        &self,
        chat_ref: &ChatRef,
        min_id: i64,
    ) -> Result<Vec<MensagemMidia>, String> {
        let peer = self.peer_ref_de(Some(chat_ref))?;
        let cli = self.client_ativo();
        let mut iter = cli.iter_messages(peer);
        let mut saida = Vec::new();
        for _ in 0..MAX_MENSAGENS_VARREDURA {
            let Some(msg) = iter
                .next()
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?
            else {
                break;
            };
            let mid = i64::from(msg.id());
            if mid <= min_id {
                break;
            }
            if let Some(info) = extrair_info_midia(&msg) {
                saida.push(MensagemMidia {
                    id: mid,
                    date_sec: msg.date().as_second(),
                    caption: msg.text().to_string(),
                    info,
                });
            }
        }
        Ok(saida)
    }

    /// Varre fotos, videos, documentos e musicas de uma conversa com `id > min_id`.
    ///
    /// # Errors
    /// Retorna erro se a busca no Telegram falhar.
    pub async fn varrer_midia(
        &self,
        chat_ref: &ChatRef,
        min_id: i64,
    ) -> Result<Vec<MensagemMidia>, String> {
        let peer = self.peer_ref_de(Some(chat_ref))?;
        let filtros = [
            tl::enums::MessagesFilter::InputMessagesFilterPhotoVideo,
            tl::enums::MessagesFilter::InputMessagesFilterDocument,
            tl::enums::MessagesFilter::InputMessagesFilterMusic,
        ];
        let mut vistos = HashSet::new();
        let mut saida = Vec::new();
        let cli = self.client_ativo();
        for filtro in filtros {
            let mut iter = cli.search_messages(peer).filter(filtro);
            for _ in 0..MAX_MENSAGENS_VARREDURA {
                let Some(msg) = iter
                    .next()
                    .await
                    .map_err(|e| traduzir_erro_tg(&e.to_string()))?
                else {
                    break;
                };
                let mid = i64::from(msg.id());
                if mid <= min_id {
                    break;
                }
                if !vistos.insert(mid) {
                    continue;
                }
                if let Some(info) = extrair_info_midia(&msg) {
                    saida.push(MensagemMidia {
                        id: mid,
                        date_sec: msg.date().as_second(),
                        caption: msg.text().to_string(),
                        info,
                    });
                }
            }
        }
        Ok(saida)
    }

    /// Le um intervalo de bytes `[start, end]` inclusivo de uma `Parte`, usando cache,
    /// decifragem AES-256-CTR no lugar e paralelismo de ate 4 blocos em leituras grandes.
    ///
    /// # Errors
    /// Retorna erro se faltar senha de criptografia, mensagem nao existir ou download falhar.
    pub async fn read_range(&self, part: &Parte, start: u64, end: u64) -> Result<Vec<u8>, String> {
        if end < start {
            return Ok(Vec::new());
        }
        let chave = self.chave_para_parte(part)?;
        let primeiro = (start / CHUNK_DOWNLOAD) * CHUNK_DOWNLOAD;
        let mut offsets = Vec::new();
        let mut off = primeiro;
        while off <= end {
            if offsets.len() >= 8192 {
                return Err("Leitura excedeu teto maximo de blocos por requisicao.".to_string());
            }
            offsets.push(off);
            off = off.saturating_add(CHUNK_DOWNLOAD);
        }
        let len_esperado = usize::try_from(end - start + 1)
            .map_err(|_| "Intervalo de leitura muito grande.".to_string())?;
        let mut saida = Vec::with_capacity(len_esperado);
        for lote in offsets.chunks(DOWN_PARALELO) {
            let blocos = self.ler_lote_blocos(part, lote).await?;
            for (offset, mut bruto) in blocos {
                if bruto.is_empty() {
                    return Ok(saida);
                }
                if let (Some(iv), Some(k)) = (&part.cx, chave) {
                    aplicar_ctr_em_lugar(&k, iv, offset, &mut bruto)?;
                }
                let s = usize::try_from(start.saturating_sub(offset)).unwrap_or(0);
                let e_inc = usize::try_from((end - offset) + 1)
                    .unwrap_or(bruto.len())
                    .min(bruto.len());
                if s < e_inc {
                    saida.extend_from_slice(&bruto[s..e_inc]);
                }
                if (bruto.len() as u64) < CHUNK_DOWNLOAD {
                    return Ok(saida);
                }
            }
        }
        Ok(saida)
    }

    async fn ler_lote_blocos(
        &self,
        part: &Parte,
        offsets: &[u64],
    ) -> Result<Vec<(u64, Vec<u8>)>, String> {
        if offsets.len() == 1 {
            let o = offsets[0];
            let b = self.ler_bloco_com_cache(part, o).await?;
            return Ok(vec![(o, b)]);
        }
        let mut resultados = Vec::with_capacity(offsets.len());
        let futs = offsets.iter().map(|&o| async move {
            Ok::<_, String>((o, self.ler_bloco_com_cache(part, o).await?))
        });
        for item in futures_util::future::try_join_all(futs).await? {
            resultados.push(item);
        }
        Ok(resultados)
    }

    fn chave_para_parte(&self, part: &Parte) -> Result<Option<[u8; 32]>, String> {
        if part.cx.is_none() {
            return Ok(None);
        }
        self.chave_cifra()
            .ok_or_else(|| {
                "Este arquivo esta cifrado. Digite a senha de criptografia em Opcoes para abrir."
                    .to_string()
            })
            .map(Some)
    }

    async fn ler_bloco_com_cache(&self, part: &Parte, offset: u64) -> Result<Vec<u8>, String> {
        let chave_prev = chave_previa(part);
        let prev = self.previas.read().ok().and_then(|g| g.clone());
        if let Some(ref p) = prev {
            if let Some(hit) = p.ler(&chave_prev, offset) {
                return Ok(hit);
            }
        }
        let buf = self.baixar_bloco_tg(part, offset).await?;
        if let Some(ref p) = prev {
            if eh_bloco_cacheavel(part, offset) {
                p.gravar(&chave_prev, offset, &buf);
            }
        }
        Ok(buf)
    }

    async fn baixar_bloco_tg(&self, part: &Parte, offset: u64) -> Result<Vec<u8>, String> {
        let mut dc_override: Option<i32> = None;
        let mut forcar_refresh = false;
        let limit = i32::try_from(CHUNK_DOWNLOAD).unwrap_or(512 * 1024);
        let offset_i64 =
            i64::try_from(offset).map_err(|_| "Offset de download excede i64.".to_string())?;
        for tentativa in 0..MAX_TENTATIVAS_REDE {
            let loc = self.resolver_localizacao(part, forcar_refresh).await?;
            forcar_refresh = false;
            let dc = dc_override.unwrap_or(loc.dc_id);
            let req = tl::functions::upload::GetFile {
                precise: false,
                cdn_supported: false,
                location: loc.location,
                offset: offset_i64,
                limit,
            };
            match self.invocar_dc_resiliente(dc, &req, TIMEOUT_RPC_SEG).await {
                Ok(tl::enums::upload::File::File(f)) => return Ok(f.bytes),
                Ok(tl::enums::upload::File::CdnRedirect(_)) => {
                    return Err(
                        "Redirecionamento CDN nao suportado para leitura direta.".to_string()
                    );
                }
                Err(InvocationError::Rpc(rpc)) if rpc.name.starts_with("FILE_REFERENCE") => {
                    forcar_refresh = true;
                }
                Err(InvocationError::Rpc(rpc)) if rpc.code == 303 => {
                    if let Some(novo_dc) = rpc.value.and_then(|v| i32::try_from(v).ok()) {
                        self.copiar_auth_dc(novo_dc).await?;
                        dc_override = Some(novo_dc);
                    }
                }
                Err(InvocationError::Rpc(rpc)) if rpc.code == 420 => {
                    let espera = u64::from(rpc.value.unwrap_or(2)).min(30);
                    tokio::time::sleep(Duration::from_secs(espera)).await;
                }
                Err(e) => {
                    if tentativa + 1 >= MAX_TENTATIVAS_REDE {
                        return Err(traduzir_erro_tg(&e.to_string()));
                    }
                    tokio::time::sleep(Duration::from_millis(500 * (tentativa as u64 + 1))).await;
                }
            }
        }
        Err("Falha ao baixar trecho apos tentativas maximas.".to_string())
    }

    async fn copiar_auth_dc(&self, target_dc: i32) -> Result<(), String> {
        let home = self.session.home_dc_id().map_err(|e| e.to_string())?;
        if target_dc == home {
            return Ok(());
        }
        let tl::enums::auth::ExportedAuthorization::Authorization(exp) = self
            .invocar_resiliente(
                &tl::functions::auth::ExportAuthorization { dc_id: target_dc },
                25,
            )
            .await
            .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        let _ = self
            .invocar_dc_resiliente(
                target_dc,
                &tl::functions::auth::ImportAuthorization {
                    id: exp.id,
                    bytes: exp.bytes,
                },
                25,
            )
            .await
            .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        Ok(())
    }

    async fn resolver_localizacao(
        &self,
        part: &Parte,
        forcar_refresh: bool,
    ) -> Result<LocalizacaoCache, String> {
        let ck = format!("{}:{}", prefixo_cache(part.chat.as_ref()), part.msg_id);
        if !forcar_refresh {
            if let Ok(g) = self.loc_cache.lock() {
                if let Some(hit) = g.get(&ck) {
                    if hit.atualizado_em.elapsed().as_secs() < TTL_MSG_CACHE_SEG {
                        return Ok(hit.clone());
                    }
                }
            }
        }
        let peer = self.peer_ref_de(part.chat.as_ref())?;
        let msg_id =
            i32::try_from(part.msg_id).map_err(|_| format!("msg_id invalido: {}", part.msg_id))?;
        let cli = self.client_ativo();
        let msgs = timeout(
            Duration::from_secs(25),
            cli.get_messages_by_id(peer, &[msg_id]),
        )
        .await
        .map_err(|_| "Tempo esgotado ao consultar mensagem no Telegram.".to_string())?
        .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        let Some(Some(msg)) = msgs.into_iter().next() else {
            return Err(format!(
                "Mensagem {} nao encontrada (foi apagada no Telegram?)",
                part.msg_id
            ));
        };
        let loc = extrair_localizacao_msg(&msg, part.thumb.as_deref())?;
        if let Ok(mut g) = self.loc_cache.lock() {
            if g.len() >= MAX_MSG_CACHE {
                g.clear();
            }
            g.insert(ck, loc.clone());
        }
        Ok(loc)
    }

    /// Obtem miniatura leve (ou imagem pequena em cache) para exibicao na lista expandida de pastas.
    /// Usa semaforo de 4 permissoes para nunca saturar a conexao em pastas com milhares de arquivos.
    ///
    /// # Errors
    /// Retorna erro apenas em falhas graves de acesso; imagens grandes demais retornam `Ok(None)`.
    pub async fn obter_miniatura(
        &self,
        part: &Parte,
        nome: &str,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        let Some(mime) = mime_imagem_ext(nome) else {
            return Ok(None);
        };
        let chave = format!("th:{}", chave_previa(part));
        if let Some(hit) = self.ler_cache_thumb(&chave, part.cx.is_some()) {
            return Ok(Some(hit));
        }
        let Ok(_permit) = Arc::clone(&self.thumb_sem).acquire_owned().await else {
            return Ok(None);
        };
        if let Some(hit) = self.ler_cache_thumb(&chave, part.cx.is_some()) {
            return Ok(Some(hit));
        }
        if part.cx.is_none() {
            if let Ok(loc) = self.resolver_localizacao(part, false).await {
                if let Some(tloc) = loc.thumb_location {
                    if let Ok(bytes) = self.baixar_thumb_nativa(loc.dc_id, tloc).await {
                        if !bytes.is_empty() {
                            let res = ("image/jpeg".to_string(), bytes);
                            self.gravar_cache_thumb(&chave, &res, false);
                            return Ok(Some(res));
                        }
                    }
                }
            }
        }
        if part.size == 0 || part.size > MAX_THUMB_BYTES_DIRETO {
            return Ok(None);
        }
        let bytes = self.read_range(part, 0, part.size - 1).await?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let res = (mime.to_string(), bytes);
        self.gravar_cache_thumb(&chave, &res, part.cx.is_some());
        Ok(Some(res))
    }

    async fn baixar_thumb_nativa(
        &self,
        dc_id: i32,
        location: tl::enums::InputFileLocation,
    ) -> Result<Vec<u8>, String> {
        let req = tl::functions::upload::GetFile {
            precise: false,
            cdn_supported: false,
            location,
            offset: 0,
            limit: 512 * 1024,
        };
        match self.invocar_dc_resiliente(dc_id, &req, 20).await {
            Ok(tl::enums::upload::File::File(f)) => Ok(f.bytes),
            _ => Err("Miniatura nativa indisponivel.".to_string()),
        }
    }

    fn ler_cache_thumb(&self, chave: &str, cifrado: bool) -> Option<(String, Vec<u8>)> {
        if let Ok(m) = self.thumb_mem.lock() {
            if let Some(hit) = m.get(chave) {
                return Some(hit.clone());
            }
        }
        if cifrado {
            return None;
        }
        let dir = self.thumb_dir.read().ok().and_then(|g| g.clone())?;
        let arq = dir.join(nome_arquivo_thumb(chave));
        let raw = std::fs::read(&arq).ok()?;
        let sep = raw.iter().position(|&b| b == 0)?;
        let mime = String::from_utf8(raw[..sep].to_vec()).ok()?;
        Some((mime, raw[sep + 1..].to_vec()))
    }

    fn gravar_cache_thumb(&self, chave: &str, item: &(String, Vec<u8>), cifrado: bool) {
        if let Ok(mut m) = self.thumb_mem.lock() {
            if m.len() >= MAX_THUMB_MEM_ITENS {
                m.clear();
            }
            m.insert(chave.to_string(), item.clone());
        }
        if cifrado {
            return;
        }
        let Some(dir) = self.thumb_dir.read().ok().and_then(|g| g.clone()) else {
            return;
        };
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let mut payload = Vec::with_capacity(item.0.len() + 1 + item.1.len());
        payload.extend_from_slice(item.0.as_bytes());
        payload.push(0);
        payload.extend_from_slice(&item.1);
        let nome = nome_arquivo_thumb(chave);
        let tmp = dir.join(format!("{nome}.tmp"));
        if std::fs::write(&tmp, &payload).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join(nome));
        }
    }

    /// Salva backup do indice no canal principal e fixa a mensagem.
    ///
    /// # Errors
    /// Retorna erro se a serializacao ou o upload falharem.
    pub async fn backup_index(&self, json: &IndiceJson) -> Result<i64, String> {
        let bytes = serde_json::to_vec(json)
            .map_err(|e| format!("Falha ao serializar backup do indice: {e}"))?;
        let mut envio = EnvioTelegram::novo(
            self.client_ativo(),
            self.input_peer_de(None)?,
            INDEX_FILE_NAME.to_string(),
            Some(bytes.len() as u64),
            None,
        );
        for fatia in bytes.chunks(UP_PARTE) {
            envio.escrever(fatia).await?;
        }
        let res = envio
            .concluir(&format!("{CHANNEL_MARK} indice rev {}", json.rev))
            .await?;
        if let Ok(id_i32) = i32::try_from(res.msg_id) {
            if let Ok(peer) = self.input_peer_de(None) {
                let _ = self
                    .invocar_resiliente(
                        &tl::functions::messages::UpdatePinnedMessage {
                            silent: true,
                            unpin: false,
                            pm_oneside: false,
                            peer,
                            id: id_i32,
                        },
                        15,
                    )
                    .await;
            }
        }
        Ok(res.msg_id)
    }

    /// Procura o backup mais recente do indice no canal principal.
    ///
    /// # Errors
    /// Retorna erro se a busca ou o download falharem.
    pub async fn find_latest_index(
        &self,
        conhecido: Option<i64>,
    ) -> Result<Option<IndiceRemoto>, String> {
        let peer = self.peer_ref_de(None)?;
        let cli = self.client_ativo();
        let mut iter = cli.search_messages(peer).query(INDEX_FILE_NAME);
        let mut melhor: Option<(i64, u64)> = None;
        for _ in 0..30 {
            let Some(msg) = iter
                .next()
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?
            else {
                break;
            };
            let Some(info) = extrair_info_midia(&msg) else {
                continue;
            };
            if info.name != INDEX_FILE_NAME {
                continue;
            }
            let mid = i64::from(msg.id());
            if melhor.is_none_or(|(best_id, _)| mid > best_id) {
                melhor = Some((mid, info.size));
            }
        }
        let Some((best_id, size)) = melhor else {
            return Ok(None);
        };
        if conhecido == Some(best_id) {
            return Ok(Some(IndiceRemoto {
                msg_id: best_id,
                igual: true,
                data: None,
            }));
        }
        if size == 0 {
            return Err("Backup remoto de indice esta vazio.".to_string());
        }
        let parte = Parte {
            msg_id: best_id,
            size,
            chat: None,
            dono: Some(true),
            cx: None,
            thumb: None,
        };
        let bytes = self.read_range(&parte, 0, size - 1).await?;
        let data: IndiceJson =
            serde_json::from_slice(&bytes).map_err(|e| format!("Indice remoto corrompido: {e}"))?;
        Ok(Some(IndiceRemoto {
            msg_id: best_id,
            igual: false,
            data: Some(data),
        }))
    }

    fn canal_principal_input_channel(&self) -> Result<tl::enums::InputChannel, String> {
        let cfg = self
            .canal_principal()
            .ok_or_else(|| "Canal principal do InfinityDisk nao configurado.".to_string())?;
        let id: i64 = cfg
            .id
            .parse()
            .map_err(|_| "ID do canal principal invalido.".to_string())?;
        let hash: i64 = cfg
            .hash
            .parse()
            .map_err(|_| "Access hash do canal principal invalido.".to_string())?;
        Ok(tl::enums::InputChannel::Channel(tl::types::InputChannel {
            channel_id: id,
            access_hash: hash,
        }))
    }

    fn input_peer_de(&self, chat_ref: Option<&ChatRef>) -> Result<tl::enums::InputPeer, String> {
        match chat_ref {
            None => {
                let cfg = self.canal_principal().ok_or_else(|| {
                    "Canal principal do InfinityDisk nao configurado.".to_string()
                })?;
                let id: i64 = cfg
                    .id
                    .parse()
                    .map_err(|_| "ID de canal invalido.".to_string())?;
                let hash: i64 = cfg
                    .hash
                    .parse()
                    .map_err(|_| "Hash de canal invalido.".to_string())?;
                Ok(tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                    channel_id: id,
                    access_hash: hash,
                }))
            }
            Some(r) => input_peer_from_ref(r),
        }
    }

    fn peer_ref_de(&self, chat_ref: Option<&ChatRef>) -> Result<PeerRef, String> {
        match chat_ref {
            None => {
                let cfg = self.canal_principal().ok_or_else(|| {
                    "Canal principal do InfinityDisk nao configurado.".to_string()
                })?;
                let id: i64 = cfg
                    .id
                    .parse()
                    .map_err(|_| "ID de canal invalido.".to_string())?;
                let hash: i64 = cfg
                    .hash
                    .parse()
                    .map_err(|_| "Hash de canal invalido.".to_string())?;
                Ok(PeerRef {
                    id: PeerId::channel_unchecked(id),
                    auth: PeerAuth::from_hash(hash),
                })
            }
            Some(r) => peer_ref_from_chat_ref(r),
        }
    }
}

enum EstadoQrPasso {
    Concluido,
    PrecisaSenha,
    Aguardar { token: Vec<u8>, expires: i32 },
}

fn calcular_espera_qr_ms(expires_ms: u64) -> u64 {
    let agora = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let restante = expires_ms.saturating_sub(agora).saturating_sub(2000);
    restante.clamp(5_000, 30_000)
}

fn contem_update_login_token(upd: &UpdatesLike) -> bool {
    let UpdatesLike::Updates(u) = upd else {
        return false;
    };
    match u {
        tl::enums::Updates::UpdateShort(s) => matches!(s.update, tl::enums::Update::LoginToken),
        tl::enums::Updates::Updates(list) => list
            .updates
            .iter()
            .any(|x| matches!(x, tl::enums::Update::LoginToken)),
        tl::enums::Updates::Combined(list) => list
            .updates
            .iter()
            .any(|x| matches!(x, tl::enums::Update::LoginToken)),
        _ => false,
    }
}

fn extrair_canal_criado(upd: &tl::enums::Updates) -> Option<ChatRef> {
    let chats = match upd {
        tl::enums::Updates::Updates(u) => &u.chats,
        tl::enums::Updates::Combined(u) => &u.chats,
        _ => return None,
    };
    for c in chats {
        if let tl::enums::Chat::Channel(ch) = c {
            return Some(ChatRef {
                kind: "channel".to_string(),
                id: Some(ch.id.to_string()),
                hash: Some(ch.access_hash.unwrap_or(0).to_string()),
            });
        }
    }
    None
}

fn conversa_de_canal(raw: &tl::types::Channel, principal_id: Option<&str>) -> Option<ConversaTg> {
    let id_str = raw.id.to_string();
    if raw.left || principal_id == Some(id_str.as_str()) {
        return None;
    }
    let title = if raw.title.is_empty() {
        "Sem nome".to_string()
    } else {
        raw.title.clone()
    };
    Some(ConversaTg {
        key: format!("c{id_str}"),
        title,
        kind: if raw.megagroup { "grupo" } else { "canal" }.to_string(),
        chat_ref: ChatRef {
            kind: "channel".to_string(),
            id: Some(id_str),
            hash: Some(raw.access_hash.unwrap_or(0).to_string()),
        },
        acesso: FlagsAcesso {
            criador: raw.creator,
            admin: raw.admin_rights.is_some(),
            privado: raw.username.is_none(),
        },
        sync: FlagsSync::default(),
    })
}

fn conversa_de_chat(raw: &tl::types::Chat) -> Option<ConversaTg> {
    if raw.deactivated || raw.left || raw.migrated_to.is_some() {
        return None;
    }
    let id_str = raw.id.to_string();
    let title = if raw.title.is_empty() {
        "Sem nome".to_string()
    } else {
        raw.title.clone()
    };
    Some(ConversaTg {
        key: format!("g{id_str}"),
        title,
        kind: "grupo".to_string(),
        chat_ref: ChatRef {
            kind: "chat".to_string(),
            id: Some(id_str),
            hash: None,
        },
        acesso: FlagsAcesso {
            criador: raw.creator,
            admin: raw.admin_rights.is_some(),
            privado: true,
        },
        sync: FlagsSync::default(),
    })
}

fn converter_dialogo_conversa(
    peer: &grammers_client::peer::Peer,
    principal_id: Option<&str>,
) -> Option<ConversaTg> {
    match peer {
        grammers_client::peer::Peer::Channel(ch) => conversa_de_canal(&ch.raw, principal_id),
        grammers_client::peer::Peer::Group(gr) => match &gr.raw {
            tl::enums::Chat::Chat(raw) => conversa_de_chat(raw),
            tl::enums::Chat::Channel(raw) => conversa_de_canal(raw, principal_id),
            _ => None,
        },
        _ => None,
    }
}

fn input_channel_de(r: &ChatRef) -> Result<tl::enums::InputChannel, String> {
    let id: i64 =
        r.id.as_deref()
            .ok_or_else(|| "Canal sem ID.".to_string())?
            .parse()
            .map_err(|_| "ID de canal invalido.".to_string())?;
    let hash: i64 = r
        .hash
        .as_deref()
        .unwrap_or("0")
        .parse()
        .map_err(|_| "Access hash de canal invalido.".to_string())?;
    Ok(tl::enums::InputChannel::Channel(tl::types::InputChannel {
        channel_id: id,
        access_hash: hash,
    }))
}

fn input_peer_from_ref(r: &ChatRef) -> Result<tl::enums::InputPeer, String> {
    match r.kind.as_str() {
        "self" => Ok(tl::enums::InputPeer::PeerSelf),
        "channel" => {
            let id: i64 =
                r.id.as_deref()
                    .ok_or_else(|| "Canal sem ID.".to_string())?
                    .parse()
                    .map_err(|_| "ID de canal invalido.".to_string())?;
            let hash: i64 = r
                .hash
                .as_deref()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "Hash de canal invalido.".to_string())?;
            Ok(tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                channel_id: id,
                access_hash: hash,
            }))
        }
        "chat" => {
            let id: i64 =
                r.id.as_deref()
                    .ok_or_else(|| "Grupo sem ID.".to_string())?
                    .parse()
                    .map_err(|_| "ID de grupo invalido.".to_string())?;
            Ok(tl::enums::InputPeer::Chat(tl::types::InputPeerChat {
                chat_id: id,
            }))
        }
        "user" => {
            let id: i64 =
                r.id.as_deref()
                    .ok_or_else(|| "Usuario sem ID.".to_string())?
                    .parse()
                    .map_err(|_| "ID de usuario invalido.".to_string())?;
            let hash: i64 = r
                .hash
                .as_deref()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "Hash de usuario invalido.".to_string())?;
            Ok(tl::enums::InputPeer::User(tl::types::InputPeerUser {
                user_id: id,
                access_hash: hash,
            }))
        }
        outro => Err(format!("Tipo de conversa desconhecido: {outro}")),
    }
}

fn peer_ref_from_chat_ref(r: &ChatRef) -> Result<PeerRef, String> {
    match r.kind.as_str() {
        "self" => Ok(PeerId::self_user().to_ambient_ref()),
        "channel" => {
            let id: i64 =
                r.id.as_deref()
                    .ok_or_else(|| "Canal sem ID.".to_string())?
                    .parse()
                    .map_err(|_| "ID de canal invalido.".to_string())?;
            let hash: i64 = r
                .hash
                .as_deref()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "Hash de canal invalido.".to_string())?;
            Ok(PeerRef {
                id: PeerId::channel_unchecked(id),
                auth: PeerAuth::from_hash(hash),
            })
        }
        "chat" => {
            let id: i64 =
                r.id.as_deref()
                    .ok_or_else(|| "Grupo sem ID.".to_string())?
                    .parse()
                    .map_err(|_| "ID de grupo invalido.".to_string())?;
            Ok(PeerId::chat_unchecked(id).to_ambient_ref())
        }
        "user" => {
            let id: i64 =
                r.id.as_deref()
                    .ok_or_else(|| "Usuario sem ID.".to_string())?
                    .parse()
                    .map_err(|_| "ID de usuario invalido.".to_string())?;
            let hash: i64 = r
                .hash
                .as_deref()
                .unwrap_or("0")
                .parse()
                .map_err(|_| "Hash de usuario invalido.".to_string())?;
            Ok(PeerRef {
                id: PeerId::user_unchecked(id),
                auth: PeerAuth::from_hash(hash),
            })
        }
        outro => Err(format!("Tipo de conversa desconhecido: {outro}")),
    }
}

fn prefixo_cache(chat_ref: Option<&ChatRef>) -> String {
    match chat_ref {
        None => "tdc".to_string(),
        Some(r) => format!("{}{}", r.kind, r.id.as_deref().unwrap_or("")),
    }
}

fn chave_previa(part: &Parte) -> String {
    let base = format!("{}:{}", prefixo_cache(part.chat.as_ref()), part.msg_id);
    match &part.thumb {
        Some(t) if !t.is_empty() => format!("{base}:{t}"),
        _ => base,
    }
}

fn eh_bloco_cacheavel(part: &Parte, offset: u64) -> bool {
    if offset == 0 {
        return true;
    }
    if part.size > 0 {
        let ultimo = ((part.size - 1) / CHUNK_DOWNLOAD) * CHUNK_DOWNLOAD;
        return offset == ultimo;
    }
    false
}

fn maior_foto(sizes: &[tl::enums::PhotoSize]) -> (String, u64) {
    let mut melhor_tipo = "x".to_string();
    let mut melhor_tam = 0u64;
    for sz in sizes {
        match sz {
            tl::enums::PhotoSize::Size(s) => {
                let t = u64::try_from(s.size).unwrap_or(0);
                if t >= melhor_tam {
                    melhor_tam = t;
                    melhor_tipo.clone_from(&s.r#type);
                }
            }
            tl::enums::PhotoSize::Progressive(p) => {
                let t = p
                    .sizes
                    .iter()
                    .copied()
                    .max()
                    .and_then(|v| u64::try_from(v).ok())
                    .unwrap_or(0);
                if t >= melhor_tam {
                    melhor_tam = t;
                    melhor_tipo.clone_from(&p.r#type);
                }
            }
            _ => {}
        }
    }
    (melhor_tipo, melhor_tam)
}

fn mime_imagem_ext(nome: &str) -> Option<&'static str> {
    let ext = nome.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn nome_arquivo_thumb(chave: &str) -> String {
    let mut h = Sha1::new();
    h.update(chave.as_bytes());
    format!("{}.th", hex::encode(h.finalize()))
}

fn escolher_thumb_compacta(sizes: &[tl::enums::PhotoSize]) -> Option<String> {
    for preferida in ["m", "s", "x", "i"] {
        for sz in sizes {
            let tipo = match sz {
                tl::enums::PhotoSize::Size(s) => Some(s.r#type.as_str()),
                tl::enums::PhotoSize::Progressive(p) => Some(p.r#type.as_str()),
                _ => None,
            };
            if tipo == Some(preferida) {
                return Some(preferida.to_string());
            }
        }
    }
    None
}

fn extrair_localizacao_msg(
    msg: &grammers_client::message::Message,
    thumb_opt: Option<&str>,
) -> Result<LocalizacaoCache, String> {
    let tl::enums::Message::Message(raw) = &msg.raw else {
        return Err("Mensagem vazia no Telegram.".to_string());
    };
    let Some(media) = &raw.media else {
        return Err("Mensagem sem midia.".to_string());
    };
    match media {
        tl::enums::MessageMedia::Document(m) => {
            let Some(tl::enums::Document::Document(doc)) = &m.document else {
                return Err("Documento vazio na mensagem.".to_string());
            };
            let thumb_location =
                doc.thumbs
                    .as_deref()
                    .and_then(escolher_thumb_compacta)
                    .map(|thumb_size| {
                        tl::enums::InputFileLocation::InputDocumentFileLocation(
                            tl::types::InputDocumentFileLocation {
                                id: doc.id,
                                access_hash: doc.access_hash,
                                file_reference: doc.file_reference.clone(),
                                thumb_size,
                            },
                        )
                    });
            Ok(LocalizacaoCache {
                dc_id: doc.dc_id,
                location: tl::enums::InputFileLocation::InputDocumentFileLocation(
                    tl::types::InputDocumentFileLocation {
                        id: doc.id,
                        access_hash: doc.access_hash,
                        file_reference: doc.file_reference.clone(),
                        thumb_size: String::new(),
                    },
                ),
                thumb_location,
                atualizado_em: Instant::now(),
            })
        }
        tl::enums::MessageMedia::Photo(m) => {
            let Some(tl::enums::Photo::Photo(ph)) = &m.photo else {
                return Err("Foto vazia na mensagem.".to_string());
            };
            let thumb = match thumb_opt {
                Some(t) if !t.is_empty() => t.to_string(),
                _ => maior_foto(&ph.sizes).0,
            };
            let thumb_location = escolher_thumb_compacta(&ph.sizes).map(|thumb_size| {
                tl::enums::InputFileLocation::InputPhotoFileLocation(
                    tl::types::InputPhotoFileLocation {
                        id: ph.id,
                        access_hash: ph.access_hash,
                        file_reference: ph.file_reference.clone(),
                        thumb_size,
                    },
                )
            });
            Ok(LocalizacaoCache {
                dc_id: ph.dc_id,
                location: tl::enums::InputFileLocation::InputPhotoFileLocation(
                    tl::types::InputPhotoFileLocation {
                        id: ph.id,
                        access_hash: ph.access_hash,
                        file_reference: ph.file_reference.clone(),
                        thumb_size: thumb,
                    },
                ),
                thumb_location,
                atualizado_em: Instant::now(),
            })
        }
        _ => Err("Tipo de midia nao suportado para download.".to_string()),
    }
}

fn ext_para_mime(mime: &str) -> &'static str {
    match mime {
        "video/mp4" => ".mp4",
        "video/quicktime" => ".mov",
        "video/x-matroska" => ".mkv",
        "video/webm" => ".webm",
        "audio/mpeg" => ".mp3",
        "audio/ogg" => ".ogg",
        "audio/mp4" => ".m4a",
        "audio/x-flac" | "audio/flac" => ".flac",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/webp" => ".webp",
        "application/pdf" => ".pdf",
        "application/zip" => ".zip",
        "application/vnd.android.package-archive" => ".apk",
        _ => "",
    }
}

fn data_nome_msg(date_sec: i64) -> String {
    DateTime::<Utc>::from_timestamp(date_sec, 0).map_or_else(
        || "1970-01-01_000000".to_string(),
        |dt| dt.format("%Y-%m-%d_%H%M%S").to_string(),
    )
}

fn extrair_info_midia(msg: &grammers_client::message::Message) -> Option<InfoMidia> {
    let tl::enums::Message::Message(raw) = &msg.raw else {
        return None;
    };
    let media = raw.media.as_ref()?;
    match media {
        tl::enums::MessageMedia::Photo(mp) => {
            let tl::enums::Photo::Photo(ph) = mp.photo.as_ref()? else {
                return None;
            };
            let (thumb, tam) = maior_foto(&ph.sizes);
            if tam == 0 {
                return None;
            }
            Some(InfoMidia {
                name: format!("foto_{}_{}.jpg", data_nome_msg(i64::from(raw.date)), raw.id),
                size: tam,
                mime: "image/jpeg".to_string(),
                thumb: Some(thumb),
            })
        }
        tl::enums::MessageMedia::Document(md) => {
            let tl::enums::Document::Document(doc) = md.document.as_ref()? else {
                return None;
            };
            extrair_info_documento(doc, raw.id, i64::from(raw.date))
        }
        _ => None,
    }
}

fn extrair_info_documento(
    doc: &tl::types::Document,
    msg_id: i32,
    date_sec: i64,
) -> Option<InfoMidia> {
    let mut arq_nome: Option<String> = None;
    let mut eh_video = false;
    let mut audio_nome: Option<String> = None;
    for attr in &doc.attributes {
        match attr {
            tl::enums::DocumentAttribute::Sticker(_) | tl::enums::DocumentAttribute::Animated => {
                return None;
            }
            tl::enums::DocumentAttribute::Audio(a) => {
                if a.voice {
                    return None;
                }
                let partes: Vec<&str> = [a.performer.as_deref(), a.title.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                if !partes.is_empty() {
                    let ext = match ext_para_mime(&doc.mime_type) {
                        "" => ".mp3",
                        e => e,
                    };
                    audio_nome = Some(format!("{}{ext}", partes.join(" - ")));
                }
            }
            tl::enums::DocumentAttribute::Video(v) => {
                if v.round_message {
                    return None;
                }
                eh_video = true;
            }
            tl::enums::DocumentAttribute::Filename(f) if !f.file_name.trim().is_empty() => {
                arq_nome = Some(f.file_name.clone());
            }
            _ => {}
        }
    }
    let name = arq_nome.or(audio_nome).unwrap_or_else(|| {
        let tipo = if eh_video { "video" } else { "arquivo" };
        format!(
            "{tipo}_{}_{}{}",
            data_nome_msg(date_sec),
            msg_id,
            ext_para_mime(&doc.mime_type)
        )
    });
    Some(InfoMidia {
        name,
        size: u64::try_from(doc.size).unwrap_or(0),
        mime: doc.mime_type.clone(),
        thumb: None,
    })
}

// ---------- Envio em fluxo para o Telegram (partes de 512 KiB em paralelo) ----------

pub struct EnvioTelegram {
    client: Client,
    peer: tl::enums::InputPeer,
    nome: String,
    file_id: i64,
    cif: Option<CifradorFluxo>,
    tamanho_conhecido: Option<u64>,
    grande: Option<bool>,
    total_conhecido: i32,
    pendente: Vec<u8>,
    idx: i32,
    recebido: u64,
    voando: JoinSet<Result<usize, String>>,
    cancelado: Arc<AtomicBool>,
}

impl EnvioTelegram {
    fn novo(
        client: Client,
        peer: tl::enums::InputPeer,
        nome: String,
        tamanho: Option<u64>,
        chave_cifra: Option<[u8; 32]>,
    ) -> Self {
        let mut rnd = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut rnd);
        let file_id = i64::from_le_bytes(rnd) & i64::MAX;
        let grande = tamanho.map(|t| t > UP_GRANDE);
        let total_conhecido = tamanho.map_or(-1, |t| {
            let p = t.div_ceil(UP_PARTE as u64).max(1);
            i32::try_from(p).unwrap_or(i32::MAX)
        });
        Self {
            client,
            peer,
            nome,
            file_id,
            cif: chave_cifra.map(|k| novo_cifrador(&k)),
            tamanho_conhecido: tamanho,
            grande,
            total_conhecido,
            pendente: Vec::with_capacity(UP_PARTE * 2),
            idx: 0,
            recebido: 0,
            voando: JoinSet::new(),
            cancelado: Arc::new(AtomicBool::new(false)),
        }
    }

    async fn escrever(&mut self, dados: &[u8]) -> Result<u64, String> {
        if dados.is_empty() {
            return Ok(self.recebido);
        }
        let ini = self.pendente.len();
        self.pendente.extend_from_slice(dados);
        if let Some(ref mut c) = self.cif {
            c.cifrar_em_lugar(&mut self.pendente[ini..]);
        }
        self.recebido = self.recebido.saturating_add(dados.len() as u64);
        if self.grande.is_none() && self.recebido > UP_GRANDE {
            self.grande = Some(true);
        }
        self.despejar(false).await?;
        Ok(self.recebido)
    }

    async fn despejar(&mut self, fim: bool) -> Result<(), String> {
        let Some(eh_grande) = self.grande else {
            return Ok(());
        };
        let conhecido = self.tamanho_conhecido.is_some();
        while !self.pendente.is_empty() {
            let enviar_agora = if conhecido {
                self.pendente.len() >= UP_PARTE || fim
            } else {
                self.pendente.len() > UP_PARTE
            };
            if !enviar_agora {
                break;
            }
            while self.voando.len() >= UP_PARALELO {
                if let Some(res) = self.voando.join_next().await {
                    let _ = res.map_err(|e| format!("Task de envio abortada: {e}"))??;
                }
            }
            let take = self.pendente.len().min(UP_PARTE);
            let bloco: Vec<u8> = self.pendente.drain(..take).collect();
            self.disparar_parte(self.idx, bloco, eh_grande, self.total_conhecido);
            self.idx = self.idx.saturating_add(1);
        }
        Ok(())
    }

    fn disparar_parte(&mut self, part_idx: i32, bytes: Vec<u8>, grande: bool, total: i32) {
        let client = self.client.clone();
        let file_id = self.file_id;
        let cancel = Arc::clone(&self.cancelado);
        self.voando.spawn(async move {
            let tam = bytes.len();
            for tentativa in 0..MAX_TENTATIVAS_REDE {
                if cancel.load(Ordering::Acquire) {
                    return Err("Envio cancelado.".to_string());
                }
                let res = if grande {
                    timeout(
                        Duration::from_secs(TIMEOUT_RPC_SEG),
                        client.invoke(&tl::functions::upload::SaveBigFilePart {
                            file_id,
                            file_part: part_idx,
                            file_total_parts: total,
                            bytes: bytes.clone(),
                        }),
                    )
                    .await
                } else {
                    timeout(
                        Duration::from_secs(TIMEOUT_RPC_SEG),
                        client.invoke(&tl::functions::upload::SaveFilePart {
                            file_id,
                            file_part: part_idx,
                            bytes: bytes.clone(),
                        }),
                    )
                    .await
                };
                match res {
                    Ok(Ok(true)) => return Ok(tam),
                    Ok(Ok(false)) => {
                        if tentativa + 1 >= MAX_TENTATIVAS_REDE {
                            return Err("Telegram recusou gravar parte do arquivo.".to_string());
                        }
                    }
                    Ok(Err(InvocationError::Rpc(rpc))) if rpc.code == 420 => {
                        let espera = u64::from(rpc.value.unwrap_or(2)).min(60);
                        tokio::time::sleep(Duration::from_secs(espera)).await;
                    }
                    Ok(Err(e)) => {
                        if tentativa + 1 >= MAX_TENTATIVAS_REDE {
                            return Err(traduzir_erro_tg(&e.to_string()));
                        }
                        tokio::time::sleep(Duration::from_secs((tentativa as u64) + 1)).await;
                    }
                    Err(_) => {
                        if tentativa + 1 >= MAX_TENTATIVAS_REDE {
                            return Err("Tempo esgotado enviando parte ao Telegram.".to_string());
                        }
                    }
                }
            }
            Err("Falha ao enviar parte ao Telegram.".to_string())
        });
    }

    fn montar_send_media(
        &self,
        input_file: tl::enums::InputFile,
        caption: &str,
    ) -> tl::functions::messages::SendMedia {
        let mut rnd = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut rnd);
        let doc = tl::types::InputMediaUploadedDocument {
            nosound_video: false,
            force_file: true,
            spoiler: false,
            file: input_file,
            thumb: None,
            mime_type: "application/octet-stream".to_string(),
            attributes: vec![tl::enums::DocumentAttribute::Filename(
                tl::types::DocumentAttributeFilename {
                    file_name: self.nome.clone(),
                },
            )],
            stickers: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        };
        tl::functions::messages::SendMedia {
            silent: true,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer: self.peer.clone(),
            reply_to: None,
            media: tl::enums::InputMedia::UploadedDocument(doc),
            message: caption.chars().take(1000).collect(),
            random_id: i64::from_le_bytes(rnd),
            reply_markup: None,
            entities: None,
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
        }
    }

    async fn concluir(mut self, caption: &str) -> Result<ResultadoEnvio, String> {
        let eh_grande = self.grande.unwrap_or(false);
        self.grande = Some(eh_grande);
        self.despejar(true).await?;
        if self.tamanho_conhecido.is_none() && !self.pendente.is_empty() {
            while let Some(res) = self.voando.join_next().await {
                let _ = res.map_err(|e| format!("Task de envio falhou: {e}"))??;
            }
            let total = self.idx.saturating_add(1);
            let bloco = std::mem::take(&mut self.pendente);
            self.disparar_parte(
                self.idx,
                bloco,
                eh_grande,
                if eh_grande { total } else { -1 },
            );
            self.idx = total;
        }
        while let Some(res) = self.voando.join_next().await {
            let _ = res.map_err(|e| format!("Task de envio falhou: {e}"))??;
        }
        if let Some(esperado) = self.tamanho_conhecido {
            if self.recebido != esperado {
                return Err(format!(
                    "Envio incompleto ({} de {esperado} bytes)",
                    self.recebido
                ));
            }
        }
        if self.recebido == 0 {
            return Err("Arquivo vazio nao vai para o Telegram.".to_string());
        }
        let partes = self.idx.max(1);
        let input_file = if eh_grande {
            tl::enums::InputFile::Big(tl::types::InputFileBig {
                id: self.file_id,
                parts: partes,
                name: self.nome.clone(),
            })
        } else {
            tl::enums::InputFile::File(tl::types::InputFile {
                id: self.file_id,
                parts: partes,
                name: self.nome.clone(),
                md5_checksum: String::new(),
            })
        };
        let req = self.montar_send_media(input_file, caption);
        let upd = timeout(Duration::from_secs(60), self.client.invoke(&req))
            .await
            .map_err(|_| "Tempo esgotado ao publicar documento no Telegram.".to_string())?
            .map_err(|e| traduzir_erro_tg(&e.to_string()))?;
        let msg_id = extrair_msg_id_enviado(&upd)
            .ok_or_else(|| "Nao foi possivel identificar o ID da mensagem enviada.".to_string())?;
        Ok(ResultadoEnvio {
            msg_id,
            size: self.recebido,
            cx: self.cif.map(|c| c.iv_b64().to_string()),
        })
    }

    fn cancelar(&self) {
        self.cancelado.store(true, Ordering::Release);
    }
}

fn extrair_msg_id_enviado(upd: &tl::enums::Updates) -> Option<i64> {
    match upd {
        tl::enums::Updates::UpdateShortSentMessage(m) => Some(i64::from(m.id)),
        tl::enums::Updates::Updates(u) => extrair_msg_id_lista(&u.updates),
        tl::enums::Updates::Combined(u) => extrair_msg_id_lista(&u.updates),
        _ => None,
    }
}

fn extrair_msg_id_lista(updates: &[tl::enums::Update]) -> Option<i64> {
    for u in updates {
        match u {
            tl::enums::Update::MessageId(m) => return Some(i64::from(m.id)),
            tl::enums::Update::NewMessage(m) => {
                if let tl::enums::Message::Message(raw) = &m.message {
                    return Some(i64::from(raw.id));
                }
            }
            tl::enums::Update::NewChannelMessage(m) => {
                if let tl::enums::Message::Message(raw) = &m.message {
                    return Some(i64::from(raw.id));
                }
            }
            _ => {}
        }
    }
    None
}

// ---------- Backend em memoria (testes reais de WebDAV, sync, pastas e cifra) ----------

#[derive(Clone)]
struct MsgMemoria {
    bytes: Vec<u8>,
    caption: String,
    nome: String,
    mime: String,
    date_sec: i64,
}

#[derive(Default)]
struct EstadoMemoria {
    msgs: HashMap<String, MsgMemoria>,
    canais: HashMap<String, CanalPrivadoTg>,
    conversas: Vec<ConversaTg>,
    ultimo_indice: Option<(i64, IndiceJson)>,
}

/// Backend deterministico em memoria para testar `WebDAV`, `sync`, `pastas` e criptografia sem rede.
pub struct MemoriaStorage {
    seq_msg: AtomicI64,
    seq_canal: AtomicI64,
    estado: Mutex<EstadoMemoria>,
    chave_cifra: RwLock<Option<[u8; 32]>>,
}

impl Default for MemoriaStorage {
    fn default() -> Self {
        Self::novo()
    }
}

impl MemoriaStorage {
    /// Cria um armazenamento em memoria vazio.
    #[must_use]
    pub fn novo() -> Self {
        Self {
            seq_msg: AtomicI64::new(100),
            seq_canal: AtomicI64::new(5000),
            estado: Mutex::new(EstadoMemoria::default()),
            chave_cifra: RwLock::new(None),
        }
    }

    /// Registra uma mensagem pronta em qualquer conversa/canal (usado em testes de sync/pastas).
    pub fn injetar_mensagem(
        &self,
        chat_ref: Option<&ChatRef>,
        nome: &str,
        mime: &str,
        caption: &str,
        bytes: Vec<u8>,
        date_sec: i64,
    ) -> i64 {
        let id = self.seq_msg.fetch_add(1, Ordering::Relaxed);
        let chave = format!("{}:{id}", prefixo_cache(chat_ref));
        if let Ok(mut g) = self.estado.lock() {
            g.msgs.insert(
                chave,
                MsgMemoria {
                    bytes,
                    caption: caption.to_string(),
                    nome: nome.to_string(),
                    mime: mime.to_string(),
                    date_sec,
                },
            );
        }
        id
    }

    /// Registra um canal privado simulado (como se criado pelo celular).
    pub fn injetar_canal(&self, id: &str, hash: &str, title: &str) {
        if let Ok(mut g) = self.estado.lock() {
            g.canais.insert(
                id.to_string(),
                CanalPrivadoTg {
                    id: id.to_string(),
                    hash: hash.to_string(),
                    title: title.to_string(),
                },
            );
        }
    }

    /// Remove um canal simulado (como se apagado pelo celular).
    pub fn remover_canal_simulado(&self, id: &str) {
        if let Ok(mut g) = self.estado.lock() {
            g.canais.remove(id);
        }
    }

    /// Define a lista de conversas disponiveis para teste de `listar_conversas`.
    pub fn definir_conversas(&self, conversas: Vec<ConversaTg>) {
        if let Ok(mut g) = self.estado.lock() {
            g.conversas = conversas;
        }
    }

    /// Quantidade atual de mensagens armazenadas (para verificar limpeza de orfas/rollback).
    #[must_use]
    pub fn total_mensagens(&self) -> usize {
        self.estado.lock().map_or(0, |g| g.msgs.len())
    }

    /// Retorna os bytes brutos (cifrados ou nao) de uma mensagem para auditoria em testes.
    #[must_use]
    pub fn ler_bruto(&self, chat_ref: Option<&ChatRef>, msg_id: i64) -> Option<Vec<u8>> {
        let ck = format!("{}:{msg_id}", prefixo_cache(chat_ref));
        self.estado
            .lock()
            .ok()
            .and_then(|g| g.msgs.get(&ck).map(|m| m.bytes.clone()))
    }
}

pub struct EnvioMemoria {
    storage: Arc<MemoriaStorage>,
    chat_ref: Option<ChatRef>,
    nome: String,
    cif: Option<CifradorFluxo>,
    buf: Vec<u8>,
    cancelado: bool,
}

impl EnvioMemoria {
    fn escrever(&mut self, dados: &[u8]) -> Result<u64, String> {
        if self.cancelado {
            return Err("Envio cancelado.".to_string());
        }
        if let Some(ref mut c) = self.cif {
            self.buf.extend_from_slice(&c.cifrar(dados));
        } else {
            self.buf.extend_from_slice(dados);
        }
        Ok(self.buf.len() as u64)
    }

    fn concluir(self, caption: &str) -> Result<ResultadoEnvio, String> {
        if self.cancelado {
            return Err("Envio cancelado.".to_string());
        }
        let size = self.buf.len() as u64;
        if size == 0 {
            return Err("Arquivo vazio nao vai para o Telegram.".to_string());
        }
        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
        let msg_id = self.storage.injetar_mensagem(
            self.chat_ref.as_ref(),
            &self.nome,
            "application/octet-stream",
            caption,
            self.buf,
            now_sec,
        );
        Ok(ResultadoEnvio {
            msg_id,
            size,
            cx: self.cif.map(|c| c.iv_b64().to_string()),
        })
    }
}

// ---------- Enum concreto de armazenamento (P10 R9: sem dyn Trait) ----------

/// Envio em fluxo unificado (`Telegram` real ou `Memoria` de teste).
pub enum EnvioFluxo {
    Telegram(EnvioTelegram),
    Memoria(EnvioMemoria),
}

impl EnvioFluxo {
    /// Escreve um trecho de bytes no envio em andamento.
    ///
    /// # Errors
    /// Retorna erro se o envio falhar ou for cancelado.
    pub async fn escrever(&mut self, dados: &[u8]) -> Result<u64, String> {
        match self {
            Self::Telegram(t) => t.escrever(dados).await,
            Self::Memoria(m) => m.escrever(dados),
        }
    }

    /// Conclui o envio e publica o documento com `caption`.
    ///
    /// # Errors
    /// Retorna erro se a publicacao falhar ou o arquivo estiver vazio.
    pub async fn concluir(self, caption: &str) -> Result<ResultadoEnvio, String> {
        match self {
            Self::Telegram(t) => t.concluir(caption).await,
            Self::Memoria(m) => m.concluir(caption),
        }
    }

    /// Cancela o envio em andamento.
    pub fn cancelar(&mut self) {
        match self {
            Self::Telegram(t) => t.cancelar(),
            Self::Memoria(m) => m.cancelado = true,
        }
    }
}

/// Backend concreto compartilhado entre `webdav`, `sync`, `pastas` e `engine`.
#[derive(Clone)]
pub enum StorageBackend {
    Telegram(Arc<TelegramStorage>),
    Memoria(Arc<MemoriaStorage>),
}

impl StorageBackend {
    /// Inicia um envio em fluxo (opcionalmente cifrado com AES-256-CTR).
    ///
    /// # Errors
    /// Retorna erro se o canal destino for invalido.
    pub fn novo_envio(
        &self,
        nome: String,
        tamanho: Option<u64>,
        chat_ref: Option<ChatRef>,
        chave_cifra: Option<[u8; 32]>,
    ) -> Result<EnvioFluxo, String> {
        match self {
            Self::Telegram(tg) => {
                let peer = tg.input_peer_de(chat_ref.as_ref())?;
                Ok(EnvioFluxo::Telegram(EnvioTelegram::novo(
                    tg.client_ativo(),
                    peer,
                    nome,
                    tamanho,
                    chave_cifra,
                )))
            }
            Self::Memoria(mem) => Ok(EnvioFluxo::Memoria(EnvioMemoria {
                storage: Arc::clone(mem),
                chat_ref,
                nome,
                cif: chave_cifra.map(|k| novo_cifrador(&k)),
                buf: Vec::new(),
                cancelado: false,
            })),
        }
    }

    /// Le intervalo `[start, end]` inclusivo de uma `Parte`.
    ///
    /// # Errors
    /// Retorna erro se a parte nao existir, faltar senha de cifra ou falhar na rede.
    pub async fn read_range(&self, part: &Parte, start: u64, end: u64) -> Result<Vec<u8>, String> {
        match self {
            Self::Telegram(tg) => tg.read_range(part, start, end).await,
            Self::Memoria(mem) => {
                if end < start {
                    return Ok(Vec::new());
                }
                let ck = format!("{}:{}", prefixo_cache(part.chat.as_ref()), part.msg_id);
                let bruto = mem
                    .estado
                    .lock()
                    .map_err(|_| "Mutex memoria envenenado.".to_string())?
                    .msgs
                    .get(&ck)
                    .map(|m| m.bytes.clone())
                    .ok_or_else(|| format!("Mensagem {} nao encontrada", part.msg_id))?;
                let s = usize::try_from(start)
                    .unwrap_or(bruto.len())
                    .min(bruto.len());
                let e = usize::try_from(end.saturating_add(1))
                    .unwrap_or(bruto.len())
                    .min(bruto.len());
                let fatia = &bruto[s..e];
                if let Some(ref iv) = part.cx {
                    let chave = mem
                        .chave_cifra
                        .read()
                        .ok()
                        .and_then(|g| *g)
                        .ok_or_else(|| {
                            "Este arquivo esta cifrado. Digite a senha de criptografia em Opcoes para abrir."
                                .to_string()
                        })?;
                    aplicar_ctr(&chave, iv, start, fatia)
                } else {
                    Ok(fatia.to_vec())
                }
            }
        }
    }

    /// Apaga mensagens no canal especificado (ou no canal principal se `None`).
    ///
    /// # Errors
    /// Retorna erro se a operacao falhar.
    pub async fn delete_messages(
        &self,
        ids: &[i64],
        chat_ref: Option<&ChatRef>,
    ) -> Result<(), String> {
        match self {
            Self::Telegram(tg) => tg.delete_messages(ids, chat_ref).await,
            Self::Memoria(mem) => {
                if let Some(r) = chat_ref {
                    if r.kind != "channel" {
                        return Ok(());
                    }
                }
                let pre = prefixo_cache(chat_ref);
                if let Ok(mut g) = mem.estado.lock() {
                    for id in ids {
                        g.msgs.remove(&format!("{pre}:{id}"));
                    }
                }
                Ok(())
            }
        }
    }

    /// Garante a existencia do canal de uso `InfinityDisk` (caixa de entrada -> `/InfinityDisk/`).
    ///
    /// # Errors
    /// Retorna erro se a criacao do canal falhar.
    pub async fn ensure_inbox_channel(&self) -> Result<(ChatRef, bool), String> {
        match self {
            Self::Telegram(tg) => tg.ensure_inbox_channel().await,
            Self::Memoria(mem) => {
                let existente = mem.estado.lock().ok().and_then(|g| {
                    g.canais
                        .values()
                        .find(|c| c.title.eq_ignore_ascii_case(INBOX_CHANNEL_TITLE))
                        .cloned()
                });
                if let Some(c) = existente {
                    return Ok((
                        ChatRef {
                            kind: "channel".to_string(),
                            id: Some(c.id),
                            hash: Some(c.hash),
                        },
                        false,
                    ));
                }
                let chat_ref = self.criar_canal(INBOX_CHANNEL_TITLE).await?;
                Ok((chat_ref, true))
            }
        }
    }

    /// Cria um canal privado para uma pasta da raiz.
    ///
    /// # Errors
    /// Retorna erro se a criacao falhar.
    pub async fn criar_canal(&self, titulo: &str) -> Result<ChatRef, String> {
        match self {
            Self::Telegram(tg) => tg.criar_canal(titulo).await,
            Self::Memoria(mem) => {
                let id = mem.seq_canal.fetch_add(1, Ordering::Relaxed).to_string();
                let hash = format!("{id}999");
                mem.injetar_canal(&id, &hash, titulo);
                Ok(ChatRef {
                    kind: "channel".to_string(),
                    id: Some(id),
                    hash: Some(hash),
                })
            }
        }
    }

    /// Apaga permanentemente um canal privado e suas mensagens no Telegram.
    ///
    /// # Errors
    /// Retorna erro se a exclusao falhar.
    pub async fn apagar_canal(&self, chat_ref: &ChatRef) -> Result<(), String> {
        match self {
            Self::Telegram(tg) => tg.apagar_canal(chat_ref).await,
            Self::Memoria(mem) => {
                let pre = format!("{}:", prefixo_cache(Some(chat_ref)));
                if let Ok(mut g) = mem.estado.lock() {
                    if let Some(id) = chat_ref.id.as_deref() {
                        g.canais.remove(id);
                    }
                    g.msgs.retain(|k, _| !k.starts_with(&pre));
                }
                Ok(())
            }
        }
    }

    /// Renomeia um canal privado.
    ///
    /// # Errors
    /// Retorna erro se falhar.
    pub async fn renomear_canal(&self, chat_ref: &ChatRef, titulo: &str) -> Result<(), String> {
        match self {
            Self::Telegram(tg) => tg.renomear_canal(chat_ref, titulo).await,
            Self::Memoria(mem) => {
                if let Some(id) = chat_ref.id.as_deref() {
                    if let Ok(mut g) = mem.estado.lock() {
                        if let Some(c) = g.canais.get_mut(id) {
                            c.title = titulo.to_string();
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// Verifica se o canal ainda existe.
    pub async fn canal_existe(&self, chat_ref: &ChatRef) -> bool {
        match self {
            Self::Telegram(tg) => tg.canal_existe(chat_ref).await,
            Self::Memoria(mem) => chat_ref
                .id
                .as_deref()
                .is_some_and(|id| mem.estado.lock().is_ok_and(|g| g.canais.contains_key(id))),
        }
    }

    /// Lista canais privados proprios.
    ///
    /// # Errors
    /// Retorna erro se a consulta falhar.
    pub async fn meus_canais(&self) -> Result<Vec<CanalPrivadoTg>, String> {
        match self {
            Self::Telegram(tg) => tg.meus_canais().await,
            Self::Memoria(mem) => {
                let g = mem
                    .estado
                    .lock()
                    .map_err(|_| "Mutex memoria envenenado.".to_string())?;
                Ok(g.canais.values().cloned().collect())
            }
        }
    }

    /// Encaminha mensagens entre canais sem reenviar.
    ///
    /// # Errors
    /// Retorna erro se o encaminhamento falhar.
    pub async fn encaminhar(
        &self,
        de: Option<&ChatRef>,
        ids: &[i64],
        para: &ChatRef,
    ) -> Result<Vec<Option<i64>>, String> {
        match self {
            Self::Telegram(tg) => tg.encaminhar(de, ids, para).await,
            Self::Memoria(mem) => {
                let pre_de = prefixo_cache(de);
                let pre_para = prefixo_cache(Some(para));
                let mut novos = Vec::with_capacity(ids.len());
                let mut g = mem
                    .estado
                    .lock()
                    .map_err(|_| "Mutex memoria envenenado.".to_string())?;
                for &id in ids {
                    let orig = g.msgs.get(&format!("{pre_de}:{id}")).cloned();
                    if let Some(m) = orig {
                        let novo_id = mem.seq_msg.fetch_add(1, Ordering::Relaxed);
                        g.msgs.insert(format!("{pre_para}:{novo_id}"), m);
                        novos.push(Some(novo_id));
                    } else {
                        novos.push(None);
                    }
                }
                Ok(novos)
            }
        }
    }

    /// Confere se as mensagens ainda existem no canal.
    ///
    /// # Errors
    /// Retorna erro se a verificacao falhar.
    pub async fn mensagens_existem(
        &self,
        chat_ref: &ChatRef,
        ids: &[i64],
    ) -> Result<Vec<bool>, String> {
        match self {
            Self::Telegram(tg) => tg.mensagens_existem(chat_ref, ids).await,
            Self::Memoria(mem) => {
                let pre = prefixo_cache(Some(chat_ref));
                let g = mem
                    .estado
                    .lock()
                    .map_err(|_| "Mutex memoria envenenado.".to_string())?;
                Ok(ids
                    .iter()
                    .map(|id| g.msgs.contains_key(&format!("{pre}:{id}")))
                    .collect())
            }
        }
    }

    /// Lista conversas disponiveis para sincronizacao.
    ///
    /// # Errors
    /// Retorna erro se falhar.
    pub async fn listar_conversas(&self) -> Result<Vec<ConversaTg>, String> {
        match self {
            Self::Telegram(tg) => tg.listar_conversas().await,
            Self::Memoria(mem) => {
                let g = mem
                    .estado
                    .lock()
                    .map_err(|_| "Mutex memoria envenenado.".to_string())?;
                Ok(g.conversas.clone())
            }
        }
    }

    /// Varre midias de uma conversa com `id > min_id`.
    ///
    /// # Errors
    /// Retorna erro se a varredura falhar.
    pub async fn varrer_midia(
        &self,
        chat_ref: &ChatRef,
        min_id: i64,
    ) -> Result<Vec<MensagemMidia>, String> {
        match self {
            Self::Telegram(tg) => tg.varrer_midia(chat_ref, min_id).await,
            Self::Memoria(mem) => Ok(varrer_memoria(mem, chat_ref, min_id)),
        }
    }

    /// Varre arquivos de um canal-pasta com `id > min_id`.
    ///
    /// # Errors
    /// Retorna erro se a varredura falhar.
    pub async fn varrer_canal(
        &self,
        chat_ref: &ChatRef,
        min_id: i64,
    ) -> Result<Vec<MensagemMidia>, String> {
        match self {
            Self::Telegram(tg) => tg.varrer_canal(chat_ref, min_id).await,
            Self::Memoria(mem) => Ok(varrer_memoria(mem, chat_ref, min_id)),
        }
    }

    /// Salva backup do indice no canal principal.
    ///
    /// # Errors
    /// Retorna erro se falhar.
    pub async fn backup_index(&self, json: &IndiceJson) -> Result<i64, String> {
        match self {
            Self::Telegram(tg) => tg.backup_index(json).await,
            Self::Memoria(mem) => {
                let id = mem.seq_msg.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut g) = mem.estado.lock() {
                    g.ultimo_indice = Some((id, json.clone()));
                }
                Ok(id)
            }
        }
    }

    /// Busca o ultimo backup de indice no canal principal.
    ///
    /// # Errors
    /// Retorna erro se falhar.
    pub async fn find_latest_index(
        &self,
        conhecido: Option<i64>,
    ) -> Result<Option<IndiceRemoto>, String> {
        match self {
            Self::Telegram(tg) => tg.find_latest_index(conhecido).await,
            Self::Memoria(mem) => {
                let g = mem
                    .estado
                    .lock()
                    .map_err(|_| "Mutex memoria envenenado.".to_string())?;
                let Some((id, data)) = &g.ultimo_indice else {
                    return Ok(None);
                };
                if conhecido == Some(*id) {
                    return Ok(Some(IndiceRemoto {
                        msg_id: *id,
                        igual: true,
                        data: None,
                    }));
                }
                Ok(Some(IndiceRemoto {
                    msg_id: *id,
                    igual: false,
                    data: Some(data.clone()),
                }))
            }
        }
    }

    /// Define a chave-mestra AES-256 ativa no backend.
    pub fn definir_chave_cifra(&self, chave: Option<[u8; 32]>) {
        match self {
            Self::Telegram(tg) => tg.definir_chave_cifra(chave),
            Self::Memoria(mem) => {
                if let Ok(mut g) = mem.chave_cifra.write() {
                    *g = chave;
                }
            }
        }
    }

    /// Consulta se a chave-mestra AES-256 esta desbloqueada neste PC.
    #[must_use]
    pub fn chave_cifra(&self) -> Option<[u8; 32]> {
        match self {
            Self::Telegram(tg) => tg.chave_cifra(),
            Self::Memoria(mem) => mem.chave_cifra.read().ok().and_then(|g| *g),
        }
    }

    /// Informacoes do cache de previas em disco.
    #[must_use]
    pub fn info_previas(&self) -> Option<InfoPrevias> {
        match self {
            Self::Telegram(tg) => tg.info_previas(),
            Self::Memoria(_) => None,
        }
    }

    /// Limpa o cache de previas em disco.
    pub fn limpar_previas(&self) {
        if let Self::Telegram(tg) = self {
            tg.limpar_previas();
        }
    }

    /// Obtem miniatura de imagem em base64 data URL (ou `None` para nao-imagens / arquivos grandes).
    ///
    /// # Errors
    /// Retorna erro se a leitura do storage falhar.
    pub async fn obter_miniatura_data_url(
        &self,
        part: &Parte,
        nome: &str,
    ) -> Result<Option<String>, String> {
        let Some(mime_padrao) = mime_imagem_ext(nome) else {
            return Ok(None);
        };
        let bytes_opt = match self {
            Self::Telegram(tg) => tg.obter_miniatura(part, nome).await?,
            Self::Memoria(_) => {
                if part.size == 0 || part.size > MAX_THUMB_BYTES_DIRETO {
                    None
                } else {
                    let b = self.read_range(part, 0, part.size - 1).await?;
                    (!b.is_empty()).then(|| (mime_padrao.to_string(), b))
                }
            }
        };
        Ok(bytes_opt.map(|(mime, bytes)| format!("data:{mime};base64,{}", B64.encode(bytes))))
    }
}

fn varrer_memoria(mem: &MemoriaStorage, chat_ref: &ChatRef, min_id: i64) -> Vec<MensagemMidia> {
    let pre = format!("{}:", prefixo_cache(Some(chat_ref)));
    let Ok(g) = mem.estado.lock() else {
        return Vec::new();
    };
    let mut saida = Vec::new();
    for (k, m) in &g.msgs {
        let Some(id_str) = k.strip_prefix(&pre) else {
            continue;
        };
        let Ok(id) = id_str.parse::<i64>() else {
            continue;
        };
        if id <= min_id {
            continue;
        }
        saida.push(MensagemMidia {
            id,
            date_sec: m.date_sec,
            caption: m.caption.clone(),
            info: InfoMidia {
                name: m.nome.clone(),
                size: m.bytes.len() as u64,
                mime: m.mime.clone(),
                thumb: None,
            },
        });
    }
    saida.sort_by_key(|m| m.id);
    saida
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizacao_telefone_br_e_internacional() -> Result<(), String> {
        assert_eq!(normaliza_telefone("11987654321")?, "+5511987654321");
        assert_eq!(normaliza_telefone("+55 092 99111-2222")?, "+5592991112222");
        assert_eq!(normaliza_telefone("0014155550132")?, "+14155550132");
        assert!(normaliza_telefone("1234").is_err());
        assert!(normaliza_telefone("+55 11 999").is_err());
        Ok(())
    }

    #[test]
    fn qr_data_url_e_sessao_json_roundtrip() -> Result<(), String> {
        let data_url = gerar_qr_data_url("tg://login?token=abcDEF123")?;
        assert!(data_url.starts_with("data:image/svg+xml;base64,"));
        assert!(gerar_qr_data_url("").is_err());

        let sess = JsonSession::nova();
        let json = sess.exportar_json()?;
        let restaurada = JsonSession::importar_json(&json)?;
        assert_eq!(
            restaurada.home_dc_id().map_err(|e| e.to_string())?,
            sess.home_dc_id().map_err(|e| e.to_string())?
        );
        assert!(JsonSession::importar_json("{quebrado").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn memoria_storage_envio_cifrado_e_leitura_range() -> Result<(), String> {
        let mem = Arc::new(MemoriaStorage::novo());
        let backend = StorageBackend::Memoria(Arc::clone(&mem));
        let chave = [0x42u8; 32];
        backend.definir_chave_cifra(Some(chave));

        let mut envio = backend.novo_envio("segredo.bin".to_string(), None, None, Some(chave))?;
        envio.escrever(b"0123456789ABCDEF").await?;
        envio.escrever(b"ghijklmnopqrstuv").await?;
        let res = envio.concluir("🔒 InfinityDisk").await?;
        assert_eq!(res.size, 32);
        assert!(res.cx.is_some());

        // Bytes brutos no storage devem estar cifrados.
        let bruto = mem
            .ler_bruto(None, res.msg_id)
            .ok_or_else(|| "mensagem ausente".to_string())?;
        assert_ne!(bruto, b"0123456789ABCDEFghijklmnopqrstuv");

        let parte = Parte {
            msg_id: res.msg_id,
            size: res.size,
            chat: None,
            dono: Some(true),
            cx: res.cx,
            thumb: None,
        };
        let trecho = backend.read_range(&parte, 10, 21).await?;
        assert_eq!(trecho, b"ABCDEFghijkl");

        // Sem chave deve falhar claramente.
        backend.definir_chave_cifra(None);
        assert!(backend.read_range(&parte, 0, 5).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn pool_mtproto_permanece_vivo_e_se_recupera_atomicamente() -> Result<(), String> {
        let tg = TelegramStorage::iniciar(
            123_456,
            "0123456789abcdef0123456789abcdef".to_string(),
            None,
            None,
            0,
        )?;
        assert!(tg.pool_ativo());

        // Simula queda/termino inesperado do SenderPoolRunner: recriacao atomica mantem o cliente funcional.
        let _novo = tg.recriar_pool()?;
        tokio::task::yield_now().await;
        assert!(tg.pool_ativo());

        // Shutdown definitivo encerra o runner sem recriar.
        tg.disconnect();
        assert!(!tg.pool_ativo());
        assert!(tg.recriar_pool().is_err());
        Ok(())
    }
}
