#![forbid(unsafe_code)]

pub mod cifra;
pub mod config;
pub mod engine;
pub mod index_store;
pub mod mount;
pub mod pastas;
pub mod sync;
pub mod telegram;
pub mod updater;
pub mod webdav;

use config::CaminhosApp;
use engine::{
    CifraInfo, Engine, EstadoRenderer, OpcoesRenderer, SalvarOpcoesPayload, SalvarSyncPayload,
    SyncInfo,
};
use pastas::ArquivoPasta;
use serde::Deserialize;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::WindowEvent;
use tauri::{AppHandle, Manager, RunEvent, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use telegram::{clonador, ConversaTg};
use updater::InfoAtualizacao;

/// Estado gerenciado pelo runtime Tauri contendo a instancia compartilhada do motor Rust.
pub struct AppState {
    pub engine: Arc<Engine>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ApagarPastaPayload {
    ChaveSimples(String),
    Opcoes {
        chave: String,
        #[serde(default = "bool_true", rename = "apagarNoTelegram")]
        apagar_no_telegram: bool,
    },
}

const fn bool_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct TrocarSenhaPayload {
    atual: String,
    nova: String,
}

#[tauri::command]
async fn estado(state: State<'_, AppState>) -> Result<EstadoRenderer, String> {
    Ok(state.engine.estado().await)
}

#[tauri::command]
async fn enviar_codigo(state: State<'_, AppState>, payload: &str) -> Result<Value, String> {
    state.engine.send_code(payload).await
}

#[tauri::command]
async fn entrar(state: State<'_, AppState>, payload: &str) -> Result<Value, String> {
    state.engine.sign_in(payload).await
}

#[tauri::command]
async fn senha(state: State<'_, AppState>, payload: &str) -> Result<Value, String> {
    state.engine.check_password(payload).await
}

#[tauri::command]
async fn qr_iniciar(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.start_qr().await
}

#[tauri::command]
async fn qr_cancelar(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.cancel_qr().await;
    Ok(true)
}

#[tauri::command]
async fn parar_reconexao(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.parar_reconexao().await;
    Ok(true)
}

#[tauri::command]
async fn limpar_previas(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.limpar_previas().await;
    Ok(true)
}

#[tauri::command]
async fn montar(
    state: State<'_, AppState>,
    payload: Option<String>,
) -> Result<EstadoRenderer, String> {
    state.engine.mount(payload).await
}

#[tauri::command]
async fn desmontar(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.unmount().await?;
    Ok(true)
}

#[tauri::command]
async fn instalar_winfsp(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.instalar_winfsp().await
}

#[tauri::command]
async fn abrir_unidade(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    let Some(caminho) = state.engine.caminho_montado().await else {
        return Err("Unidade nao esta montada.".to_string());
    };
    app.opener()
        .open_path(caminho, None::<&str>)
        .map_err(|e| format!("Falha ao abrir unidade: {e}"))?;
    Ok(true)
}

#[tauri::command]
async fn letras(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    Ok(state.engine.refresh_letters().await)
}

#[tauri::command]
async fn backup(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.backup_now().await?;
    Ok(true)
}

#[tauri::command]
async fn chats_clone(state: State<'_, AppState>) -> Result<Vec<ConversaTg>, String> {
    state
        .engine
        .telegram_clonador()
        .await?
        .listar_conversas()
        .await
}

#[tauri::command]
async fn clonar(
    app: AppHandle,
    state: State<'_, AppState>,
    controle: State<'_, clonador::Controle>,
    payload: clonador::Pedido,
) -> Result<(), String> {
    let tg = state.engine.telegram_clonador().await?;
    clonador::executar(&tg, &controle, &app, payload).await
}

#[tauri::command]
fn controlar_clone(controle: State<'_, clonador::Controle>, payload: String) -> Result<(), String> {
    controle.definir(&payload)
}

#[tauri::command]
async fn conversas(state: State<'_, AppState>) -> Result<Vec<ConversaTg>, String> {
    state.engine.listar_conversas().await
}

#[tauri::command]
async fn salvar_sync(
    state: State<'_, AppState>,
    payload: SalvarSyncPayload,
) -> Result<SyncInfo, String> {
    state.engine.salvar_sync(payload).await
}

#[tauri::command]
async fn sincronizar(state: State<'_, AppState>) -> Result<bool, String> {
    let eng = Arc::clone(&state.engine);
    tokio::spawn(async move {
        if let Err(e) = eng.sincronizar().await {
            eng.emitir_erro(&e).await;
        }
    });
    Ok(true)
}

#[tauri::command]
async fn buscar_mudancas(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.buscar_mudancas().await
}

#[tauri::command]
async fn reativar_pasta(state: State<'_, AppState>, payload: &str) -> Result<SyncInfo, String> {
    state.engine.reativar_pasta(payload).await
}

#[tauri::command]
async fn apagar_pasta_completo(
    state: State<'_, AppState>,
    payload: ApagarPastaPayload,
) -> Result<SyncInfo, String> {
    let (chave, apagar_no_telegram) = match payload {
        ApagarPastaPayload::ChaveSimples(c) => (c, true),
        ApagarPastaPayload::Opcoes {
            chave,
            apagar_no_telegram,
        } => (chave, apagar_no_telegram),
    };
    state
        .engine
        .apagar_pasta_completo(&chave, apagar_no_telegram)
        .await
}

#[tauri::command]
async fn listar_arquivos_pasta(
    state: State<'_, AppState>,
    payload: &str,
) -> Result<Vec<ArquivoPasta>, String> {
    state.engine.listar_arquivos_pasta(payload).await
}

#[tauri::command]
async fn obter_miniatura(
    state: State<'_, AppState>,
    payload: &str,
) -> Result<Option<String>, String> {
    state.engine.obter_miniatura(payload).await
}

#[tauri::command]
async fn apagar_arquivos_bulk(
    state: State<'_, AppState>,
    payload: Vec<String>,
) -> Result<Value, String> {
    state.engine.apagar_arquivos_bulk(&payload).await
}

#[tauri::command]
async fn sair(state: State<'_, AppState>) -> Result<bool, String> {
    state.engine.logout().await;
    Ok(true)
}

#[tauri::command]
async fn abrir_dados(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    let dir = state.engine.caminhos.pasta_dados.clone();
    let _ = std::fs::create_dir_all(&dir);
    app.opener()
        .open_path(dir.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("Falha ao abrir pasta de dados: {e}"))?;
    Ok(true)
}

#[tauri::command]
async fn opcoes(state: State<'_, AppState>) -> Result<OpcoesRenderer, String> {
    Ok(state.engine.opcoes().await)
}

#[tauri::command]
async fn salvar_opcoes(
    state: State<'_, AppState>,
    payload: SalvarOpcoesPayload,
) -> Result<Value, String> {
    state.engine.salvar_opcoes(payload).await
}

#[tauri::command]
async fn escolher_pasta_cache(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let padrao = PathBuf::from(state.engine.opcoes().await.pasta_cache);
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Pasta do cache do InfinityDisk")
        .set_directory(padrao)
        .pick_folder(move |escolhida| {
            let _ = tx.send(escolhida.and_then(|fp| fp.into_path().ok()));
        });
    let Ok(Some(caminho)) = rx.await else {
        return Ok(None);
    };
    let validado = state.engine.validar_pasta_cache_escolhida(&caminho).await?;
    Ok(Some(validado))
}

#[tauri::command]
async fn cifra_ligar(
    state: State<'_, AppState>,
    payload: Option<String>,
) -> Result<CifraInfo, String> {
    state
        .engine
        .ligar_cifra(payload.as_deref().unwrap_or(""))
        .await
}

#[tauri::command]
async fn cifra_desligar(state: State<'_, AppState>) -> Result<CifraInfo, String> {
    state.engine.desligar_cifra().await
}

#[tauri::command]
async fn cifra_desbloquear(state: State<'_, AppState>, payload: &str) -> Result<CifraInfo, String> {
    state.engine.desbloquear_cifra(payload).await
}

#[tauri::command]
async fn cifra_trocar(
    state: State<'_, AppState>,
    payload: TrocarSenhaPayload,
) -> Result<CifraInfo, String> {
    state
        .engine
        .trocar_senha_cifra(&payload.atual, &payload.nova)
        .await
}

#[tauri::command]
async fn verificar_atualizacao(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<InfoAtualizacao, String> {
    let (info, aviso) = updater::verificar_atualizacao(&app).await?;
    if let Some(msg) = aviso {
        state.engine.log(msg).await;
    }
    state.engine.definir_atualizacao(info.clone()).await;
    Ok(info)
}

#[tauri::command]
async fn instalar_atualizacao(app: AppHandle) -> Result<InfoAtualizacao, String> {
    updater::instalar_atualizacao(&app).await
}

async fn checar_atualizacao_silencioso(eng: &Arc<Engine>, app: &AppHandle) {
    if let Ok((info, aviso)) = updater::verificar_atualizacao(app).await {
        if let Some(msg) = aviso {
            eng.log(msg).await;
        }
        eng.definir_atualizacao(info).await;
    }
}

#[cfg(target_os = "linux")]
fn garantir_icone_desktop_linux() {
    const ICONE_128: &[u8] = include_bytes!("../icons/128x128.png");
    let Some(data_dir) = dirs::data_local_dir() else {
        return;
    };
    let icone_dir = data_dir.join("icons/hicolor/128x128/apps");
    let icone_path = icone_dir.join("app.infinitydisk.png");
    if !icone_path.exists() && std::fs::create_dir_all(&icone_dir).is_ok() {
        let _ = std::fs::write(&icone_path, ICONE_128);
    }
    let sistema_desktop = PathBuf::from("/usr/share/applications/app.infinitydisk.desktop");
    let apps_dir = data_dir.join("applications");
    let desktop_path = apps_dir.join("app.infinitydisk.desktop");
    if !sistema_desktop.exists() && !desktop_path.exists() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        if std::fs::create_dir_all(&apps_dir).is_ok() {
            let desktop = format!(
                "[Desktop Entry]\nType=Application\nName=InfinityDisk\nExec=\"{}\"\nIcon={}\nStartupWMClass=app.infinitydisk\nNoDisplay=true\nTerminal=false\n",
                exe.display(),
                icone_path.display()
            );
            let _ = std::fs::write(&desktop_path, desktop);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn garantir_icone_desktop_linux() {}

/// Porta local que garante uma unica instancia do app.
const PORTA_INSTANCIA: u16 = 47_653;
const SAUDACAO: &[u8] = b"InfinityDisk\n";

/// `Err(())` quando outra instancia ja esta aberta (ela recebe o pedido de mostrar a janela).
fn reservar_instancia() -> Result<Option<TcpListener>, ()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], PORTA_INSTANCIA));
    if let Ok(l) = TcpListener::bind(addr) {
        return Ok(Some(l));
    }
    let prazo = Duration::from_secs(2);
    let Ok(mut outra) = TcpStream::connect_timeout(&addr, prazo) else {
        return Ok(None);
    };
    let mut resposta = [0u8; 13];
    let eh_nossa = outra.set_read_timeout(Some(prazo)).is_ok()
        && outra.read_exact(&mut resposta).is_ok()
        && resposta == SAUDACAO;
    if eh_nossa {
        Err(())
    } else {
        Ok(None)
    }
}

fn mostrar_janela(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn ouvir_outras_instancias(ouvinte: TcpListener, app: AppHandle) {
    std::thread::spawn(move || {
        for mut conexao in ouvinte.incoming().flatten() {
            if conexao.write_all(SAUDACAO).is_ok() {
                mostrar_janela(&app);
            }
        }
    });
}

/// Icone na bandeja; so com ele o botao X esconde a janela em vez de encerrar.
fn criar_bandeja(app: &AppHandle) -> tauri::Result<()> {
    let abrir = MenuItem::with_id(app, "abrir", "Abrir InfinityDisk", true, None::<&str>)?;
    let fechar = MenuItem::with_id(app, "sair", "Sair", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&abrir, &fechar])?;
    let mut bandeja = TrayIconBuilder::with_id("principal")
        .tooltip("InfinityDisk")
        .menu(&menu)
        .on_menu_event(|app, evento| match evento.id().as_ref() {
            "abrir" => mostrar_janela(app),
            "sair" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|icone, evento| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                ..
            } = evento
            {
                mostrar_janela(icone.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        bandeja = bandeja.icon(icon.clone());
    }
    bandeja.build(app)?;
    Ok(())
}

fn iniciar_tarefas_fundo(eng: Arc<Engine>, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        eng.associar_app(app.clone()).await;
        eng.emitir_estado().await;
        let _ = eng.refresh_letters().await;
        let eng_upd = Arc::clone(&eng);
        let app_upd = app.clone();
        tokio::spawn(async move {
            checar_atualizacao_silencioso(&eng_upd, &app_upd).await;
        });
        let _ = eng.resume().await;
        let _ = eng.refresh_letters().await;
        let mut minuto = 0u64;
        let mut intervalo = tokio::time::interval(Duration::from_secs(60));
        loop {
            intervalo.tick().await;
            minuto = minuto.saturating_add(1);
            eng.tick_fundo(minuto).await;
            if minuto % 360 == 0 {
                let eng_u = Arc::clone(&eng);
                let app_u = app.clone();
                tokio::spawn(async move {
                    checar_atualizacao_silencioso(&eng_u, &app_u).await;
                });
            }
        }
    });
}

/// Ponto de entrada principal da aplicacao Tauri v2.
///
/// # Panics
/// Encerra o processo se o runtime Tauri nao conseguir inicializar.
pub fn run() {
    let Ok(ouvinte) = reservar_instancia() else {
        return;
    };
    let engine = Engine::novo(CaminhosApp::padrao());
    let eng_setup = Arc::clone(&engine);
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(clonador::Controle::default())
        .manage(AppState { engine })
        .setup(move |app| {
            garantir_icone_desktop_linux();
            if let (Some(win), Some(icon)) = (
                app.get_webview_window("main"),
                app.default_window_icon().cloned(),
            ) {
                let _ = win.set_icon(icon);
            }
            if let Some(l) = ouvinte {
                ouvir_outras_instancias(l, app.handle().clone());
            }
            let _ = criar_bandeja(app.handle());
            iniciar_tarefas_fundo(Arc::clone(&eng_setup), app.handle().clone());
            Ok(())
        })
        .on_window_event(|win, evento| {
            if let WindowEvent::CloseRequested { api, .. } = evento {
                if win.app_handle().tray_by_id("principal").is_some() && win.hide().is_ok() {
                    api.prevent_close();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            estado,
            chats_clone,
            clonar,
            controlar_clone,
            enviar_codigo,
            entrar,
            senha,
            qr_iniciar,
            qr_cancelar,
            parar_reconexao,
            limpar_previas,
            montar,
            desmontar,
            instalar_winfsp,
            abrir_unidade,
            letras,
            backup,
            conversas,
            salvar_sync,
            sincronizar,
            buscar_mudancas,
            reativar_pasta,
            apagar_pasta_completo,
            listar_arquivos_pasta,
            obter_miniatura,
            apagar_arquivos_bulk,
            sair,
            abrir_dados,
            opcoes,
            salvar_opcoes,
            escolher_pasta_cache,
            cifra_ligar,
            cifra_desligar,
            cifra_desbloquear,
            cifra_trocar,
            verificar_atualizacao,
            instalar_atualizacao,
        ])
        .build(tauri::generate_context!())
        .expect("erro ao construir InfinityDisk (Tauri v2)");

    app.run(|handle, event| {
        if let RunEvent::ExitRequested { .. } | RunEvent::Exit = event {
            let eng = Arc::clone(&handle.state::<AppState>().engine);
            tauri::async_runtime::block_on(async move {
                eng.shutdown().await;
            });
        }
    });
}
