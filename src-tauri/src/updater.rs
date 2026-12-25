//! Atualizacao automatica via `tauri-plugin-updater` v2 apontando para GitHub Releases (`latest.json`).

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::UpdaterExt;

pub const ENDPOINT_RELEASES: &str =
    "https://github.com/FutureBilionare/InfinityDisk/releases/latest/download/latest.json";

/// Estado de atualizacao exibido pela interface (`Atualizacao disponivel -> Atualizar agora`).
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub erro: Option<String>,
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
        erro: None,
    }
}

/// Consulta `latest.json` no GitHub Releases via `tauri-plugin-updater`.
///
/// # Errors
/// Retorna erro apenas em falhas irrecuperaveis; falta de rede ou assinatura pendente
/// retorna `Ok(InfoAtualizacao)` com `erro` preenchido sem derrubar o app.
pub async fn verificar_atualizacao(app: &AppHandle) -> Result<InfoAtualizacao, String> {
    let mut info = info_inicial();
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            info.erro = Some(format!("Updater nao configurado neste build: {e}"));
            return Ok(info);
        }
    };
    match updater.check().await {
        Ok(Some(upd)) => {
            info.disponivel = true;
            info.versao_nova = Some(upd.version.clone());
            info.notas.clone_from(&upd.body);
            let _ = app.emit("atualizacao", &info);
            Ok(info)
        }
        Ok(None) => Ok(info),
        Err(e) => {
            info.erro = Some(format!("Nao foi possivel verificar atualizacoes: {e}"));
            Ok(info)
        }
    }
}

/// Baixa, verifica assinatura e instala a atualizacao mais recente, emitindo progresso.
///
/// # Errors
/// Retorna erro se nao houver atualizacao disponivel ou se o download/instalacao falhar.
pub async fn instalar_atualizacao(app: &AppHandle) -> Result<InfoAtualizacao, String> {
    let updater = app
        .updater()
        .map_err(|e| format!("Updater indisponivel neste build: {e}"))?;
    let Some(upd) = updater
        .check()
        .await
        .map_err(|e| format!("Falha ao consultar atualizacao: {e}"))?
    else {
        return Err("Voce ja esta na versao mais recente.".to_string());
    };
    let mut info = InfoAtualizacao {
        disponivel: true,
        versao_atual: env!("CARGO_PKG_VERSION").to_string(),
        versao_nova: Some(upd.version.clone()),
        notas: upd.body.clone(),
        baixando: true,
        progresso_pct: 0,
        erro: None,
    };
    let _ = app.emit("atualizacao", &info);
    let app_prog = app.clone();
    let info_prog = info.clone();
    let mut baixado = 0u64;
    upd.download_and_install(
        move |chunk_len, total_opt| {
            baixado = baixado.saturating_add(chunk_len as u64);
            let pct = total_opt.filter(|&t| t > 0).map_or(0, |t| {
                u8::try_from((baixado.saturating_mul(100) / t).min(100)).unwrap_or(100)
            });
            let mut st = info_prog.clone();
            st.progresso_pct = pct;
            let _ = app_prog.emit("atualizacao", &st);
        },
        || {},
    )
    .await
    .map_err(|e| format!("Falha ao baixar/instalar atualizacao: {e}"))?;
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
}
