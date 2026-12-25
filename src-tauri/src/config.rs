//! Persistencia local de configuracao, segredos cifrados (`l1:` AES-256-GCM)
//! e leitura segura da chave de API do Telegram (env ou `chave-api.dat` local).

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const CHAVES_SECRETAS: [&str; 3] = ["apiHash", "session", "chaveCifra"];
const XOR_CHAVE_API: &[u8] = b"InfinityDisk";
const TAM_CHAVE_LOCAL: usize = 32;
const TAM_IV_GCM: usize = 12;
const TAM_TAG_GCM: usize = 16;
const TAM_MAX_LOG: u64 = 1024 * 1024;

/// Credenciais do aplicativo no Telegram (`my.telegram.org`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChaveApi {
    pub api_id: i32,
    pub api_hash: String,
}

/// Referencia persistida do canal privado principal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanalConfig {
    pub id: String,
    pub hash: String,
    pub title: String,
}

/// Caminhos fisicos de configuracao e dados do aplicativo.
#[derive(Debug, Clone)]
pub struct CaminhosApp {
    pub pasta_config: PathBuf,
    pub arquivo_config: PathBuf,
    pub pasta_dados: PathBuf,
    pub arquivo_indice: PathBuf,
    pub arquivo_indice_legado: PathBuf,
    pub arquivo_base: PathBuf,
    pub arquivo_chave_local: PathBuf,
    pub arquivo_log: PathBuf,
    pub portable: bool,
}

impl CaminhosApp {
    /// Resolve os caminhos padrao por plataforma (Linux `~/.config/infinitydisk`, Windows `%APPDATA%\InfinityDisk`).
    #[must_use]
    pub fn padrao() -> Self {
        if let Ok(portable_dir) = std::env::var("PORTABLE_EXECUTABLE_DIR") {
            if !portable_dir.trim().is_empty() {
                let raiz = PathBuf::from(portable_dir).join("InfinityDisk-dados");
                return Self::a_partir_de(raiz, true);
            }
        }
        let base = if cfg!(windows) {
            dirs::config_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("InfinityDisk")
        } else {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".config")
                .join("infinitydisk")
        };
        Self::a_partir_de(base, false)
    }

    /// Constroi caminhos sob uma pasta raiz especifica (util em testes e modo portatil).
    #[must_use]
    pub fn a_partir_de(pasta_config: PathBuf, portable: bool) -> Self {
        let pasta_dados = pasta_config.join("dados");
        Self {
            arquivo_config: pasta_config.join("config.json"),
            arquivo_indice: pasta_dados.join("infinitydisk-indice.json"),
            arquivo_indice_legado: pasta_dados.join("indice.json"),
            arquivo_base: pasta_dados.join("indice-base.json"),
            arquivo_chave_local: pasta_dados.join("chave-local.bin"),
            arquivo_log: pasta_dados.join("registro.log"),
            pasta_config,
            pasta_dados,
            portable,
        }
    }
}

/// Configuracao persistida do `InfinityDisk` (compativel com `config.json` do Electron).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigApp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chave_cifra: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<CanalConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub letter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_size_gb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup_msg_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_mount: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_start: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miniaturas: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modo_envio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pasta_cache: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_previas_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cifrar: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_auto: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_modo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_intervalo_min: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_horario: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winfsp_perguntado: Option<bool>,
    /// Segredos `*Enc` que nao puderam ser decifrados (ex.: DPAPI de outro ambiente): preservados.
    #[serde(skip)]
    pub nao_lidos: HashMap<String, String>,
}

impl ConfigApp {
    /// Pasta efetiva para caches de envio e previas.
    #[must_use]
    pub fn pasta_cache_efetiva(&self, pasta_dados: &Path) -> PathBuf {
        match self.pasta_cache.as_deref() {
            Some(p) if !p.trim().is_empty() => PathBuf::from(p),
            _ => pasta_dados.to_path_buf(),
        }
    }

    /// Limite em MB para o cache de carregamento (`previas`). Padrao: 1024 MB.
    #[must_use]
    pub fn limite_previas_mb(&self) -> u32 {
        self.cache_previas_mb.unwrap_or(1024)
    }

    /// Intervalo em minutos para sincronizacao automatica (entre 5 e 1440).
    #[must_use]
    pub fn intervalo_sync_min(&self) -> u32 {
        self.sync_intervalo_min.unwrap_or(15).clamp(5, 24 * 60)
    }
}

fn validar_chave_api(api_id_str: &str, api_hash: &str) -> Option<ChaveApi> {
    let id_limpo = api_id_str.trim();
    let hash_limpo = api_hash.trim();
    let api_id: i32 = id_limpo.parse().ok()?;
    if api_id <= 0 {
        return None;
    }
    if hash_limpo.len() != 32 || !hash_limpo.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(ChaveApi {
        api_id,
        api_hash: hash_limpo.to_string(),
    })
}

fn xor_bytes(dados: &[u8]) -> Vec<u8> {
    dados
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ XOR_CHAVE_API[i % XOR_CHAVE_API.len()])
        .collect()
}

/// Decodifica um arquivo `chave-api.dat` no formato XOR + base64 de `src/chave-api.js`.
#[must_use]
pub fn decodificar_chave_dat(conteudo: &str) -> Option<ChaveApi> {
    let bruto = B64.decode(conteudo.trim()).ok()?;
    let claro = xor_bytes(&bruto);
    let texto = String::from_utf8(claro).ok()?;
    let val: Value = serde_json::from_str(&texto).ok()?;
    let id = match val.get("apiId")? {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let hash = val.get("apiHash")?.as_str()?;
    validar_chave_api(&id, hash)
}

/// Codifica `ChaveApi` no formato `chave-api.dat` (util para ferramentas locais e testes).
#[must_use]
pub fn codificar_chave_dat(chave: &ChaveApi) -> String {
    let payload = serde_json::json!({
        "apiId": chave.api_id.to_string(),
        "apiHash": chave.api_hash,
    })
    .to_string();
    B64.encode(xor_bytes(payload.as_bytes()))
}

/// Resolve a chave da API do Telegram: config local -> variaveis de ambiente (runtime/build) -> `chave-api.dat`.
#[must_use]
pub fn ler_chave_api(cfg: &ConfigApp, caminhos: &CaminhosApp) -> Option<ChaveApi> {
    if let (Some(id), Some(hash)) = (cfg.api_id.as_deref(), cfg.api_hash.as_deref()) {
        if let Some(k) = validar_chave_api(id, hash) {
            return Some(k);
        }
    }
    if let (Ok(id), Ok(hash)) = (
        std::env::var("INFINITYDISK_API_ID"),
        std::env::var("INFINITYDISK_API_HASH"),
    ) {
        if let Some(k) = validar_chave_api(&id, &hash) {
            return Some(k);
        }
    }
    if let (Some(id), Some(hash)) = (
        option_env!("INFINITYDISK_API_ID"),
        option_env!("INFINITYDISK_API_HASH"),
    ) {
        if let Some(k) = validar_chave_api(id, hash) {
            return Some(k);
        }
    }
    let mut candidatos = vec![
        caminhos.pasta_config.join("chave-api.dat"),
        caminhos.pasta_dados.join("chave-api.dat"),
        PathBuf::from("src/chave-api.dat"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidatos.push(dir.join("chave-api.dat"));
            candidatos.push(dir.join("resources").join("chave-api.dat"));
            candidatos.push(dir.join("src").join("chave-api.dat"));
        }
    }
    if cfg!(target_os = "linux") {
        candidatos.push(PathBuf::from("/usr/lib/InfinityDisk/chave-api.dat"));
        candidatos.push(PathBuf::from("/usr/share/infinitydisk/chave-api.dat"));
    }
    for arq in candidatos {
        if let Ok(txt) = fs::read_to_string(&arq) {
            if let Some(k) = decodificar_chave_dat(&txt) {
                return Some(k);
            }
        }
    }
    None
}

/// Consulta se o inicio automatico com o sistema esta configurado no SO atual.
#[must_use]
pub fn autostart_ativo() -> bool {
    if cfg!(target_os = "linux") {
        let Some(cfg_dir) = dirs::config_dir() else {
            return false;
        };
        return cfg_dir
            .join("autostart")
            .join("infinitydisk.desktop")
            .exists();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        return std::process::Command::new("reg.exe")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "InfinityDisk",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .is_ok_and(|o| o.status.success());
    }
    #[cfg(not(windows))]
    false
}

#[cfg(target_os = "linux")]
fn configurar_autostart_os(ativo: bool) -> Result<(), String> {
    let cfg_dir = dirs::config_dir()
        .ok_or_else(|| "Diretorio de configuracao do usuario indisponivel.".to_string())?;
    let dir = cfg_dir.join("autostart");
    let arquivo = dir.join("infinitydisk.desktop");
    if !ativo {
        if arquivo.exists() {
            fs::remove_file(&arquivo).map_err(|e| format!("Falha ao remover autostart: {e}"))?;
        }
        return Ok(());
    }
    fs::create_dir_all(&dir).map_err(|e| format!("Falha ao criar pasta autostart: {e}"))?;
    let exe =
        std::env::current_exe().map_err(|e| format!("Falha ao localizar executavel: {e}"))?;
    let conteudo = format!(
        "[Desktop Entry]\nType=Application\nName=InfinityDisk\nComment=Telegram como HD ilimitado\nExec=\"{}\" --oculto\nIcon=app.infinitydisk\nStartupWMClass=app.infinitydisk\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        exe.display()
    );
    fs::write(&arquivo, conteudo).map_err(|e| format!("Falha ao gravar autostart: {e}"))
}

#[cfg(windows)]
fn configurar_autostart_os(ativo: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if !ativo {
        let _ = std::process::Command::new("reg.exe")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "InfinityDisk",
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        return Ok(());
    }
    let exe = std::env::var("PORTABLE_EXECUTABLE_FILE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .map(|p| p.to_string_lossy().to_string())
        })
        .ok_or_else(|| "Falha ao localizar executavel.".to_string())?;
    let valor = format!("\"{exe}\" --oculto");
    let status = std::process::Command::new("reg.exe")
        .args([
            "add",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "InfinityDisk",
            "/t",
            "REG_SZ",
            "/d",
            &valor,
            "/f",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("Falha ao configurar registro de autostart: {e}"))?;
    if !status.success() {
        return Err("Nao foi possivel gravar inicio automatico no Windows.".to_string());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn configurar_autostart_os(_ativo: bool) -> Result<(), String> {
    Ok(())
}

/// Configura ou remove o inicio automatico com o sistema operacional (Linux XDG autostart / Windows Run).
///
/// # Errors
/// Retorna erro se nao conseguir criar/remover a entrada do SO.
pub fn configurar_autostart(ativo: bool) -> Result<(), String> {
    configurar_autostart_os(ativo)
}

fn chave_local(caminho: &Path) -> Result<[u8; TAM_CHAVE_LOCAL], String> {
    if let Ok(bytes) = fs::read(caminho) {
        if bytes.len() == TAM_CHAVE_LOCAL {
            let mut out = [0u8; TAM_CHAVE_LOCAL];
            out.copy_from_slice(&bytes);
            return Ok(out);
        }
    }
    if let Some(parent) = caminho.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Falha ao criar pasta da chave local: {e}"))?;
    }
    let mut nova = [0u8; TAM_CHAVE_LOCAL];
    rand::rngs::OsRng.fill_bytes(&mut nova);
    let tmp = caminho.with_extension("bin.tmp");
    fs::write(&tmp, nova).map_err(|e| format!("Falha ao gravar chave local temporaria: {e}"))?;
    fs::rename(&tmp, caminho).map_err(|e| format!("Falha ao mover chave local: {e}"))?;
    Ok(nova)
}

fn cifrar_segredo(valor: &str, arq_chave: &Path) -> Result<String, String> {
    let chave = chave_local(arq_chave)?;
    let mut iv = [0u8; TAM_IV_GCM];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let cipher =
        Aes256Gcm::new_from_slice(&chave).map_err(|e| format!("Falha ao iniciar GCM: {e}"))?;
    let mut cifrado = cipher
        .encrypt(Nonce::from_slice(&iv), valor.as_bytes())
        .map_err(|e| format!("Falha ao cifrar segredo: {e}"))?;
    if cifrado.len() < TAM_TAG_GCM {
        return Err("Saida GCM incompleta ao cifrar segredo.".to_string());
    }
    let tag = cifrado.split_off(cifrado.len() - TAM_TAG_GCM);
    let mut pacote = Vec::with_capacity(TAM_IV_GCM + TAM_TAG_GCM + cifrado.len());
    pacote.extend_from_slice(&iv);
    pacote.extend_from_slice(&tag);
    pacote.extend_from_slice(&cifrado);
    Ok(format!("l1:{}", B64.encode(pacote)))
}

fn decifrar_segredo(enc: &str, arq_chave: &Path) -> Result<String, String> {
    let Some(resto) = enc.strip_prefix("l1:") else {
        return Err("Formato de segredo nao local (ex.: DPAPI de outro ambiente).".to_string());
    };
    let pacote = B64
        .decode(resto)
        .map_err(|e| format!("Base64 de segredo invalido: {e}"))?;
    if pacote.len() < TAM_IV_GCM + TAM_TAG_GCM {
        return Err("Segredo cifrado truncado.".to_string());
    }
    let iv = &pacote[..TAM_IV_GCM];
    let tag = &pacote[TAM_IV_GCM..TAM_IV_GCM + TAM_TAG_GCM];
    let dados = &pacote[TAM_IV_GCM + TAM_TAG_GCM..];
    let mut combinado = Vec::with_capacity(dados.len() + TAM_TAG_GCM);
    combinado.extend_from_slice(dados);
    combinado.extend_from_slice(tag);
    let chave = chave_local(arq_chave)?;
    let cipher =
        Aes256Gcm::new_from_slice(&chave).map_err(|e| format!("Falha ao iniciar GCM: {e}"))?;
    let claro = cipher
        .decrypt(Nonce::from_slice(iv), combinado.as_slice())
        .map_err(|_| "Nao foi possivel decifrar o segredo local.".to_string())?;
    String::from_utf8(claro).map_err(|e| format!("Segredo decifrado nao e UTF-8 valido: {e}"))
}

fn ler_objeto_config(caminhos: &CaminhosApp) -> Map<String, Value> {
    let bak = caminhos.arquivo_config.with_extension("json.bak");
    for arq in [&caminhos.arquivo_config, &bak] {
        if let Ok(raw) = fs::read_to_string(arq) {
            if let Ok(Value::Object(mapa)) = serde_json::from_str::<Value>(&raw) {
                return mapa;
            }
        }
    }
    Map::new()
}

/// Carrega `config.json` (com fallback para `config.json.bak`) e decifra segredos locais.
#[must_use]
pub fn carregar_config(caminhos: &CaminhosApp) -> ConfigApp {
    let mut mapa = ler_objeto_config(caminhos);
    let mut nao_lidos = HashMap::new();
    for chave in CHAVES_SECRETAS {
        let campo_enc = format!("{chave}Enc");
        if let Some(enc_val) = mapa.remove(&campo_enc) {
            if let Some(enc_str) = enc_val.as_str() {
                match decifrar_segredo(enc_str, &caminhos.arquivo_chave_local) {
                    Ok(claro) => {
                        mapa.insert(chave.to_string(), Value::String(claro));
                    }
                    Err(_) => {
                        nao_lidos.insert(chave.to_string(), enc_str.to_string());
                    }
                }
            }
        }
    }
    let mut cfg: ConfigApp = serde_json::from_value(Value::Object(mapa)).unwrap_or_default();
    cfg.nao_lidos = nao_lidos;
    cfg
}

/// Grava `config.json` atomicamente cifrando os campos secretos e atualizando `config.json.bak`.
///
/// # Errors
/// Retorna erro se nao conseguir cifrar segredos ou gravar o arquivo de configuracao.
pub fn salvar_config(cfg: &ConfigApp, caminhos: &CaminhosApp) -> Result<(), String> {
    fs::create_dir_all(&caminhos.pasta_config)
        .map_err(|e| format!("Falha ao criar pasta de configuracao: {e}"))?;
    fs::create_dir_all(&caminhos.pasta_dados)
        .map_err(|e| format!("Falha ao criar pasta de dados: {e}"))?;
    let val =
        serde_json::to_value(cfg).map_err(|e| format!("Falha ao serializar configuracao: {e}"))?;
    let Value::Object(mut mapa) = val else {
        return Err("Configuracao serializada nao e um objeto JSON.".to_string());
    };
    for chave in CHAVES_SECRETAS {
        let campo_enc = format!("{chave}Enc");
        if let Some(Value::String(segredo)) = mapa.remove(chave) {
            if !segredo.is_empty() {
                let enc = cifrar_segredo(&segredo, &caminhos.arquivo_chave_local)?;
                mapa.insert(campo_enc, Value::String(enc));
                continue;
            }
        }
        if let Some(preservado) = cfg.nao_lidos.get(chave) {
            mapa.insert(campo_enc, Value::String(preservado.clone()));
        }
    }
    let txt = serde_json::to_string_pretty(&Value::Object(mapa))
        .map_err(|e| format!("Falha ao formatar config.json: {e}"))?;
    let tmp = caminhos.arquivo_config.with_extension("json.tmp");
    let bak = caminhos.arquivo_config.with_extension("json.bak");
    fs::write(&tmp, &txt).map_err(|e| format!("Falha ao gravar config.json.tmp: {e}"))?;
    fs::rename(&tmp, &caminhos.arquivo_config)
        .map_err(|e| format!("Falha ao substituir config.json: {e}"))?;
    let _ = fs::write(&bak, &txt); // copia de seguranca opcional: falha nao invalida o config principal
    Ok(())
}

/// Registra uma linha no arquivo `registro.log`, rotacionando acima de 1 MiB.
pub fn registrar_log(caminhos: &CaminhosApp, linha: &str) {
    if let Some(parent) = caminhos.arquivo_log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&caminhos.arquivo_log) {
        if meta.len() > TAM_MAX_LOG {
            let rot = caminhos.arquivo_log.with_extension("log.1");
            let _ = fs::rename(&caminhos.arquivo_log, rot);
        }
    }
    if let Ok(mut arq) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&caminhos.arquivo_log)
    {
        use std::io::Write;
        let _ = writeln!(arq, "{linha}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_caminhos(nome: &str) -> Result<CaminhosApp, String> {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "infinitydisk-cfg-test-{nome}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(CaminhosApp::a_partir_de(dir, false))
    }

    #[test]
    fn salva_carrega_cifra_segredos_e_recupera_bak() -> Result<(), String> {
        let caminhos = temp_caminhos("roundtrip")?;
        let mut cfg = ConfigApp {
            api_id: Some("123456".to_string()),
            api_hash: Some("0123456789abcdef0123456789abcdef".to_string()),
            session: Some("sessao-secreta-abc".to_string()),
            chave_cifra: Some("chave-base64-secreta".to_string()),
            letter: Some("Z".to_string()),
            cache_size_gb: Some(25),
            ..ConfigApp::default()
        };
        salvar_config(&cfg, &caminhos)?;

        let raw = fs::read_to_string(&caminhos.arquivo_config).map_err(|e| e.to_string())?;
        assert!(!raw.contains("sessao-secreta-abc"));
        assert!(!raw.contains("0123456789abcdef0123456789abcdef"));
        assert!(raw.contains("sessionEnc"));
        assert!(raw.contains("l1:"));

        let lido = carregar_config(&caminhos);
        assert_eq!(lido.session.as_deref(), Some("sessao-secreta-abc"));
        assert_eq!(
            lido.api_hash.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(lido.chave_cifra.as_deref(), Some("chave-base64-secreta"));
        assert_eq!(lido.letter.as_deref(), Some("Z"));

        // Corrompe config.json e verifica recuperacao via .bak.
        fs::write(&caminhos.arquivo_config, "{json quebrado").map_err(|e| e.to_string())?;
        let recuperado = carregar_config(&caminhos);
        assert_eq!(recuperado.session.as_deref(), Some("sessao-secreta-abc"));

        // Preserva segredo indecifravel (ex.: DPAPI do Windows) ao regravar.
        cfg.session = None;
        cfg.nao_lidos
            .insert("session".to_string(), "dpapi-blob-externo".to_string());
        salvar_config(&cfg, &caminhos)?;
        let raw2 = fs::read_to_string(&caminhos.arquivo_config).map_err(|e| e.to_string())?;
        assert!(raw2.contains("dpapi-blob-externo"));

        let _ = fs::remove_dir_all(&caminhos.pasta_config);
        Ok(())
    }

    #[test]
    fn chave_api_dat_roundtrip_e_validacao() -> Result<(), String> {
        let caminhos = temp_caminhos("apikey")?;
        let esperada = ChaveApi {
            api_id: 987_654,
            api_hash: "abcdef0123456789abcdef0123456789".to_string(),
        };
        let dat = codificar_chave_dat(&esperada);
        assert_eq!(decodificar_chave_dat(&dat), Some(esperada.clone()));
        assert_eq!(decodificar_chave_dat("lixo-invalido"), None);

        fs::write(caminhos.pasta_config.join("chave-api.dat"), &dat).map_err(|e| e.to_string())?;
        let mut cfg = ConfigApp::default();
        assert_eq!(ler_chave_api(&cfg, &caminhos), Some(esperada));

        // Config invalida nao sobrepoe chave valida do arquivo.
        cfg.api_id = Some("0".to_string());
        cfg.api_hash = Some("curto".to_string());
        assert!(ler_chave_api(&cfg, &caminhos).is_some());

        let _ = fs::remove_dir_all(&caminhos.pasta_config);
        Ok(())
    }
}
