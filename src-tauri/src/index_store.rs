use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Indice {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub entries: HashMap<String, IndiceEntrada>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndiceEntrada {
    pub kind: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime: u64,
    #[serde(default)]
    pub msg_id: Option<i64>,
    #[serde(default)]
    pub canal_id: Option<String>,
    #[serde(default)]
    pub cifrado: bool,
}

impl Indice {
    pub fn carregar(caminho: &Path) -> Result<Self, String> {
        if !caminho.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(caminho)
            .map_err(|e| format!("falha ao ler indice: {e}"))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("indice invalido: {e}"))
    }

    pub fn salvar(&self, caminho: &Path) -> Result<(), String> {
        if let Some(parent) = caminho.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("falha ao criar pasta de dados: {e}"))?;
        }
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("falha ao serializar indice: {e}"))?;
        std::fs::write(caminho, raw)
            .map_err(|e| format!("falha ao gravar indice: {e}"))
    }
}
