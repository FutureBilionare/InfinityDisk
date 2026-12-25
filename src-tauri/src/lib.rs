#![forbid(unsafe_code)]

pub mod cifra;
pub mod config;
pub mod index_store;
pub mod pastas;
pub mod sync;
pub mod telegram;

use config::CaminhosApp;
use index_store::IndexStore;
use std::sync::Mutex;

pub struct AppState {
    pub caminhos: CaminhosApp,
    pub indice: Mutex<IndexStore>,
}

impl AppState {
    #[must_use]
    pub fn novo() -> Self {
        let caminhos = CaminhosApp::padrao();
        let mut indice = IndexStore::new(caminhos.arquivo_indice.clone());
        let _ = indice.load(Some(&caminhos.arquivo_indice_legado));
        Self {
            caminhos,
            indice: Mutex::new(indice),
        }
    }
}

/// Ponto de entrada Tauri (sera ligado ao motor completo na etapa final).
///
/// # Panics
/// Encerra o processo se o runtime Tauri falhar ao iniciar.
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::novo())
        .run(tauri::generate_context!())
        .expect("erro ao iniciar InfinityDisk (Tauri v2)");
}
