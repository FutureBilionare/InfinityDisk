//! Montagem da unidade local via `rclone mount` (Linux FUSE em `~/InfinityDisk`,
//! Windows com letra livre + `WinFsp` elevado ou fallback `net use`).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

const MAX_WAIT_MOUNT_TICKS: usize = 60;
const MAX_CACHE_WALK_ENTRIES: usize = 50_000;

/// Modo de montagem ativo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModoMontagem {
    Rclone,
    Netuse,
}

impl ModoMontagem {
    /// Representacao textual esperada pela interface (`"rclone"` | `"netuse"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rclone => "rclone",
            Self::Netuse => "netuse",
        }
    }
}

/// Opcoes de montagem passadas ao `Mounter`.
#[derive(Debug, Clone)]
pub struct OpcoesMontagem {
    pub letter: String,
    pub port: u16,
    pub token: String,
    pub label: String,
    pub cache_size_gb: u32,
    pub com_cache: bool,
}

/// Resultado da limpeza de caches antigos do `rclone`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResumoLimpezaCache {
    pub apagados: usize,
    pub bytes: u64,
    pub mantidas: usize,
}

/// Ponto de montagem padrao no Linux (`~/InfinityDisk`).
#[must_use]
pub fn mount_padrao_linux() -> String {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("InfinityDisk")
        .to_string_lossy()
        .to_string()
}

/// Encontra o binario `rclone` no sistema ou no caminho sugerido.
#[must_use]
pub fn find_rclone(hint: Option<&Path>) -> Option<PathBuf> {
    if let Some(h) = hint {
        if h.exists() {
            return Some(h.to_path_buf());
        }
    }
    if cfg!(target_os = "linux") {
        let mut candidatos = vec![
            PathBuf::from("/usr/bin/rclone"),
            PathBuf::from("/usr/local/bin/rclone"),
        ];
        if let Some(home) = dirs::home_dir() {
            candidatos.push(home.join(".local/bin/rclone"));
        }
        for c in candidatos {
            if c.exists() {
                return Some(c);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let nome = if cfg!(windows) {
                "rclone.exe"
            } else {
                "rclone"
            };
            for c in [dir.join("vendor").join(nome), dir.join(nome)] {
                if c.exists() {
                    return Some(c);
                }
            }
        }
    }
    procurar_no_path(if cfg!(windows) {
        "rclone.exe"
    } else {
        "rclone"
    })
}

/// Encontra `fusermount3` ou `fusermount` no PATH (Linux).
#[must_use]
pub fn find_fusermount() -> Option<PathBuf> {
    for bin in ["fusermount3", "fusermount"] {
        if let Some(p) = procurar_no_path(bin) {
            return Some(p);
        }
    }
    None
}

fn procurar_no_path(bin: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Verifica em `/proc/mounts` se `target` esta montado no Linux.
#[must_use]
pub fn is_linux_mount(target: &Path) -> bool {
    let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
        return false;
    };
    is_mount_in_proc_mounts(&mounts, target)
}

fn is_mount_in_proc_mounts(proc_mounts: &str, target: &Path) -> bool {
    let alvo = target.to_string_lossy();
    let alvo_norm = alvo.trim_end_matches('/');
    proc_mounts.lines().any(|linha| {
        linha
            .split(' ')
            .nth(1)
            .is_some_and(|p| p.replace("\\040", " ").trim_end_matches('/') == alvo_norm)
    })
}

/// Retorna `true` se o suporte FUSE/WinFsp + rclone esta pronto nesta plataforma.
#[must_use]
pub fn winfsp_installed(rclone_hint: Option<&Path>) -> bool {
    if cfg!(target_os = "linux") {
        return find_fusermount().is_some() && find_rclone(rclone_hint).is_some();
    }
    let candidatos = [
        r"C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll",
        r"C:\Program Files\WinFsp\bin\winfsp-x64.dll",
    ];
    candidatos.iter().any(|p| Path::new(p).exists())
}

/// Verifica se a unidade (pasta no Linux ou letra no Windows) ja esta em uso.
#[must_use]
pub async fn drive_exists(target: &str) -> bool {
    if cfg!(target_os = "linux") {
        let p = if target.trim().is_empty() {
            PathBuf::from(mount_padrao_linux())
        } else {
            PathBuf::from(target)
        };
        return is_linux_mount(&p);
    }
    let letra = normalizar_letra_windows(target);
    let raiz = format!("{letra}:\\");
    tokio::time::timeout(Duration::from_secs(3), tokio::fs::metadata(&raiz))
        .await
        .map_or(true, |res| match res {
            Ok(_) => true,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        })
}

/// Lista letras livres no Windows (`D`..`Z`) ou o ponto padrao `~/InfinityDisk` no Linux.
#[must_use]
pub async fn free_letters(skip: Option<&str>) -> Vec<String> {
    if cfg!(target_os = "linux") {
        return vec![mount_padrao_linux()];
    }
    let mut livres = Vec::new();
    for c in b'D'..=b'Z' {
        let l = (c as char).to_string();
        if skip == Some(l.as_str()) {
            continue;
        }
        if !drive_exists(&l).await {
            livres.push(l);
        }
    }
    livres
}

fn normalizar_letra_windows(raw: &str) -> String {
    let l: String = raw
        .chars()
        .filter(char::is_ascii_alphabetic)
        .take(1)
        .collect::<String>()
        .to_ascii_uppercase();
    if l.is_empty() {
        "T".to_string()
    } else {
        l
    }
}

/// Monta a lista de argumentos do `rclone mount` (puro e testavel em qualquer OS).
#[must_use]
pub fn montar_args_rclone(
    opts: &OpcoesMontagem,
    cache_dir: &Path,
    empty_conf: &Path,
    is_linux: bool,
) -> Vec<String> {
    let mount_target = if is_linux {
        opts.letter.clone()
    } else {
        format!("{}:", normalizar_letra_windows(&opts.letter))
    };
    let mut args = vec![
        "mount".to_string(),
        ":webdav:".to_string(),
        mount_target,
        format!("--webdav-url=http://127.0.0.1:{}/", opts.port),
        format!("--webdav-bearer-token={}", opts.token),
        "--webdav-vendor=other".to_string(),
    ];
    if opts.com_cache {
        args.push("--vfs-cache-mode=full".to_string());
        args.push(format!(
            "--vfs-cache-max-size={}G",
            opts.cache_size_gb.max(1)
        ));
        args.push("--vfs-cache-max-age=168h".to_string());
        args.push("--vfs-write-back=3s".to_string());
    } else {
        args.push("--vfs-cache-mode=off".to_string());
    }
    args.extend([
        "--vfs-read-chunk-size=16M".to_string(),
        "--vfs-read-chunk-size-limit=256M".to_string(),
        "--buffer-size=1M".to_string(),
        "--dir-cache-time=2s".to_string(),
        "--poll-interval=0".to_string(),
        "--timeout=2h".to_string(),
        "--contimeout=30s".to_string(),
        "--low-level-retries=20".to_string(),
        "--transfers=2".to_string(),
        format!("--cache-dir={}", cache_dir.display()),
    ]);
    if !is_linux {
        let label = if opts.label.trim().is_empty() {
            "InfinityDisk"
        } else {
            opts.label.as_str()
        };
        args.push(format!("--volname={label}"));
        args.push("-o".to_string());
        args.push("FileSystemName=InfinityDisk".to_string());
    }
    args.extend([
        "--log-level=NOTICE".to_string(),
        "--no-checksum".to_string(),
        format!("--config={}", empty_conf.display()),
    ]);
    args
}

/// Remove caches antigos do `rclone` que nao tem envios pendentes (`"Dirty": true`), iterativamente.
#[must_use]
pub fn limpar_cache_antigo(cache_dir: &Path, manter: Option<&str>) -> ResumoLimpezaCache {
    let mut resumo = ResumoLimpezaCache::default();
    let dados = cache_dir.join("vfs");
    let meta = cache_dir.join("vfsMeta");
    let Ok(entries) = fs::read_dir(&dados) else {
        return resumo;
    };
    for ent in entries.flatten().take(500) {
        let nome = ent.file_name().to_string_lossy().to_string();
        if manter == Some(nome.as_str()) {
            continue;
        }
        if pasta_tem_dirty(&meta.join(&nome)) {
            resumo.mantidas += 1;
            continue;
        }
        resumo.bytes = resumo
            .bytes
            .saturating_add(tamanho_pasta_iter(&dados.join(&nome)));
        let _ = fs::remove_dir_all(dados.join(&nome));
        let _ = fs::remove_dir_all(meta.join(&nome));
        resumo.apagados += 1;
    }
    resumo
}

fn tamanho_pasta_iter(raiz: &Path) -> u64 {
    let mut total = 0u64;
    let mut pilha = vec![raiz.to_path_buf()];
    let mut vistos = 0usize;
    while let Some(dir) = pilha.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            vistos += 1;
            if vistos > MAX_CACHE_WALK_ENTRIES {
                return total;
            }
            let p = ent.path();
            if let Ok(md) = ent.metadata() {
                if md.is_dir() {
                    pilha.push(p);
                } else {
                    total = total.saturating_add(md.len());
                }
            }
        }
    }
    total
}

fn pasta_tem_dirty(raiz: &Path) -> bool {
    let mut pilha = vec![raiz.to_path_buf()];
    let mut vistos = 0usize;
    while let Some(dir) = pilha.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            vistos += 1;
            if vistos > MAX_CACHE_WALK_ENTRIES {
                return true;
            }
            let p = ent.path();
            if p.is_dir() {
                pilha.push(p);
            } else if let Ok(txt) = fs::read_to_string(&p) {
                if txt.contains("\"Dirty\": true") || txt.contains("\"Dirty\":true") {
                    return true;
                }
            }
        }
    }
    false
}

/// Caminhos de diretorios temporarios exigidos pelo Windows Installer (MSI).
/// Corrige erro MSI 2203 / 1603 (`0x80030003 STG_E_PATHNOTFOUND`) em Windows customizados (ex.: `KernelOS`).
#[must_use]
pub fn windows_installer_dirs(system_root: &Path) -> [PathBuf; 3] {
    [
        system_root.join("SystemTemp"),
        system_root
            .join("System32")
            .join("config")
            .join("systemprofile")
            .join("AppData")
            .join("Local")
            .join("Temp"),
        system_root.join("Installer"),
    ]
}

/// Garante a existencia dos diretorios do Windows Installer antes de executar `msiexec`.
///
/// # Errors
/// Retorna erro se nao tiver permissao para criar algum dos diretorios sob `%SystemRoot%`.
pub fn ensure_windows_installer_dirs() -> Result<Vec<PathBuf>, String> {
    let root = std::env::var("SystemRoot")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| r"C:\Windows".to_string());
    ensure_windows_installer_dirs_em(Path::new(&root))
}

fn ensure_windows_installer_dirs_em(system_root: &Path) -> Result<Vec<PathBuf>, String> {
    let dirs = windows_installer_dirs(system_root);
    let mut criados = Vec::with_capacity(dirs.len());
    for dir in dirs {
        fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "Falha ao garantir diretorio do Windows Installer ({}): {e}",
                dir.display()
            )
        })?;
        criados.push(dir);
    }
    Ok(criados)
}

#[cfg(windows)]
fn ocultar_janela_win(cmd: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn ocultar_janela_win(_cmd: &mut Command) {}

async fn is_windows_admin() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let script = "$id=[Security.Principal.WindowsIdentity]::GetCurrent(); $pr=New-Object Security.Principal.WindowsPrincipal($id); if($pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)){exit 0} exit 1";
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ocultar_janela_win(&mut cmd);
    cmd.status().await.is_ok_and(|s| s.success())
}

/// Decodifica log do `msiexec` (UTF-16LE ou UTF-8) e extrai as ultimas linhas de erro real.
#[must_use]
pub fn ler_detalhe_log_msi(log_path: &Path) -> String {
    let Ok(raw) = fs::read(log_path) else {
        return String::new();
    };
    let txt = if raw.len() >= 2 && raw[0] == 0xff && raw[1] == 0xfe {
        let u16s: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(&raw).into_owned()
    };
    let hits: Vec<String> = txt
        .lines()
        .filter(|l| {
            let b = l.to_ascii_lowercase();
            (b.contains("msi (s)") && b.contains("error "))
                || b.contains("installation failed")
                || b.contains("return value 3")
                || b.contains("erro ")
        })
        .map(|l| l.trim().chars().take(180).collect())
        .collect();
    let ini = hits.len().saturating_sub(2);
    hits[ini..].join(" | ")
}

fn montar_script_elevado_winfsp(msi_path: &Path, log_path: &Path, system_root: &Path) -> String {
    let criar_dirs: Vec<String> = windows_installer_dirs(system_root)
        .into_iter()
        .map(|d| {
            let esc = d.to_string_lossy().replace('\'', "''");
            format!("if(-not(Test-Path '{esc}')){{New-Item -ItemType Directory -Force -Path '{esc}'|Out-Null}}")
        })
        .collect();
    let msiexec = system_root
        .join("System32")
        .join("msiexec.exe")
        .to_string_lossy()
        .replace('\'', "''");
    let msi_esc = msi_path.to_string_lossy().replace('\'', "''");
    let log_esc = log_path.to_string_lossy().replace('\'', "''");
    let prefixo = criar_dirs.join("; ");
    format!(
        "try {{ {prefixo}; $p = Start-Process -FilePath '{msiexec}' -ArgumentList @('/i','\"{msi_esc}\"','/passive','/norestart','/l*v','\"{log_esc}\"') -Verb RunAs -Wait -PassThru; exit $p.ExitCode }} catch {{ if ($_.Exception.NativeErrorCode) {{ exit $_.Exception.NativeErrorCode }} exit 1223 }}"
    )
}

async fn executar_msi_winfsp(
    msi_path: &Path,
    log_path: &Path,
    system_root: &Path,
    elevated: bool,
) -> i32 {
    if elevated {
        let msiexec = system_root.join("System32").join("msiexec.exe");
        return Command::new(msiexec)
            .args([
                "/i",
                &msi_path.to_string_lossy(),
                "/passive",
                "/norestart",
                "/l*v",
                &log_path.to_string_lossy(),
            ])
            .status()
            .await
            .ok()
            .and_then(|s| s.code())
            .unwrap_or(-1);
    }
    let script = montar_script_elevado_winfsp(msi_path, log_path, system_root);
    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &script,
    ]);
    ocultar_janela_win(&mut cmd);
    cmd.status().await.ok().and_then(|s| s.code()).unwrap_or(-1)
}

async fn executar_winget_winfsp() -> i32 {
    Command::new("winget.exe")
        .args([
            "install",
            "--id",
            "WinFsp.WinFsp",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ])
        .status()
        .await
        .ok()
        .and_then(|s| s.code())
        .unwrap_or(-1)
}

/// Instala o `WinFsp` no Windows: garante diretorios MSI (corrige erro 2203/1603 em KernelOS),
/// copia o MSI para `%TEMP%`, roda `msiexec.exe` direto se ja for Admin ou via `-Verb RunAs`,
/// captura erro real do log MSI e usa fallback `winget` se nao foi cancelado pelo usuario (`1223`).
/// No Linux apenas confirma se `fusermount3` + `rclone` estao disponiveis.
///
/// # Errors
/// Retorna erro detalhado se a instalacao falhar ou se o usuario recusar o UAC.
pub async fn instalar_winfsp(
    rclone_hint: Option<&Path>,
    winfsp_msi: Option<&Path>,
) -> Result<bool, String> {
    if cfg!(target_os = "linux") {
        return winfsp_installed(rclone_hint)
            .then_some(true)
            .ok_or_else(|| {
                "Instale rclone e fuse3 no Linux: sudo apt install rclone fuse3".to_string()
            });
    }
    if winfsp_installed(rclone_hint) {
        return Ok(true);
    }
    let root_str = std::env::var("SystemRoot")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| r"C:\Windows".to_string());
    let system_root = PathBuf::from(&root_str);
    let log_path = std::env::temp_dir().join("infinitydisk-winfsp.log");
    let mut code = -1i32;
    let mut detalhe = String::new();

    if let Some(msi) = winfsp_msi.filter(|p| p.exists()) {
        let tmp_msi = std::env::temp_dir().join("infinitydisk-winfsp.msi");
        let alvo = if fs::copy(msi, &tmp_msi).is_ok() {
            tmp_msi.as_path()
        } else {
            msi
        };
        let _ = ensure_windows_installer_dirs();
        let elevated = is_windows_admin().await;
        code = executar_msi_winfsp(alvo, &log_path, &system_root, elevated).await;
        if winfsp_installed(rclone_hint) {
            return Ok(true);
        }
        detalhe = ler_detalhe_log_msi(&log_path);
    }
    if code != 1223 && !winfsp_installed(rclone_hint) {
        let wg_code = executar_winget_winfsp().await;
        if winfsp_installed(rclone_hint) {
            return Ok(true);
        }
        if code == -1 {
            code = wg_code;
        }
    }
    if code == 1223 {
        return Err(
            "Permissao negada ou cancelada pelo Windows (1223). Clique em \"Instalar WinFsp\" e depois em \"Sim\"."
                .to_string(),
        );
    }
    let extra = if detalhe.is_empty() {
        String::new()
    } else {
        format!(" {detalhe}")
    };
    Err(format!(
        "O WinFsp nao foi instalado (codigo {code}).{extra} Instale manualmente pelo site winfsp.dev se persistir."
    ))
}

/// Controlador de montagem (`rclone mount` ou `net use` no Windows).
pub struct Mounter {
    pub rclone_hint: Option<PathBuf>,
    pub cache_dir: PathBuf,
    pub mode: Option<ModoMontagem>,
    pub letter: Option<String>,
    child: Option<Child>,
}

impl Mounter {
    /// Cria um novo gerenciador de montagem.
    #[must_use]
    pub fn novo(rclone_hint: Option<PathBuf>, cache_dir: PathBuf) -> Self {
        Self {
            rclone_hint,
            cache_dir,
            mode: None,
            letter: None,
            child: None,
        }
    }

    /// Indica se o binario `rclone` esta disponivel.
    #[must_use]
    pub fn has_rclone(&self) -> bool {
        find_rclone(self.rclone_hint.as_deref()).is_some()
    }

    /// Verifica se o processo filho do `rclone` ainda esta vivo; limpa estado se morreu.
    pub fn verificar_vivo(&mut self) -> bool {
        if let Some(ref mut ch) = self.child {
            if let Ok(Some(_)) = ch.try_wait() {
                self.child = None;
                self.mode = None;
                self.letter = None;
                return false;
            }
            return true;
        }
        self.mode == Some(ModoMontagem::Netuse)
    }

    fn garantir_empty_conf(&self) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.cache_dir)
            .map_err(|e| format!("Falha ao criar pasta de cache: {e}"))?;
        let conf = self.cache_dir.join("rclone-vazio.conf");
        if !conf.exists() {
            fs::write(&conf, "").map_err(|e| format!("Falha ao criar rclone-vazio.conf: {e}"))?;
        }
        Ok(conf)
    }

    /// Monta o servidor `WebDAV` local como unidade/pasta do sistema.
    ///
    /// # Errors
    /// Retorna erro se a pasta/letra estiver ocupada, faltar `rclone`/`fuse3`, ou o mount expirar.
    pub async fn mount(
        &mut self,
        mut opts: OpcoesMontagem,
    ) -> Result<(ModoMontagem, String), String> {
        if cfg!(target_os = "linux") {
            let alvo = if Path::new(&opts.letter).is_absolute() {
                PathBuf::from(&opts.letter)
            } else {
                PathBuf::from(mount_padrao_linux())
            };
            limpar_fuse_orfao_linux(&alvo).await;
            if is_linux_mount(&alvo) {
                return Err(format!("A pasta {} ja esta montada.", alvo.display()));
            }
            let rclone_bin = find_rclone(self.rclone_hint.as_deref()).ok_or_else(|| {
                "rclone nao encontrado. Instale com: sudo apt install rclone fuse3".to_string()
            })?;
            if find_fusermount().is_none() {
                return Err(
                    "fusermount3/fusermount nao encontrado. Instale com: sudo apt install fuse3"
                        .to_string(),
                );
            }
            fs::create_dir_all(&alvo)
                .map_err(|e| format!("Falha ao criar pasta de montagem: {e}"))?;
            opts.letter = alvo.to_string_lossy().to_string();
            return self.montar_rclone(&rclone_bin, &opts, true).await;
        }
        let letra = normalizar_letra_windows(&opts.letter);
        opts.letter.clone_from(&letra);
        if drive_exists(&letra).await {
            return Err(format!("A letra {letra}: ja esta em uso. Escolha outra."));
        }
        if let Some(rclone_bin) = find_rclone(self.rclone_hint.as_deref()) {
            if winfsp_installed(self.rclone_hint.as_deref()) {
                return self.montar_rclone(&rclone_bin, &opts, false).await;
            }
        }
        self.montar_net_use(&letra, opts.port).await
    }

    async fn montar_rclone(
        &mut self,
        rclone_bin: &Path,
        opts: &OpcoesMontagem,
        is_linux: bool,
    ) -> Result<(ModoMontagem, String), String> {
        let empty_conf = self.garantir_empty_conf()?;
        let args = montar_args_rclone(opts, &self.cache_dir, &empty_conf, is_linux);
        let mut cmd = Command::new(rclone_bin);
        cmd.args(&args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ocultar_janela_win(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Falha ao iniciar rclone: {e}"))?;
        let ultimo_erro = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let err_clone = std::sync::Arc::clone(&ultimo_erro);
            tokio::spawn(async move {
                let mut linhas = BufReader::new(stderr).lines();
                while let Ok(Some(l)) = linhas.next_line().await {
                    let limpo = l.trim();
                    if !limpo.is_empty() && !eh_ruido_rclone(limpo) {
                        if let Ok(mut g) = err_clone.lock() {
                            *g = limpo.to_string();
                        }
                    }
                }
            });
        }
        for _ in 0..MAX_WAIT_MOUNT_TICKS {
            if let Ok(Some(status)) = child.try_wait() {
                let msg = ultimo_erro
                    .lock()
                    .map_or_else(|_| String::new(), |g| g.clone());
                return Err(format!("rclone saiu ({status}): {msg}"));
            }
            if drive_exists(&opts.letter).await {
                self.child = Some(child);
                self.mode = Some(ModoMontagem::Rclone);
                self.letter = Some(opts.letter.clone());
                return Ok((ModoMontagem::Rclone, opts.letter.clone()));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let _ = child.kill().await;
        let msg = ultimo_erro
            .lock()
            .map_or_else(|_| String::new(), |g| g.clone());
        Err(format!(
            "Tempo esgotado esperando a unidade aparecer. {msg}"
        ))
    }

    async fn montar_net_use(
        &mut self,
        letra: &str,
        port: u16,
    ) -> Result<(ModoMontagem, String), String> {
        let mut sc = Command::new("sc");
        sc.args(["start", "WebClient"]);
        ocultar_janela_win(&mut sc);
        let _ = sc.status().await;
        let mut net = Command::new("net");
        net.args([
            "use",
            &format!("{letra}:"),
            &format!("http://127.0.0.1:{port}/"),
            "/persistent:no",
        ]);
        ocultar_janela_win(&mut net);
        let out = net
            .output()
            .await
            .map_err(|e| format!("Falha ao executar net use: {e}"))?;
        if !out.status.success() {
            let txt = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "Falha no modo nativo (net use): {}. Instale o WinFsp para o modo completo.",
                txt.trim()
            ));
        }
        self.mode = Some(ModoMontagem::Netuse);
        self.letter = Some(letra.to_string());
        Ok((ModoMontagem::Netuse, letra.to_string()))
    }

    /// Desmonta a unidade e encerra apenas o processo `rclone` iniciado por esta instancia.
    pub async fn unmount(&mut self) -> Result<(), String> {
        let letter = self.letter.clone();
        let mode = self.mode;
        if mode == Some(ModoMontagem::Netuse) {
            if let Some(ref l) = letter {
                let mut net = Command::new("net");
                net.args(["use", &format!("{l}:"), "/delete", "/y"]);
                ocultar_janela_win(&mut net);
                let status = net.status().await.map_err(|e| e.to_string())?;
                if !status.success() && drive_exists(l).await {
                    return Err(format!("Nao foi possivel desconectar {l}:"));
                }
            }
        }
        if cfg!(target_os = "linux") {
            if let Some(ref alvo) = letter {
                if let Some(fm) = find_fusermount() {
                    let ok = Command::new(&fm)
                        .args(["-u", alvo])
                        .status()
                        .await
                        .is_ok_and(|s| s.success());
                    if !ok {
                        let _ = Command::new(&fm).args(["-uz", alvo]).status().await;
                    }
                }
            }
        }
        if let Some(ch) = self.child.as_mut() {
            if ch.try_wait().map_err(|e| e.to_string())?.is_none() {
                let kill = ch.start_kill();
                tokio::time::timeout(Duration::from_secs(10), ch.wait())
                    .await
                    .map_err(|_| format!("O rclone nao encerrou em 10 segundos: {kill:?}"))?
                    .map_err(|e| format!("Erro ao aguardar o rclone: {e}"))?;
            }
        }
        self.child = None;
        self.letter = None;
        self.mode = None;
        Ok(())
    }
}

async fn limpar_fuse_orfao_linux(alvo: &Path) {
    if !is_linux_mount(alvo) {
        return;
    }
    let morto = match tokio::fs::metadata(alvo).await {
        Ok(_) => false,
        Err(e) => matches!(e.raw_os_error(), Some(107 | 5)), // ENOTCONN | EIO
    };
    if morto {
        if let Some(fm) = find_fusermount() {
            let _ = Command::new(&fm)
                .args(["-uz", &alvo.to_string_lossy()])
                .status()
                .await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
}

fn eh_ruido_rclone(linha: &str) -> bool {
    let baixa = linha.to_ascii_lowercase();
    baixa.contains("can't change size without --vfs-cache-mode")
        || baixa.contains("is recommended for this remote")
        || baixa.contains("symlinks not supported")
        || baixa.contains("have no hashes in common")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_mounts_e_args_rclone() {
        let sample = "tmpfs /run tmpfs rw 0 0\n:webdav: /home/yuri/InfinityDisk fuse.rclone rw 0 0\n:webdav: /home/yuri/Meu\\040Disco fuse.rclone rw 0 0\n";
        assert!(is_mount_in_proc_mounts(
            sample,
            Path::new("/home/yuri/InfinityDisk")
        ));
        assert!(is_mount_in_proc_mounts(
            sample,
            Path::new("/home/yuri/Meu Disco")
        ));
        assert!(!is_mount_in_proc_mounts(
            sample,
            Path::new("/home/yuri/Outro")
        ));

        let opts = OpcoesMontagem {
            letter: "/home/yuri/InfinityDisk".to_string(),
            port: 43210,
            token: "abc".to_string(),
            label: "InfinityDisk".to_string(),
            cache_size_gb: 15,
            com_cache: false,
        };
        let args_linux =
            montar_args_rclone(&opts, Path::new("/tmp/c"), Path::new("/tmp/e.conf"), true);
        assert!(args_linux.contains(&"--dir-cache-time=2s".to_string()));
        assert!(args_linux.contains(&"--vfs-cache-mode=off".to_string()));
        assert!(!args_linux.iter().any(|a| a.starts_with("--volname=")));

        let opts_win = OpcoesMontagem {
            letter: "z".to_string(),
            com_cache: true,
            ..opts
        };
        let args_win =
            montar_args_rclone(&opts_win, Path::new("C:/c"), Path::new("C:/e.conf"), false);
        assert!(args_win.contains(&"Z:".to_string()));
        assert!(args_win.contains(&"--vfs-cache-mode=full".to_string()));
        assert!(args_win.contains(&"--vfs-cache-max-size=15G".to_string()));
        assert!(args_win.contains(&"--volname=InfinityDisk".to_string()));
    }

    #[test]
    fn limpeza_cache_antigo_preserva_dirty() -> Result<(), String> {
        let base =
            std::env::temp_dir().join(format!("infinitydisk-cache-clean-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("vfs/limpo")).map_err(|e| e.to_string())?;
        fs::create_dir_all(base.join("vfsMeta/limpo")).map_err(|e| e.to_string())?;
        fs::write(base.join("vfs/limpo/a.bin"), vec![1u8; 100]).map_err(|e| e.to_string())?;
        fs::write(base.join("vfsMeta/limpo/a.bin"), r#"{"Dirty": false}"#)
            .map_err(|e| e.to_string())?;

        fs::create_dir_all(base.join("vfs/pendente")).map_err(|e| e.to_string())?;
        fs::create_dir_all(base.join("vfsMeta/pendente")).map_err(|e| e.to_string())?;
        fs::write(base.join("vfs/pendente/b.bin"), vec![2u8; 50]).map_err(|e| e.to_string())?;
        fs::write(base.join("vfsMeta/pendente/b.bin"), r#"{"Dirty": true}"#)
            .map_err(|e| e.to_string())?;

        let r = limpar_cache_antigo(&base, None);
        assert_eq!(r.apagados, 1);
        assert_eq!(r.bytes, 100);
        assert_eq!(r.mantidas, 1);
        assert!(!base.join("vfs/limpo").exists());
        assert!(base.join("vfs/pendente").exists());

        let _ = fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn garante_diretorios_windows_installer_msi() -> Result<(), String> {
        let base =
            std::env::temp_dir().join(format!("infinitydisk-msi-dirs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let criados = ensure_windows_installer_dirs_em(&base)?;
        assert_eq!(criados.len(), 3);
        assert!(base.join("SystemTemp").is_dir());
        assert!(base
            .join("System32/config/systemprofile/AppData/Local/Temp")
            .is_dir());
        assert!(base.join("Installer").is_dir());

        let log_file = base.join("msi.log");
        let script =
            montar_script_elevado_winfsp(Path::new(r"C:\app\winfsp.msi"), &log_file, &base);
        assert!(script.contains("SystemTemp"));
        assert!(script.contains("Installer"));
        assert!(script.contains("msiexec.exe"));
        assert!(script.contains("/l*v"));

        // Decodifica log UTF-16LE do msiexec e extrai erro real.
        let sample = "Info\r\nMSI (s) (10:20) Error 2203. Database failed\r\nAction ended: Return value 3.\r\n";
        let mut utf16 = vec![0xffu8, 0xfe];
        for u in sample.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&log_file, utf16).map_err(|e| e.to_string())?;
        let det = ler_detalhe_log_msi(&log_file);
        assert!(det.contains("2203"));
        assert!(det.contains("Return value 3"));

        let _ = fs::remove_dir_all(&base);
        Ok(())
    }
}
