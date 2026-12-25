mod index_store;

use index_store::Indice;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::State;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EstadoApp {
    pub status: String,
    pub has_api: bool,
    pub montado: bool,
    pub modo_montagem: String,
    pub letra: String,
    pub letras: Vec<String>,
    pub arquivos: usize,
    pub pastas: usize,
    pub bytes: u64,
    pub transferencias: Vec<Value>,
    pub logs: Vec<String>,
    pub usuario: Option<Value>,
    pub cifra: Value,
    pub sync: Value,
    pub erro: Option<String>,
    pub winfsp: bool,
    pub modo_backend: String,
}

impl Default for EstadoApp {
    fn default() -> Self {
        let letra_padrao = if cfg!(windows) {
            "T:".to_string()
        } else {
            dirs_padrao_linux()
        };
        Self {
            status: "desconectado".to_string(),
            has_api: false,
            montado: false,
            modo_montagem: "rclone".to_string(),
            letra: letra_padrao.clone(),
            letras: vec![letra_padrao],
            arquivos: 0,
            pastas: 0,
            bytes: 0,
            transferencias: vec![],
            logs: vec!["Backend Rust (Tauri v2) inicializado.".to_string()],
            usuario: None,
            cifra: json!({ "ligada": false, "bloqueada": false }),
            sync: json!({ "auto": true, "intervaloMin": 15, "conversas": [] }),
            erro: None,
            winfsp: false,
            modo_backend: "rust-tauri-v2".to_string(),
        }
    }
}

fn dirs_padrao_linux() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    format!("{home}/InfinityDisk")
}

fn pasta_dados_padrao() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".config/infinitydisk/dados")
}

pub struct AppState {
    pub estado: Mutex<EstadoApp>,
    pub indice: Mutex<Indice>,
    pub pasta_dados: PathBuf,
}

impl AppState {
    fn new() -> Self {
        let pasta_dados = pasta_dados_padrao();
        let indice = Indice::carregar(&pasta_dados.join("infinitydisk-indice.json"))
            .unwrap_or_default();
        let mut estado = EstadoApp::default();
        estado.arquivos = indice.entries.values().filter(|e| e.kind == "file").count();
        estado.pastas = indice.entries.values().filter(|e| e.kind == "dir").count();
        estado.bytes = indice.entries.values().filter(|e| e.kind == "file").map(|e| e.size).sum();
        Self {
            estado: Mutex::new(estado),
            indice: Mutex::new(indice),
            pasta_dados,
        }
    }
}

fn nao_implementado(nome: &str) -> Result<Value, String> {
    Err(format!("{nome}: ainda em migracao para Rust (branch rust)."))
}

#[tauri::command]
fn estado(state: State<AppState>) -> EstadoApp {
    state.estado.lock().unwrap().clone()
}

#[tauri::command]
fn letras(state: State<AppState>) -> Vec<String> {
    state.estado.lock().unwrap().letras.clone()
}

#[tauri::command]
fn opcoes(state: State<AppState>) -> Value {
    json!({
        "pastaCache": state.pasta_dados.to_string_lossy(),
        "envioDireto": true,
        "montarAoAbrir": true,
        "iniciarComSistema": false,
        "cacheLimiteGb": 1,
        "preCarregar": false
    })
}

#[tauri::command]
fn conversas() -> Value {
    json!([])
}

#[tauri::command]
fn enviar_codigo() -> Result<Value, String> { nao_implementado("enviarCodigo") }
#[tauri::command]
fn entrar() -> Result<Value, String> { nao_implementado("entrar") }
#[tauri::command]
fn senha() -> Result<Value, String> { nao_implementado("senha") }
#[tauri::command]
fn qr_iniciar() -> Result<Value, String> { nao_implementado("qrIniciar") }
#[tauri::command]
fn qr_cancelar() -> Result<Value, String> { Ok(json!({ "ok": true })) }
#[tauri::command]
fn parar_reconexao() -> Result<Value, String> { Ok(json!({ "ok": true })) }
#[tauri::command]
fn limpar_previas() -> Result<Value, String> { nao_implementado("limparPrevias") }
#[tauri::command]
fn montar() -> Result<Value, String> { nao_implementado("montar") }
#[tauri::command]
fn desmontar() -> Result<Value, String> { nao_implementado("desmontar") }
#[tauri::command]
fn instalar_winfsp() -> Result<Value, String> { nao_implementado("instalarWinfsp") }
#[tauri::command]
fn abrir_unidade() -> Result<Value, String> { nao_implementado("abrirUnidade") }
#[tauri::command]
fn backup() -> Result<Value, String> { nao_implementado("backup") }
#[tauri::command]
fn salvar_sync() -> Result<Value, String> { nao_implementado("salvarSync") }
#[tauri::command]
fn sincronizar() -> Result<Value, String> { nao_implementado("sincronizar") }
#[tauri::command]
fn buscar_mudancas() -> Result<Value, String> { nao_implementado("buscarMudancas") }
#[tauri::command]
fn reativar_pasta() -> Result<Value, String> { nao_implementado("reativarPasta") }
#[tauri::command]
fn sair() -> Result<Value, String> { nao_implementado("sair") }
#[tauri::command]
fn abrir_dados() -> Result<Value, String> { nao_implementado("abrirDados") }
#[tauri::command]
fn salvar_opcoes() -> Result<Value, String> { nao_implementado("salvarOpcoes") }
#[tauri::command]
fn escolher_pasta_cache() -> Result<Value, String> { nao_implementado("escolherPastaCache") }
#[tauri::command]
fn cifra_ligar() -> Result<Value, String> { nao_implementado("cifraLigar") }
#[tauri::command]
fn cifra_desligar() -> Result<Value, String> { nao_implementado("cifraDesligar") }
#[tauri::command]
fn cifra_desbloquear() -> Result<Value, String> { nao_implementado("cifraDesbloquear") }
#[tauri::command]
fn cifra_trocar() -> Result<Value, String> { nao_implementado("cifraTrocar") }

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            estado,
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
            sair,
            abrir_dados,
            opcoes,
            salvar_opcoes,
            escolher_pasta_cache,
            cifra_ligar,
            cifra_desligar,
            cifra_desbloquear,
            cifra_trocar,
        ])
        .run(tauri::generate_context!())
        .expect("erro ao iniciar InfinityDisk (Tauri v2)");
}
