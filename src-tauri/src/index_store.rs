//! Indice da unidade `InfinityDisk`: arvore de pastas e arquivos apontando para mensagens do Telegram.
//! Compativel 100% com `infinitydisk-indice.json` (`src/index-store.js`) e com leitura do formato legado.
//! Sem recursao (pilha iterativa com teto explicito) e escrita atomica (`tmp` + `rename`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_PROFUNDIDADE: usize = 128;
const MAX_NOS: usize = 1_000_000;

/// Erros semanticos do indice, mapeaveis diretamente para codigos HTTP `WebDAV`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErroIndice {
    NaoEncontrado(String),
    JaExiste(String),
    EhPasta(String),
    NaoEhPasta(String),
    SemPermissao(String),
    Invalido(String),
    Io(String),
}

impl fmt::Display for ErroIndice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NaoEncontrado(m)
            | Self::JaExiste(m)
            | Self::EhPasta(m)
            | Self::NaoEhPasta(m)
            | Self::SemPermissao(m)
            | Self::Invalido(m)
            | Self::Io(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for ErroIndice {}

/// Referencia a uma conversa ou canal do Telegram onde uma parte esta hospedada.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChatRef {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

/// Uma parte (mensagem <= 2 GiB) que compoe um arquivo no indice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Parte {
    pub msg_id: i64,
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dono: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cx: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

/// No da arvore virtual (pasta ou arquivo).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoIndice {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<Parte>>,
    #[serde(default)]
    pub mtime: u64,
    #[serde(default)]
    pub ctime: u64,
}

impl NoIndice {
    /// Retorna `true` se o no representa uma pasta.
    #[must_use]
    pub fn eh_pasta(&self) -> bool {
        self.kind == "dir"
    }

    /// Retorna `true` se o no representa um arquivo.
    #[must_use]
    pub fn eh_arquivo(&self) -> bool {
        self.kind == "file"
    }

    /// Retorna `true` se alguma parte do arquivo esta cifrada (`cx` preenchido).
    #[must_use]
    pub fn esta_cifrado(&self) -> bool {
        self.parts
            .as_ref()
            .is_some_and(|pts| pts.iter().any(|p| p.cx.is_some()))
    }
}

/// Documento JSON serializado localmente e no canal do Telegram.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndiceJson {
    #[serde(default = "app_padrao")]
    pub app: String,
    #[serde(default = "versao_padrao")]
    pub version: u32,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub saved_at: u64,
    #[serde(default)]
    pub nodes: Vec<NoIndice>,
    #[serde(default)]
    pub meta: Map<String, Value>,
}

fn app_padrao() -> String {
    "infinitydisk".to_string()
}

const fn versao_padrao() -> u32 {
    1
}

/// Estatisticas consolidadas do indice para a interface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EstatisticasIndice {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
}

#[derive(Debug, Deserialize)]
struct IndiceLegado {
    #[serde(default)]
    entries: HashMap<String, EntradaLegada>,
}

#[derive(Debug, Deserialize)]
struct EntradaLegada {
    kind: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    mtime: u64,
    #[serde(default)]
    msg_id: Option<i64>,
    #[serde(default)]
    canal_id: Option<String>,
    #[serde(default)]
    cifrado: bool,
}

fn agora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn ja_normalizado(p: &str) -> bool {
    if p == "/" {
        return true;
    }
    if !p.starts_with('/') || p.ends_with('/') || p.contains('\\') || p.contains("//") {
        return false;
    }
    !p.split('/').skip(1).any(|s| s == "." || s == "..")
}

/// Normaliza caminho POSIX removendo barras duplicadas, `.` e `..`.
#[must_use]
pub fn norm(p: &str) -> String {
    if ja_normalizado(p) {
        return p.to_string();
    }
    let mut partes: Vec<&str> = Vec::with_capacity(8);
    for seg in p.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            partes.pop();
        } else if partes.len() < MAX_PROFUNDIDADE {
            partes.push(seg);
        }
    }
    let mut out = String::with_capacity(p.len().max(1));
    out.push('/');
    for (i, seg) in partes.iter().enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(seg);
    }
    out
}

/// Chave canonica sem diferenciar maiusculas/minusculas (compativel com Windows).
#[must_use]
pub fn key_of(p: &str) -> String {
    if ja_normalizado(p) {
        return p.to_lowercase();
    }
    norm(p).to_lowercase()
}

/// Caminho da pasta pai de `p`.
#[must_use]
pub fn parent_of(p: &str) -> String {
    let n = norm(p);
    match n.rfind('/') {
        Some(i) if i > 0 => n[..i].to_string(),
        _ => "/".to_string(),
    }
}

/// Nome do ultimo segmento de `p`.
#[must_use]
pub fn base_of(p: &str) -> String {
    let n = norm(p);
    match n.rfind('/') {
        Some(i) => n[i + 1..].to_string(),
        None => n,
    }
}

/// Identificador unico de mensagem de uma parte (`"tdc:12"`, `"c123:45"`, `"self:9"`).
#[must_use]
pub fn tag_parte(pt: &Parte) -> String {
    match &pt.chat {
        None => format!("tdc:{}", pt.msg_id),
        Some(chat) => {
            let prefixo = if chat.kind == "self" {
                "self".to_string()
            } else {
                let letra = match chat.kind.as_str() {
                    "channel" => "c",
                    "chat" => "g",
                    _ => "u",
                };
                format!("{letra}{}", chat.id.as_deref().unwrap_or(""))
            };
            format!("{prefixo}:{}", pt.msg_id)
        }
    }
}

/// Armazenamento em memoria + persistencia atomica da arvore da unidade.
#[derive(Debug, Clone)]
pub struct IndexStore {
    pub file: PathBuf,
    pub nodes: HashMap<String, NoIndice>,
    pub children: HashMap<String, BTreeSet<String>>,
    pub rev: u64,
    pub meta: Map<String, Value>,
}

impl IndexStore {
    /// Cria um indice novo apontando para `file`, contendo apenas a pasta raiz `/`.
    #[must_use]
    pub fn new(file: PathBuf) -> Self {
        let mut store = Self {
            file,
            nodes: HashMap::new(),
            children: HashMap::new(),
            rev: 0,
            meta: Map::new(),
        };
        store.reset();
        store
    }

    /// Reinicia o indice para o estado vazio (apenas `/`).
    pub fn reset(&mut self) {
        self.nodes.clear();
        self.children.clear();
        self.meta.clear();
        self.rev = 0;
        let now = agora_ms();
        self.nodes.insert(
            "/".to_string(),
            NoIndice {
                path: "/".to_string(),
                kind: "dir".to_string(),
                size: None,
                parts: None,
                mtime: now,
                ctime: now,
            },
        );
        self.children.insert("/".to_string(), BTreeSet::new());
    }

    /// Carrega o indice do disco (tenta `self.file` e, se ausente, `fallback` legado).
    ///
    /// # Errors
    /// Retorna erro se o arquivo existir mas estiver corrompido ou ilegivel.
    pub fn load(&mut self, fallback: Option<&Path>) -> Result<bool, ErroIndice> {
        let alvo = if self.file.exists() {
            self.file.as_path()
        } else if let Some(fb) = fallback.filter(|p| p.exists()) {
            fb
        } else {
            return Ok(false);
        };
        let raw = fs::read_to_string(alvo)
            .map_err(|e| ErroIndice::Io(format!("Falha ao ler indice: {e}")))?;
        self.load_from_str(&raw)?;
        Ok(true)
    }

    /// Carrega o indice a partir de uma string JSON (formato v1 ou legado `{ entries }`).
    ///
    /// # Errors
    /// Retorna erro se o JSON for invalido ou exceder o limite de nos.
    pub fn load_from_str(&mut self, raw: &str) -> Result<(), ErroIndice> {
        let val: Value = serde_json::from_str(raw)
            .map_err(|e| ErroIndice::Invalido(format!("JSON de indice invalido: {e}")))?;
        if val.get("nodes").is_some() {
            let parsed: IndiceJson = serde_json::from_value(val)
                .map_err(|e| ErroIndice::Invalido(format!("Estrutura de indice invalida: {e}")))?;
            return self.carregar_json(parsed);
        }
        if val.get("entries").is_some() {
            let legado: IndiceLegado = serde_json::from_value(val)
                .map_err(|e| ErroIndice::Invalido(format!("Indice legado invalido: {e}")))?;
            return self.carregar_legado(legado);
        }
        Err(ErroIndice::Invalido(
            "Indice nao contem nem `nodes` nem `entries`.".to_string(),
        ))
    }

    fn carregar_legado(&mut self, legado: IndiceLegado) -> Result<(), ErroIndice> {
        self.reset();
        let mut entradas: Vec<(String, EntradaLegada)> = legado.entries.into_iter().collect();
        entradas.sort_by_key(|(p, _)| p.len());
        for (caminho, ent) in entradas {
            let n = norm(&caminho);
            if n == "/" {
                continue;
            }
            if ent.kind == "dir" {
                let _ = self.mkdirp(&n, true)?;
                continue;
            }
            let _ = self.mkdirp(&parent_of(&n), true)?;
            let parts = ent.msg_id.map_or_else(Vec::new, |msg_id| {
                let chat = ent.canal_id.map(|id| ChatRef {
                    kind: "channel".to_string(),
                    id: Some(id),
                    hash: None,
                });
                vec![Parte {
                    msg_id,
                    size: ent.size,
                    chat,
                    dono: Some(true),
                    cx: ent.cifrado.then(String::new),
                    thumb: None,
                }]
            });
            self.inserir_no(NoIndice {
                path: n,
                kind: "file".to_string(),
                size: Some(ent.size),
                parts: Some(parts),
                mtime: ent.mtime,
                ctime: ent.mtime,
            })?;
        }
        Ok(())
    }

    /// Substitui o conteudo em memoria a partir de `IndiceJson`.
    ///
    /// # Errors
    /// Retorna erro se houver excesso de nos ou conflito de diretorio/arquivo.
    pub fn carregar_json(&mut self, data: IndiceJson) -> Result<(), ErroIndice> {
        if data.nodes.len() > MAX_NOS {
            return Err(ErroIndice::Invalido(
                "Indice excede o limite maximo de nos.".to_string(),
            ));
        }
        self.reset();
        self.rev = data.rev;
        self.meta = data.meta;
        let mut lista = data.nodes;
        lista.sort_by_key(|n| n.path.len());
        for mut no in lista {
            no.path = norm(&no.path);
            if no.path == "/" {
                continue;
            }
            self.inserir_no(no)?;
        }
        Ok(())
    }

    /// Exporta o estado atual como `IndiceJson` compativel com `src/index-store.js`.
    #[must_use]
    pub fn to_json(&self) -> IndiceJson {
        let mut nodes: Vec<NoIndice> = self.nodes.values().cloned().collect();
        nodes.sort_by(|a, b| a.path.len().cmp(&b.path.len()).then(a.path.cmp(&b.path)));
        IndiceJson {
            app: "infinitydisk".to_string(),
            version: 1,
            rev: self.rev,
            saved_at: agora_ms(),
            nodes,
            meta: self.meta.clone(),
        }
    }

    /// Persiste o indice em disco de forma atomica (`*.tmp` + `rename`).
    ///
    /// # Errors
    /// Retorna erro se a pasta nao puder ser criada ou a gravacao falhar.
    pub fn save_now(&self) -> Result<(), ErroIndice> {
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ErroIndice::Io(format!("Falha ao criar pasta do indice: {e}")))?;
        }
        let json = serde_json::to_string(&self.to_json())
            .map_err(|e| ErroIndice::Io(format!("Falha ao serializar indice: {e}")))?;
        let tmp = self.file.with_extension("json.tmp");
        fs::write(&tmp, json)
            .map_err(|e| ErroIndice::Io(format!("Falha ao gravar indice temporario: {e}")))?;
        fs::rename(&tmp, &self.file)
            .map_err(|e| ErroIndice::Io(format!("Falha ao mover indice atomico: {e}")))?;
        Ok(())
    }

    fn inserir_no(&mut self, no: NoIndice) -> Result<(), ErroIndice> {
        if self.nodes.len() >= MAX_NOS {
            return Err(ErroIndice::Invalido(
                "Limite maximo de nos no indice atingido.".to_string(),
            ));
        }
        let k = key_of(&no.path);
        let pai_path = parent_of(&no.path);
        let pk = key_of(&pai_path);
        if !self.nodes.contains_key(&pk) {
            let _ = self.mkdirp(&pai_path, true)?;
        }
        let eh_dir = no.eh_pasta();
        self.nodes.insert(k.clone(), no);
        self.children.entry(pk).or_default().insert(k.clone());
        if eh_dir {
            self.children.entry(k).or_default();
        }
        Ok(())
    }

    /// Busca um no pelo caminho (sem diferenciar maiusculas).
    #[must_use]
    pub fn get(&self, p: &str) -> Option<&NoIndice> {
        self.nodes.get(&key_of(p))
    }

    /// Busca mutavel de um no pelo caminho.
    pub fn get_mut(&mut self, p: &str) -> Option<&mut NoIndice> {
        self.nodes.get_mut(&key_of(p))
    }

    /// Lista filhos diretos de uma pasta em ordem deterministica.
    #[must_use]
    pub fn list(&self, p: &str) -> Vec<NoIndice> {
        let Some(filhos) = self.children.get(&key_of(p)) else {
            return Vec::new();
        };
        filhos
            .iter()
            .filter_map(|k| self.nodes.get(k).cloned())
            .collect()
    }

    /// Cria a pasta `p` e todas as pastas ancestrais faltantes (iterativo, sem recursao).
    ///
    /// # Errors
    /// Retorna `NaoEhPasta` se algum ancestral for arquivo, ou `Invalido` se exceder profundidade.
    pub fn mkdirp(&mut self, p: &str, silent: bool) -> Result<NoIndice, ErroIndice> {
        let n = norm(p);
        if n == "/" {
            return self
                .nodes
                .get("/")
                .cloned()
                .ok_or_else(|| ErroIndice::NaoEncontrado("Raiz ausente".to_string()));
        }
        let segmentos: Vec<&str> = n.split('/').filter(|s| !s.is_empty()).collect();
        if segmentos.len() > MAX_PROFUNDIDADE {
            return Err(ErroIndice::Invalido(
                "Profundidade de pasta excede o limite.".to_string(),
            ));
        }
        let mut atual = String::new();
        let mut criou = false;
        for seg in segmentos {
            atual.push('/');
            atual.push_str(seg);
            let k = key_of(&atual);
            if let Some(ex) = self.nodes.get(&k) {
                if !ex.eh_pasta() {
                    return Err(ErroIndice::NaoEhPasta(
                        "Existe um arquivo com esse nome".to_string(),
                    ));
                }
                continue;
            }
            let now = agora_ms();
            let pk = key_of(&parent_of(&atual));
            let no = NoIndice {
                path: atual.clone(),
                kind: "dir".to_string(),
                size: None,
                parts: None,
                mtime: now,
                ctime: now,
            };
            self.nodes.insert(k.clone(), no);
            self.children.entry(pk).or_default().insert(k.clone());
            self.children.entry(k).or_default();
            criou = true;
        }
        if criou {
            let _ = silent;
            self.rev = self.rev.saturating_add(1);
        }
        self.nodes
            .get(&key_of(&n))
            .cloned()
            .ok_or(ErroIndice::NaoEncontrado(n))
    }

    /// Cria uma pasta exigindo que o pai exista e o destino ainda nao exista.
    ///
    /// # Errors
    /// Retorna `JaExiste` se o caminho existir, ou `NaoEncontrado` se a pasta pai faltar.
    pub fn mkdir(&mut self, p: &str) -> Result<NoIndice, ErroIndice> {
        let n = norm(p);
        if self.get(&n).is_some() {
            return Err(ErroIndice::JaExiste("Ja existe".to_string()));
        }
        let pai = parent_of(&n);
        let Some(no_pai) = self.get(&pai) else {
            return Err(ErroIndice::NaoEncontrado(
                "Pasta pai nao existe".to_string(),
            ));
        };
        if !no_pai.eh_pasta() {
            return Err(ErroIndice::NaoEhPasta(
                "Pasta pai nao e diretorio".to_string(),
            ));
        }
        self.mkdirp(&n, false)
    }

    /// Grava ou substitui um arquivo. Retorna as partes antigas para limpeza de orfas.
    ///
    /// # Errors
    /// Retorna erro se a pasta pai nao existir ou se o destino for uma pasta.
    pub fn put_file(
        &mut self,
        p: &str,
        size: u64,
        parts: Vec<Parte>,
        mtime: Option<u64>,
    ) -> Result<Vec<Parte>, ErroIndice> {
        let n = norm(p);
        if n == "/" {
            return Err(ErroIndice::EhPasta(
                "Nao e possivel gravar na raiz".to_string(),
            ));
        }
        let pai = parent_of(&n);
        let Some(no_pai) = self.get(&pai) else {
            return Err(ErroIndice::NaoEncontrado(
                "Pasta pai nao existe".to_string(),
            ));
        };
        if !no_pai.eh_pasta() {
            return Err(ErroIndice::NaoEhPasta(
                "Pasta pai nao e diretorio".to_string(),
            ));
        }
        let k = key_of(&n);
        let antigo = self.nodes.get(&k).cloned();
        if let Some(ref ex) = antigo {
            if ex.eh_pasta() {
                return Err(ErroIndice::EhPasta("E uma pasta".to_string()));
            }
        }
        let now = agora_ms();
        let path_final = antigo.as_ref().map_or(n, |e| e.path.clone());
        let ctime = antigo.as_ref().map_or(now, |e| e.ctime);
        let no = NoIndice {
            path: path_final,
            kind: "file".to_string(),
            size: Some(size),
            parts: Some(parts),
            mtime: mtime.unwrap_or(now),
            ctime,
        };
        if antigo.is_some() {
            self.nodes.insert(k, no);
        } else {
            self.inserir_no(no)?;
        }
        self.rev = self.rev.saturating_add(1);
        Ok(antigo.and_then(|e| e.parts).unwrap_or_default())
    }

    /// Coleta todos os nos da subarvore de `raiz_key` em pre-ordem (pais antes dos filhos), iterativo.
    fn coletar_subarvore(&self, raiz_key: &str) -> Result<Vec<String>, ErroIndice> {
        let mut ordem = Vec::new();
        let mut pilha = vec![raiz_key.to_string()];
        while let Some(k) = pilha.pop() {
            if ordem.len() >= MAX_NOS {
                return Err(ErroIndice::Invalido(
                    "Subarvore excede o limite de nos.".to_string(),
                ));
            }
            if !self.nodes.contains_key(&k) {
                continue;
            }
            ordem.push(k.clone());
            if let Some(filhos) = self.children.get(&k) {
                for f in filhos.iter().rev() {
                    pilha.push(f.clone());
                }
            }
        }
        Ok(ordem)
    }

    /// Remove arquivo ou pasta (e toda subarvore) retornando as partes removidas.
    ///
    /// # Errors
    /// Retorna `SemPermissao` para `/` ou `NaoEncontrado` se `p` nao existir.
    pub fn remove(&mut self, p: &str) -> Result<Vec<Parte>, ErroIndice> {
        let k = key_of(p);
        if k == "/" {
            return Err(ErroIndice::SemPermissao(
                "Nao pode apagar a raiz".to_string(),
            ));
        }
        let Some(no_raiz) = self.nodes.get(&k).cloned() else {
            return Err(ErroIndice::NaoEncontrado("Nao encontrado".to_string()));
        };
        let chaves = self.coletar_subarvore(&k)?;
        let mut removidas = Vec::new();
        for ck in chaves {
            if let Some(nd) = self.nodes.remove(&ck) {
                if let Some(pts) = nd.parts {
                    removidas.extend(pts);
                }
            }
            self.children.remove(&ck);
        }
        let pk = key_of(&parent_of(&no_raiz.path));
        if let Some(set) = self.children.get_mut(&pk) {
            set.remove(&k);
        }
        self.rev = self.rev.saturating_add(1);
        Ok(removidas)
    }

    fn validar_destino_pai(&self, dst: &str) -> Result<(), ErroIndice> {
        let pai_dst = parent_of(dst);
        let Some(no_pai) = self.get(&pai_dst) else {
            return Err(ErroIndice::NaoEncontrado(
                "Pasta destino nao existe".to_string(),
            ));
        };
        if !no_pai.eh_pasta() {
            return Err(ErroIndice::NaoEhPasta(
                "Destino pai nao e pasta".to_string(),
            ));
        }
        Ok(())
    }

    /// Move ou renomeia no indice sem reenviar bytes ao Telegram.
    ///
    /// # Errors
    /// Retorna erro se origem/pai nao existir, destino existir com `overwrite=false`, ou ciclo.
    pub fn move_node(
        &mut self,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<Vec<Parte>, ErroIndice> {
        let src = self
            .get(from)
            .cloned()
            .ok_or_else(|| ErroIndice::NaoEncontrado("Origem nao existe".to_string()))?;
        let dst = norm(to);
        let src_key = key_of(from);
        let dst_key = key_of(&dst);
        if src_key == dst_key && src.path == dst {
            return Ok(Vec::new());
        }
        if dst_key != src_key && format!("{dst_key}/").starts_with(&format!("{src_key}/")) {
            return Err(ErroIndice::Invalido(
                "Nao pode mover para dentro de si mesmo".to_string(),
            ));
        }
        self.validar_destino_pai(&dst)?;
        let mut removidas = Vec::new();
        if dst_key != src_key && self.get(&dst).is_some() {
            if !overwrite {
                return Err(ErroIndice::JaExiste("Destino existe".to_string()));
            }
            removidas = self.remove(&dst)?;
        }
        let chaves = self.coletar_subarvore(&src_key)?;
        let mut itens = Vec::with_capacity(chaves.len());
        for ck in &chaves {
            if let Some(nd) = self.nodes.remove(ck) {
                itens.push(nd);
            }
            self.children.remove(ck);
        }
        if let Some(set) = self.children.get_mut(&key_of(&parent_of(&src.path))) {
            set.remove(&src_key);
        }
        for mut nd in itens {
            let sufixo = nd.path.get(src.path.len()..).unwrap_or("");
            nd.path = format!("{dst}{sufixo}");
            self.inserir_no(nd)?;
        }
        self.rev = self.rev.saturating_add(1);
        Ok(removidas)
    }

    /// Copia no indice compartilhando as mesmas mensagens no Telegram.
    ///
    /// # Errors
    /// Retorna erro se origem/pai nao existir ou destino existir com `overwrite=false`.
    pub fn copy_node(
        &mut self,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<Vec<Parte>, ErroIndice> {
        let src = self
            .get(from)
            .cloned()
            .ok_or_else(|| ErroIndice::NaoEncontrado("Origem nao existe".to_string()))?;
        let dst = norm(to);
        self.validar_destino_pai(&dst)?;
        let mut removidas = Vec::new();
        if self.get(&dst).is_some() {
            if !overwrite {
                return Err(ErroIndice::JaExiste("Destino existe".to_string()));
            }
            removidas = self.remove(&dst)?;
        }
        let chaves = self.coletar_subarvore(&key_of(from))?;
        let copias: Vec<NoIndice> = chaves
            .iter()
            .filter_map(|ck| self.nodes.get(ck).cloned())
            .collect();
        for mut nd in copias {
            let sufixo = nd.path.get(src.path.len()..).unwrap_or("");
            nd.path = format!("{dst}{sufixo}");
            self.inserir_no(nd)?;
        }
        self.rev = self.rev.saturating_add(1);
        Ok(removidas)
    }

    /// Conjunto de `tag_parte` de todas as mensagens atualmente referenciadas.
    #[must_use]
    pub fn used_tags(&self) -> HashSet<String> {
        let mut usados = HashSet::new();
        for no in self.nodes.values() {
            if no.eh_arquivo() {
                if let Some(pts) = &no.parts {
                    for pt in pts {
                        usados.insert(tag_parte(pt));
                    }
                }
            }
        }
        usados
    }

    /// Conta arquivos por pasta raiz (`"/fotos" -> 42`) em uma unica passada O(N) sem realocacoes por no.
    #[must_use]
    pub fn contar_arquivos_por_topo(&self) -> HashMap<String, usize> {
        let mut contagem: HashMap<String, usize> = HashMap::new();
        for (k, no) in &self.nodes {
            if !no.eh_arquivo() {
                continue;
            }
            let Some(resto) = k.strip_prefix('/') else {
                continue;
            };
            let Some(pos) = resto.find('/') else {
                continue;
            };
            let topo_chave = &k[..=pos];
            if let Some(c) = contagem.get_mut(topo_chave) {
                *c += 1;
            } else {
                contagem.insert(topo_chave.to_string(), 1);
            }
        }
        contagem
    }

    /// Contagem de arquivos, pastas (excluindo `/`) e total de bytes.
    #[must_use]
    pub fn stats(&self) -> EstatisticasIndice {
        let mut files = 0usize;
        let mut dirs = 0usize;
        let mut bytes = 0u64;
        for no in self.nodes.values() {
            if no.eh_arquivo() {
                files += 1;
                bytes = bytes.saturating_add(no.size.unwrap_or(0));
            } else {
                dirs += 1;
            }
        }
        EstatisticasIndice {
            files,
            dirs: dirs.saturating_sub(1),
            bytes,
        }
    }

    /// Lista recursivamente (iterativo) todos os caminhos de arquivos sob `dir_path`.
    ///
    /// # Errors
    /// Retorna erro se a subarvore exceder o limite de nos.
    pub fn arquivos_sob(&self, dir_path: &str) -> Result<Vec<String>, ErroIndice> {
        let chaves = self.coletar_subarvore(&key_of(dir_path))?;
        let mut saida = Vec::new();
        for ck in chaves {
            if let Some(nd) = self.nodes.get(&ck) {
                if nd.eh_arquivo() {
                    saida.push(nd.path.clone());
                }
            }
        }
        Ok(saida)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_store(nome: &str) -> IndexStore {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let arq = std::env::temp_dir().join(format!(
            "infinitydisk-idx-{nome}-{}-{id}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&arq);
        IndexStore::new(arq)
    }

    fn parte_simples(msg_id: i64, size: u64) -> Parte {
        Parte {
            msg_id,
            size,
            chat: None,
            dono: None,
            cx: None,
            thumb: None,
        }
    }

    #[test]
    fn normalizacao_e_travessia_de_caminho() {
        assert_eq!(norm(""), "/");
        assert_eq!(norm("/a/b/../c/./d\\e"), "/a/c/d/e");
        assert_eq!(norm("/../../../../etc/passwd"), "/etc/passwd");
        assert_eq!(parent_of("/a/b/c.txt"), "/a/b");
        assert_eq!(parent_of("/unico"), "/");
        assert_eq!(base_of("/a/b/c.txt"), "c.txt");
    }

    #[test]
    fn crud_move_copy_e_persistencia_atomica() -> Result<(), String> {
        let mut st = temp_store("crud");
        st.mkdir("/Videos").map_err(|e| e.to_string())?;
        st.mkdirp("/Videos/2026/Viagem", false)
            .map_err(|e| e.to_string())?;
        let partes_grandes = vec![
            parte_simples(10, 1_900 * 1024 * 1024),
            parte_simples(11, 500 * 1024 * 1024),
        ];
        st.put_file(
            "/Videos/2026/Viagem/filme.mkv",
            2_400 * 1024 * 1024,
            partes_grandes,
            None,
        )
        .map_err(|e| e.to_string())?;

        // Case-insensitive lookup + copy compartilha mensagens.
        assert!(st.get("/videos/2026/viagem/FILME.MKV").is_some());
        st.copy_node("/Videos/2026/Viagem/filme.mkv", "/Videos/copia.mkv", false)
            .map_err(|e| e.to_string())?;
        assert_eq!(st.stats().files, 2);
        assert!(st.used_tags().contains("tdc:10"));
        assert!(st.used_tags().contains("tdc:11"));

        // Move pasta inteira + impede ciclo.
        assert!(st.move_node("/Videos", "/Videos/sub", true).is_err());
        st.move_node("/Videos", "/Filmes", false)
            .map_err(|e| e.to_string())?;
        assert!(st.get("/Filmes/2026/Viagem/filme.mkv").is_some());
        assert!(st.get("/Videos").is_none());

        // Salva atomico e recarrega.
        st.save_now().map_err(|e| e.to_string())?;
        let mut st2 = IndexStore::new(st.file.clone());
        assert!(st2.load(None).map_err(|e| e.to_string())?);
        assert_eq!(st2.stats(), st.stats());
        assert!(st2.get("/Filmes/copia.mkv").is_some());

        // Remover raiz falha; remover copia devolve partes mas original ainda as usa.
        assert!(st2.remove("/").is_err());
        let rem = st2.remove("/Filmes/copia.mkv").map_err(|e| e.to_string())?;
        assert_eq!(rem.len(), 2);
        assert!(st2.used_tags().contains("tdc:10"));

        let _ = fs::remove_file(&st.file);
        Ok(())
    }

    #[test]
    fn volume_10000_nos_sem_recursao() -> Result<(), String> {
        let mut st = temp_store("volume");
        st.mkdir("/Lote").map_err(|e| e.to_string())?;
        for i in 0..10_000_i64 {
            let p = format!("/Lote/arq_{i:05}.bin");
            st.put_file(&p, 1024, vec![parte_simples(i + 1, 1024)], None)
                .map_err(|e| e.to_string())?;
        }
        assert_eq!(st.stats().files, 10_000);
        assert_eq!(st.stats().bytes, 10_000 * 1024);
        st.move_node("/Lote", "/LoteRenomeado", false)
            .map_err(|e| e.to_string())?;
        let removidas = st.remove("/LoteRenomeado").map_err(|e| e.to_string())?;
        assert_eq!(removidas.len(), 10_000);
        assert_eq!(st.stats().files, 0);
        Ok(())
    }

    #[test]
    fn leitura_formato_legado_entries() -> Result<(), String> {
        let mut st = temp_store("legado");
        let legado = r#"{"version":1,"entries":{"/Docs":{"kind":"dir","mtime":1},"\/Docs\/a.pdf":{"kind":"file","size":42,"mtime":2,"msg_id":99,"canal_id":"555","cifrado":false}}}"#;
        st.load_from_str(legado).map_err(|e| e.to_string())?;
        assert_eq!(st.stats().files, 1);
        assert_eq!(st.stats().dirs, 1);
        let no = st
            .get("/Docs/a.pdf")
            .ok_or_else(|| "arquivo legado ausente".to_string())?;
        assert_eq!(no.size, Some(42));
        assert_eq!(no.parts.as_ref().map(|v| v[0].msg_id), Some(99));
        Ok(())
    }
}
