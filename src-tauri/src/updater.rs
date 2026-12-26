//! Atualizacao automatica via `tauri-plugin-updater` v2 (`latest.json`) com fallback
//! inteligente para a API do GitHub Releases (`/releases/latest`) quando a `pubkey`
//! de assinatura ainda nao estiver configurada neste build.

use serde::{Deserialize, Serialize};
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

pub const ENDPOINT_RELEASES: &str =
    "https://github.com/FutureBilionare/InfinityDisk/releases/latest/download/latest.json";
pub const API_GITHUB_LATEST: &str =
    "https://api.github.com/repos/FutureBilionare/InfinityDisk/releases/latest";
pub const URL_GITHUB_RELEASES: &str =
    "https://github.com/FutureBilionare/InfinityDisk/releases/latest";

/// Estado de atualizacao exibido pela interface (`Nova versao X.Y.Z disponivel`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoAtualizacao {
    pub disponivel: bool,
    pub versao_atual: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versao_nova: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notas: Option<String>,
    pub baixando: bool,
    pub progresso_pct: u8,
    pub modo_assistido: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url_release: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub erro: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

/// Estado base antes de consultar o endpoint de releases.
#[must_use]
pub fn info_inicial() -> InfoAtualizacao {
    InfoAtualizacao {
        disponivel: false,
        versao_atual: env!("CARGO_PKG_VERSION").to_string(),
        versao_nova: None,
        notas: None,
        baixando: false,
        progresso_pct: 0,
        modo_assistido: false,
        url_release: None,
        erro: None,
    }
}

/// Verifica se `tauri.conf.json` possui uma `pubkey` de assinatura configurada.
#[must_use]
pub fn pubkey_configurada(app: &AppHandle) -> bool {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|v| v.get("pubkey"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn parse_semver_tripla(v: &str) -> Option<(u64, u64, u64)> {
    let limpo = v.trim().trim_start_matches(['v', 'V']);
    let core = limpo.split(['-', '+']).next().unwrap_or(limpo);
    let mut it = core.split('.');
    let major = it.next()?.parse::<u64>().ok()?;
    let minor = it.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = it.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// Retorna `true` se `candidata` representa uma versao estritamente maior que `atual`.
#[must_use]
pub fn versao_mais_nova(atual: &str, candidata: &str) -> bool {
    match (parse_semver_tripla(atual), parse_semver_tripla(candidata)) {
        (Some(a), Some(c)) => c > a,
        _ => false,
    }
}

fn escolher_url_download(rel: &GithubRelease, windows: bool) -> Option<String> {
    let sufixo = if windows {
        "_x64-setup.exe"
    } else {
        "_amd64.AppImage"
    };
    rel.assets
        .iter()
        .find(|a| a.name.ends_with(sufixo) && !a.browser_download_url.is_empty())
        .map(|a| a.browser_download_url.clone())
}

async fn consultar_github_releases_api() -> Result<InfoAtualizacao, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(format!("InfinityDisk/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("Falha ao iniciar cliente HTTP de atualizacao: {e}"))?;
    let resp = client
        .get(API_GITHUB_LATEST)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Falha ao consultar GitHub Releases: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub Releases respondeu HTTP {}", resp.status()));
    }
    let rel: GithubRelease = resp
        .json()
        .await
        .map_err(|e| format!("Resposta invalida do GitHub Releases: {e}"))?;
    let mut info = info_inicial();
    info.modo_assistido = true;
    let nova = rel
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if versao_mais_nova(&info.versao_atual, &nova) {
        let Some(url) = escolher_url_download(&rel, cfg!(windows)) else {
            return Ok(info);
        };
        info.disponivel = true;
        info.versao_nova = Some(nova);
        info.notas = rel
            .body
            .as_deref()
            .map(|b| b.trim().chars().take(600).collect())
            .filter(|s: &String| !s.is_empty());
        info.url_release = Some(url);
    }
    Ok(info)
}

async fn fallback_github_com_log(app: &AppHandle, motivo: &str) -> InfoAtualizacao {
    match consultar_github_releases_api().await {
        Ok(mut info) => {
            if info.disponivel {
                let _ = app.emit("atualizacao", &info);
            } else {
                info.erro = Some(motivo.to_string());
            }
            info
        }
        Err(e) => {
            let mut info = info_inicial();
            info.modo_assistido = true;
            info.erro = Some(format!("{motivo} | Fallback GitHub indisponivel: {e}"));
            info
        }
    }
}

/// Consulta `latest.json` via `tauri-plugin-updater` quando `pubkey` esta configurada;
/// caso contrario (ou se o manifesto assinado ainda nao existir), usa fallback na API do GitHub Releases.
///
/// # Errors
/// Retorna erro apenas em falhas irrecuperaveis; sem rede ou sem `pubkey` devolve `Ok(InfoAtualizacao)`
/// com diagnostico claro sem derrubar o app.
pub async fn verificar_atualizacao(
    app: &AppHandle,
) -> Result<(InfoAtualizacao, Option<String>), String> {
    if !pubkey_configurada(app) {
        let aviso = "Updater assinado sem pubkey no build; usando verificacao assistida via GitHub Releases.";
        let info = fallback_github_com_log(app, aviso).await;
        return Ok((info, Some(aviso.to_string())));
    }
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            let aviso =
                format!("Updater nativo indisponivel ({e}); usando fallback GitHub Releases.");
            let info = fallback_github_com_log(app, &aviso).await;
            return Ok((info, Some(aviso)));
        }
    };
    match updater.check().await {
        Ok(Some(upd)) => {
            let mut info = info_inicial();
            info.disponivel = true;
            info.versao_nova = Some(upd.version.clone());
            info.notas.clone_from(&upd.body);
            info.url_release = Some(URL_GITHUB_RELEASES.to_string());
            let _ = app.emit("atualizacao", &info);
            Ok((info, None))
        }
        Ok(None) => Ok((info_inicial(), None)),
        Err(e) => {
            let aviso = format!("latest.json indisponivel ({e}); usando fallback GitHub Releases.");
            let info = fallback_github_com_log(app, &aviso).await;
            Ok((info, Some(aviso)))
        }
    }
}

/// Baixa, verifica assinatura e instala a atualizacao (reiniciando o app automaticamente),
/// ou abre a pagina/instalador da release no navegador quando operando no modo assistido (sem `pubkey`).
///
/// # Errors
/// Retorna erro se nao houver atualizacao disponivel ou se o download/abertura falhar.
pub async fn instalar_atualizacao(app: &AppHandle) -> Result<InfoAtualizacao, String> {
    if !pubkey_configurada(app) {
        return abrir_atualizacao_assistida(app).await;
    }
    let Ok(updater) = app.updater() else {
        return abrir_atualizacao_assistida(app).await;
    };
    let check_res = updater.check().await;
    let Ok(Some(upd)) = check_res else {
        if check_res.is_err() {
            return abrir_atualizacao_assistida(app).await;
        }
        return Err("Voce ja esta na versao mais recente.".to_string());
    };
    baixar_e_reiniciar(app, upd).await
}

async fn abrir_atualizacao_assistida(app: &AppHandle) -> Result<InfoAtualizacao, String> {
    let info = consultar_github_releases_api().await?;
    if !info.disponivel {
        return Err("Voce ja esta na versao mais recente.".to_string());
    }
    let url = info
        .url_release
        .clone()
        .unwrap_or_else(|| URL_GITHUB_RELEASES.to_string());
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("Falha ao abrir link da atualizacao: {e}"))?;
    Ok(info)
}

async fn baixar_e_reiniciar(
    app: &AppHandle,
    upd: tauri_plugin_updater::Update,
) -> Result<InfoAtualizacao, String> {
    let mut info = InfoAtualizacao {
        disponivel: true,
        versao_atual: env!("CARGO_PKG_VERSION").to_string(),
        versao_nova: Some(upd.version.clone()),
        notas: upd.body.clone(),
        baixando: true,
        progresso_pct: 0,
        modo_assistido: false,
        url_release: Some(URL_GITHUB_RELEASES.to_string()),
        erro: None,
    };
    let _ = app.emit("atualizacao", &info);
    let app_prog = app.clone();
    let info_prog = info.clone();
    let mut baixado = 0u64;
    let mut ultimo_pct = 255u8;
    let bytes = upd
        .download(
            move |chunk_len, total_opt| {
                baixado = baixado.saturating_add(chunk_len as u64);
                let pct = total_opt.filter(|&t| t > 0).map_or(0, |t| {
                    u8::try_from((baixado.saturating_mul(100) / t).min(100)).unwrap_or(100)
                });
                if pct != ultimo_pct {
                    ultimo_pct = pct;
                    let mut st = info_prog.clone();
                    st.progresso_pct = pct;
                    let _ = app_prog.emit("atualizacao", &st);
                }
            },
            || {},
        )
        .await
        .map_err(|e| format!("Falha ao baixar/instalar atualizacao: {e}"))?;
    use tauri::Manager;
    let state = app.state::<crate::AppState>();
    let remontar = cfg!(windows) && state.engine.preparar_atualizacao().await?;
    if let Err(e) = upd.install(bytes) {
        if remontar && state.engine.mount(None).await.is_ok() {
            let _ = std::fs::remove_file(state.engine.marcador_montagem());
        }
        return Err(format!("Falha ao instalar atualização: {e}"));
    }
    info.baixando = false;
    info.progresso_pct = 100;
    let _ = app.emit("atualizacao", &info);
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_inicial_e_endpoint_github_releases() {
        let info = info_inicial();
        assert!(!info.disponivel);
        assert_eq!(info.versao_atual, env!("CARGO_PKG_VERSION"));
        assert!(ENDPOINT_RELEASES.starts_with("https://github.com/FutureBilionare/InfinityDisk/"));
        assert!(ENDPOINT_RELEASES.ends_with("/latest.json"));
    }

    #[test]
    fn comparacao_semver_e_escolha_asset_por_so() {
        assert!(versao_mais_nova("0.10.4", "v0.10.5"));
        assert!(versao_mais_nova("0.10.4", "0.11.0"));
        assert!(versao_mais_nova("0.10.4", "1.0.0"));
        assert!(!versao_mais_nova("0.10.4", "v0.10.4"));
        assert!(!versao_mais_nova("0.10.4", "0.10.3"));
        assert!(!versao_mais_nova("0.10.4", "invalida"));

        let rel = GithubRelease {
            tag_name: "v0.11.0".to_string(),
            body: Some("Novidades".to_string()),
            assets: vec![
                GithubAsset {
                    name: "InfinityDisk_0.11.0_x64-setup.exe".to_string(),
                    browser_download_url: "https://example.com/win.exe".to_string(),
                },
                GithubAsset {
                    name: "InfinityDisk_0.11.0_amd64.AppImage".to_string(),
                    browser_download_url: "https://example.com/linux.AppImage".to_string(),
                },
            ],
        };
        assert_eq!(
            escolher_url_download(&rel, false).as_deref(),
            Some("https://example.com/linux.AppImage")
        );
        assert_eq!(
            escolher_url_download(&rel, true).as_deref(),
            Some("https://example.com/win.exe")
        );
        let mut parcial = rel;
        parcial.assets.remove(0);
        assert!(escolher_url_download(&parcial, true).is_none());
        assert!(escolher_url_download(&parcial, false).is_some());
    }
}
