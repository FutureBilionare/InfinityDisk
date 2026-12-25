//! Sincronizacao de conversas do Telegram diretamente na raiz (`/<conversa>/<categoria>/...`)
//! e mesclagem em 3 vias de indices entre computadores (`base`, `local`, `remoto`).

use crate::index_store::{key_of, ChatRef, IndexStore, IndiceJson, NoIndice, Parte};
use crate::telegram::{MensagemMidia, StorageBackend};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub const PASTA_RAIZ_LEGADA: &str = "/Telegram";
const MAX_COLISOES_NOME: usize = 10_000;
const MAX_CONCORRENCIA_SYNC: usize = 4;

/// Configuracao persistida de uma conversa marcada na aba Sincronizar (`meta.sync.chats[k]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSyncConfig {
    pub key: String,
    pub title: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub chat_ref: ChatRef,
    pub on: bool,
    #[serde(default)]
    pub last_id: i64,
    #[serde(default)]
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sinc: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_path: Option<String>,
}

/// Progresso de uma sincronizacao em andamento para a interface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressoSync {
    pub conversa: String,
    pub novos: usize,
    pub vistos: usize,
}

/// Resultado da mesclagem em 3 vias entre `base`, `local` e `remoto`.
#[derive(Debug, Clone)]
pub struct ResultadoMerge {
    pub json: IndiceJson,
    pub igual_ao_remoto: bool,
}

fn agora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn extensao_posix(caminho: &str) -> &str {
    let base = caminho.rsplit('/').next().unwrap_or(caminho);
    match base.rfind('.') {
        Some(i) if i > 0 => &base[i..],
        _ => "",
    }
}

const EXTS_CATEGORIAS: [(&str, &[&str]); 6] = [
    (
        "Fotos",
        &[
            "jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "heif", "tif", "tiff", "svg",
            "ico", "raw", "cr2", "nef", "dng", "psd",
        ],
    ),
    (
        "Vídeos",
        &[
            "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "3gp", "ts", "mts", "m2ts",
            "mpg", "mpeg", "vob",
        ],
    ),
    (
        "Músicas",
        &[
            "mp3", "wav", "flac", "aac", "ogg", "oga", "opus", "m4a", "wma", "aif", "aiff", "mid",
            "midi",
        ],
    ),
    (
        "Documentos",
        &[
            "pdf", "doc", "docx", "xls", "xlsx", "xlsm", "ppt", "pptx", "txt", "rtf", "odt", "ods",
            "odp", "csv", "epub", "mobi", "azw", "azw3", "md", "json", "xml", "htm", "html", "srt",
            "ass",
        ],
    ),
    (
        "Programas",
        &[
            "exe", "msi", "msix", "appx", "apk", "apks", "xapk", "apkm", "aab", "dmg", "pkg",
            "deb", "rpm", "appimage", "bat", "cmd", "ps1", "jar", "sh", "reg",
        ],
    ),
    (
        "Compactados",
        &[
            "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "cab",
        ],
    ),
];

/// Classifica o arquivo por extensao ou MIME (`Fotos`, `Videos`, `Musicas`, `Documentos`, `Programas`, `Compactados`, `Outros`).
#[must_use]
pub fn categoria(nome: &str, mime: &str) -> &'static str {
    let ext = extensao_posix(nome).trim_start_matches('.').to_lowercase();
    for (cat, lista) in EXTS_CATEGORIAS {
        if lista.contains(&ext.as_str()) {
            return cat;
        }
    }
    categoria_por_mime(mime)
}

fn categoria_por_mime(mime: &str) -> &'static str {
    if mime.starts_with("image/") {
        "Fotos"
    } else if mime.starts_with("video/") {
        "Vídeos"
    } else if mime.starts_with("audio/") {
        "Músicas"
    } else if mime.contains("pdf")
        || mime.contains("msword")
        || mime.contains("officedocument")
        || mime.starts_with("text/")
    {
        "Documentos"
    } else if mime.contains("android.package")
        || mime.contains("msdownload")
        || mime.contains("x-msi")
    {
        "Programas"
    } else if mime.contains("zip")
        || mime.contains("rar")
        || mime.contains("7z")
        || mime.contains("compressed")
        || mime.contains("tar")
    {
        "Compactados"
    } else {
        "Outros"
    }
}

fn eh_nome_reservado_windows(nome: &str) -> bool {
    let base = nome.split('.').next().unwrap_or(nome).to_ascii_lowercase();
    matches!(
        base.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com0"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt0"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// Higieniza nome de arquivo/pasta para compatibilidade com Windows e Linux (teto 150 chars).
#[must_use]
pub fn nome_seguro(s: &str, padrao: &str) -> String {
    let substituido: String = s
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (c as u32) < 0x20
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let colapsado = substituido.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut limpo = colapsado.trim_end_matches(['.', ' ']).to_string();
    if eh_nome_reservado_windows(&limpo) {
        limpo = format!("_{limpo}");
    }
    if limpo.is_empty() {
        limpo = if padrao.is_empty() {
            "sem nome".to_string()
        } else {
            padrao.to_string()
        };
    }
    if limpo.chars().count() > 150 {
        let ext: String = extensao_posix(&limpo).chars().take(12).collect();
        let corpo_lim = 150usize.saturating_sub(ext.chars().count());
        let corpo: String = limpo.chars().take(corpo_lim).collect();
        limpo = format!("{corpo}{ext}");
    }
    limpo
}

/// Chave curta de referencia de conversa (`"self"`, `"c123"`, `"g45"`, `"u9"`).
#[must_use]
pub fn chave_do_ref(chat_ref: &ChatRef) -> String {
    if chat_ref.kind == "self" {
        return "self".to_string();
    }
    let prefixo = match chat_ref.kind.as_str() {
        "channel" => "c",
        "chat" => "g",
        _ => "u",
    };
    format!("{prefixo}{}", chat_ref.id.as_deref().unwrap_or(""))
}

/// Chave unica de mensagem para deduplicar midias importadas (`Some("c123:45")`).
#[must_use]
pub fn chave_da_parte(pt: &Parte) -> Option<String> {
    pt.chat
        .as_ref()
        .map(|c| format!("{}:{}", chave_do_ref(c), pt.msg_id))
}

/// Encontra o primeiro caminho livre (`foto.jpg`, `foto (2).jpg`, ...) respeitando teto de tentativas.
///
/// # Errors
/// Retorna erro se exceder `MAX_COLISOES_NOME`.
pub fn caminho_livre(index: &IndexStore, p: &str) -> Result<String, String> {
    if index.get(p).is_none() {
        return Ok(p.to_string());
    }
    let ext = extensao_posix(p);
    let base = &p[..p.len().saturating_sub(ext.len())];
    for i in 2..=MAX_COLISOES_NOME {
        let candidato = format!("{base} ({i}){ext}");
        if index.get(&candidato).is_none() {
            return Ok(candidato);
        }
    }
    Err(format!("Muitas colisoes de nome para {p}"))
}

fn coletar_conhecidas(index: &IndexStore) -> HashSet<String> {
    let mut conhecidas = HashSet::new();
    for no in index.nodes.values() {
        if let Some(pts) = &no.parts {
            for pt in pts {
                if let Some(k) = chave_da_parte(pt) {
                    conhecidas.insert(k);
                }
            }
        }
    }
    conhecidas
}

/// Resolve o caminho raiz `/<nome>` de uma conversa sincronizada, evitando colisao
/// com pastas-canais existentes (comparando ID do canal) ou arquivos na raiz.
#[must_use]
pub fn resolver_pasta_conversa(index: &IndexStore, conv: &ChatSyncConfig) -> String {
    if let Some(ref salvo) = conv.folder_path {
        if !salvo.trim().is_empty() {
            return salvo.clone();
        }
    }
    let base = format!("/{}", nome_seguro(&conv.title, "Conversa"));
    let pastas_meta = index.meta.get("pastas").and_then(Value::as_object);
    let chats_meta = index
        .meta
        .get("sync")
        .and_then(|s| s.get("chats"))
        .and_then(Value::as_object);
    let mut candidato = base.clone();
    for tentativa in 0..=100usize {
        if tentativa == 1 {
            candidato = format!("{base} (sync)");
        } else if tentativa > 1 {
            candidato = format!("{base} (sync {tentativa})");
        }
        let k = key_of(&candidato);
        let colide_pasta_canal = pastas_meta.and_then(|m| m.get(&k)).is_some_and(|e| {
            let cid = e
                .get("ref")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str);
            cid.is_none() || cid != conv.chat_ref.id.as_deref()
        });
        let colide_outro_sync = chats_meta.is_some_and(|m| {
            m.iter().any(|(ck, cv)| {
                ck != &conv.key
                    && cv
                        .get("folderPath")
                        .and_then(Value::as_str)
                        .is_some_and(|fp| key_of(fp) == k)
            })
        });
        let colide_arquivo = index
            .get(&candidato)
            .is_some_and(crate::index_store::NoIndice::eh_arquivo);
        if !colide_pasta_canal && !colide_outro_sync && !colide_arquivo {
            return candidato;
        }
    }
    format!("{base} ({})", conv.key)
}

fn aplicar_mensagens_conversa<F>(
    index: &mut IndexStore,
    conv: &mut ChatSyncConfig,
    msgs: Vec<MensagemMidia>,
    conhecidas: &mut HashSet<String>,
    cancelado: &AtomicBool,
    on_progresso: &mut F,
) -> Result<usize, String>
where
    F: FnMut(ProgressoSync),
{
    let pasta = resolver_pasta_conversa(index, conv);
    conv.folder_path = Some(pasta.clone());
    let ck = chave_do_ref(&conv.chat_ref);
    let mut maior = conv.last_id;
    let mut novos = 0usize;
    for (idx_msg, m) in msgs.into_iter().enumerate() {
        let vistos = idx_msg + 1;
        if cancelado.load(Ordering::Acquire) {
            break;
        }
        maior = maior.max(m.id);
        let tag = format!("{ck}:{}", m.id);
        if conhecidas.contains(&tag) {
            continue;
        }
        let dir = format!("{pasta}/{}", categoria(&m.info.name, &m.info.mime));
        let _ = index.mkdirp(&dir, true).map_err(|e| e.to_string())?;
        let nome_arq = nome_seguro(&m.info.name, &format!("arquivo_{}", m.id));
        let destino = caminho_livre(index, &format!("{dir}/{nome_arq}"))?;
        let parte = Parte {
            msg_id: m.id,
            size: m.info.size,
            chat: Some(conv.chat_ref.clone()),
            dono: None,
            cx: None,
            thumb: m.info.thumb,
        };
        let mtime = u64::try_from(m.date_sec)
            .ok()
            .map(|s| s.saturating_mul(1000))
            .filter(|&ms| ms > 0);
        let _ = index
            .put_file(&destino, m.info.size, vec![parte], mtime)
            .map_err(|e| e.to_string())?;
        conhecidas.insert(tag);
        novos += 1;
        if novos % 10 == 0 {
            on_progresso(ProgressoSync {
                conversa: conv.title.clone(),
                novos,
                vistos,
            });
        }
    }
    conv.last_id = maior;
    conv.sinc = Some(agora_ms());
    Ok(novos)
}

/// Busca em paralelo (`Semaphore` de 4) todas as midias novas das conversas selecionadas,
/// sem segurar nenhum lock no `IndexStore`.
///
/// # Errors
/// Retorna erro se alguma tarefa de varredura no Telegram falhar.
pub async fn buscar_midias_paralelo(
    storage: &StorageBackend,
    conversas: &[ChatSyncConfig],
    cancelado: &AtomicBool,
) -> Result<Vec<(usize, Vec<MensagemMidia>)>, String> {
    let sem = Arc::new(Semaphore::new(MAX_CONCORRENCIA_SYNC));
    let mut tarefas: JoinSet<(usize, Result<Vec<MensagemMidia>, String>)> = JoinSet::new();
    for (idx_c, conv) in conversas.iter().enumerate() {
        if cancelado.load(Ordering::Acquire) {
            break;
        }
        let st = storage.clone();
        let sem_c = Arc::clone(&sem);
        let chat_ref = conv.chat_ref.clone();
        let last_id = conv.last_id;
        tarefas.spawn(async move {
            let Ok(_permit) = sem_c.acquire_owned().await else {
                return (idx_c, Err("Semaforo de sync fechado.".to_string()));
            };
            let res = st.varrer_midia(&chat_ref, last_id).await;
            (idx_c, res)
        });
    }
    let mut lotes: Vec<(usize, Vec<MensagemMidia>)> = Vec::with_capacity(conversas.len());
    while let Some(joined) = tarefas.join_next().await {
        let (idx_c, res) = joined.map_err(|e| format!("Task de sync falhou: {e}"))?;
        let msgs = res?;
        lotes.push((idx_c, msgs));
    }
    lotes.sort_by_key(|(i, _)| *i);
    Ok(lotes)
}

/// Aplica um lote de mensagens ja baixado de uma conversa diretamente no `IndexStore` atual,
/// sem clonar o indice inteiro e preservando gravacoes concorrentes do `WebDAV`.
///
/// # Errors
/// Retorna erro se a insercao no indice falhar.
pub fn aplicar_lote_conversa<F>(
    index: &mut IndexStore,
    conv: &mut ChatSyncConfig,
    msgs: Vec<MensagemMidia>,
    cancelado: &AtomicBool,
    mut on_progresso: F,
) -> Result<usize, String>
where
    F: FnMut(ProgressoSync),
{
    let mut conhecidas = coletar_conhecidas(index);
    aplicar_mensagens_conversa(
        index,
        conv,
        msgs,
        &mut conhecidas,
        cancelado,
        &mut on_progresso,
    )
}

/// Importa arquivos novos das conversas marcadas usando cursor incremental (`last_id`)
/// e concorrencia controlada (`Semaphore` de 4 permissoes), gravando no indice em lote.
///
/// # Errors
/// Retorna erro se a varredura no Telegram ou insercao no indice falhar.
pub async fn importar_conversas<F>(
    storage: &StorageBackend,
    index: &mut IndexStore,
    conversas: &mut [ChatSyncConfig],
    cancelado: &AtomicBool,
    mut on_progresso: F,
) -> Result<usize, String>
where
    F: FnMut(ProgressoSync),
{
    let lotes = buscar_midias_paralelo(storage, conversas, cancelado).await?;
    let mut conhecidas = coletar_conhecidas(index);
    let mut total = 0usize;
    for (idx_c, msgs) in lotes {
        if cancelado.load(Ordering::Acquire) {
            break;
        }
        if let Some(conv) = conversas.get_mut(idx_c) {
            on_progresso(ProgressoSync {
                conversa: conv.title.clone(),
                novos: 0,
                vistos: msgs.len(),
            });
            total += aplicar_mensagens_conversa(
                index,
                conv,
                msgs,
                &mut conhecidas,
                cancelado,
                &mut on_progresso,
            )?;
        }
    }
    Ok(total)
}

// ---------- Mesclagem em 3 vias entre computadores ----------

fn assinatura_no(no: Option<&NoIndice>) -> Option<String> {
    let n = no?;
    if n.eh_pasta() {
        return Some("d".to_string());
    }
    Some(serde_json::json!([n.size.unwrap_or(0), n.parts, n.mtime]).to_string())
}

fn mesclar_sync_chats(
    base: Option<&Map<String, Value>>,
    local: Option<&Map<String, Value>>,
    remoto: Option<&Map<String, Value>>,
) -> Value {
    let cb = base
        .and_then(|m| m.get("sync"))
        .and_then(|s| s.get("chats"))
        .and_then(Value::as_object);
    let cl = local
        .and_then(|m| m.get("sync"))
        .and_then(|s| s.get("chats"))
        .and_then(Value::as_object);
    let cr = remoto
        .and_then(|m| m.get("sync"))
        .and_then(|s| s.get("chats"))
        .and_then(Value::as_object);
    let mut chaves: HashSet<String> = HashSet::new();
    if let Some(m) = cl {
        chaves.extend(m.keys().cloned());
    }
    if let Some(m) = cr {
        chaves.extend(m.keys().cloned());
    }
    let mut chats = Map::new();
    for k in chaves {
        let l = cl.and_then(|m| m.get(&k));
        let r = cr.and_then(|m| m.get(&k));
        let b = cb.and_then(|m| m.get(&k));
        let escolhido = match (l, r) {
            (Some(lv), None) => lv,
            (None, Some(rv)) => rv,
            (Some(lv), Some(rv)) => {
                let lat = lv.get("at").and_then(Value::as_u64).unwrap_or(0);
                let rat = rv.get("at").and_then(Value::as_u64).unwrap_or(0);
                if lat >= rat {
                    lv
                } else {
                    rv
                }
            }
            (None, None) => continue,
        };
        let max_id = [l, r, b]
            .into_iter()
            .flatten()
            .filter_map(|v| v.get("lastId").and_then(Value::as_i64))
            .max()
            .unwrap_or(0);
        let mut obj = escolhido.as_object().cloned().unwrap_or_default();
        obj.insert("lastId".to_string(), Value::from(max_id));
        chats.insert(k, Value::Object(obj));
    }
    let mut sync_out = remoto
        .and_then(|m| m.get("sync"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(loc_sync) = local.and_then(|m| m.get("sync")).and_then(Value::as_object) {
        for (k, v) in loc_sync {
            sync_out.insert(k.clone(), v.clone());
        }
    }
    sync_out.insert("chats".to_string(), Value::Object(chats));
    Value::Object(sync_out)
}

fn mesclar_entrada_pasta(atual: Option<&Value>, nova: &Value) -> Value {
    let Some(a) = atual else {
        return nova.clone();
    };
    let last_id_novo = nova.get("lastId").and_then(Value::as_i64).unwrap_or(0);
    let at_novo = nova.get("at").and_then(Value::as_u64).unwrap_or(0);
    let last_id_atual = a.get("lastId").and_then(Value::as_i64).unwrap_or(0);
    let at_atual = a.get("at").and_then(Value::as_u64).unwrap_or(0);
    let mut base_v = if at_novo >= at_atual {
        nova.clone()
    } else {
        a.clone()
    };
    if let Some(obj) = base_v.as_object_mut() {
        obj.insert(
            "lastId".to_string(),
            Value::from(last_id_novo.max(last_id_atual)),
        );
    }
    base_v
}

fn mesclar_pastas_meta(
    base: Option<&Map<String, Value>>,
    local: Option<&Map<String, Value>>,
    remoto: Option<&Map<String, Value>>,
) -> Value {
    let mut por_canal: HashMap<String, Value> = HashMap::new();
    for lado in [base, remoto, local] {
        let Some(mapa) = lado
            .and_then(|m| m.get("pastas"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        for ent in mapa.values() {
            if let Some(cid) = ent
                .get("ref")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str)
            {
                let merged = mesclar_entrada_pasta(por_canal.get(cid), ent);
                por_canal.insert(cid.to_string(), merged);
            }
        }
    }
    let mut out = Map::new();
    for lado in [local, remoto] {
        let Some(mapa) = lado
            .and_then(|m| m.get("pastas"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        for ent in mapa.values() {
            if let Some(cid) = ent
                .get("ref")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_str)
            {
                if let Some(v) = por_canal.get(cid) {
                    if let Some(path) = v.get("path").and_then(Value::as_str) {
                        out.insert(key_of(path), v.clone());
                    }
                }
            }
        }
    }
    Value::Object(out)
}

fn mesclar_meta(
    base: Option<&Map<String, Value>>,
    local: Option<&Map<String, Value>>,
    remoto: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let mut out = remoto.cloned().unwrap_or_default();
    if let Some(l) = local {
        for (k, v) in l {
            out.insert(k.clone(), v.clone());
        }
    }
    out.insert("sync".to_string(), mesclar_sync_chats(base, local, remoto));
    let cl = local.and_then(|m| m.get("cifra"));
    let cr = remoto.and_then(|m| m.get("cifra"));
    if let Some(cifra_v) = match (cl, cr) {
        (Some(lv), Some(rv)) => {
            let lat = lv.get("at").and_then(Value::as_u64).unwrap_or(0);
            let rat = rv.get("at").and_then(Value::as_u64).unwrap_or(0);
            Some(if lat >= rat { lv.clone() } else { rv.clone() })
        }
        (Some(lv), None) => Some(lv.clone()),
        (None, Some(rv)) => Some(rv.clone()),
        (None, None) => None,
    } {
        out.insert("cifra".to_string(), cifra_v);
    }
    out.insert(
        "pastas".to_string(),
        mesclar_pastas_meta(base, local, remoto),
    );
    out
}

fn mapear_nos(idx: &IndiceJson) -> HashMap<String, &NoIndice> {
    idx.nodes
        .iter()
        .filter(|n| n.path != "/")
        .map(|n| (key_of(&n.path), n))
        .collect()
}

fn resolver_no_3vias<'a>(
    b: Option<&'a NoIndice>,
    l: Option<&'a NoIndice>,
    r: Option<&'a NoIndice>,
) -> Option<&'a NoIndice> {
    let (sb, sl, sr) = (assinatura_no(b), assinatura_no(l), assinatura_no(r));
    match (l, r) {
        (Some(ln), Some(rn)) => {
            if sl == sr || sr == sb {
                Some(ln)
            } else if sl == sb || rn.mtime > ln.mtime {
                Some(rn)
            } else {
                Some(ln)
            }
        }
        (Some(ln), None) => (!(b.is_some() && sl == sb)).then_some(ln),
        (None, Some(rn)) => (!(b.is_some() && sr == sb)).then_some(rn),
        (None, None) => None,
    }
}

/// Merge em 3 vias de `base`, `local` e `remoto` (compativel com `src/sync.js`).
#[must_use]
pub fn mesclar_indices(
    base: Option<&IndiceJson>,
    local: &IndiceJson,
    remoto: &IndiceJson,
) -> ResultadoMerge {
    let mb = base.map_or_default(mapear_nos);
    let ml = mapear_nos(local);
    let mr = mapear_nos(remoto);
    let mut chaves: HashSet<String> = ml.keys().chain(mr.keys()).cloned().collect();
    let mut nodes: Vec<NoIndice> = Vec::new();
    for k in chaves.drain() {
        if let Some(n) = resolver_no_3vias(
            mb.get(&k).copied(),
            ml.get(&k).copied(),
            mr.get(&k).copied(),
        ) {
            nodes.push(n.clone());
        }
    }
    let meta = mesclar_meta(base.map(|b| &b.meta), Some(&local.meta), Some(&remoto.meta));
    let igual_nos = nodes.len() == mr.len()
        && nodes
            .iter()
            .all(|n| assinatura_no(mr.get(&key_of(&n.path)).copied()) == assinatura_no(Some(n)));
    let igual_meta = meta.get("sync").and_then(|s| s.get("chats"))
        == remoto.meta.get("sync").and_then(|s| s.get("chats"))
        && meta.get("pastas") == remoto.meta.get("pastas")
        && meta.get("cifra") == remoto.meta.get("cifra");
    let igual = igual_nos && igual_meta;
    ResultadoMerge {
        json: IndiceJson {
            app: "infinitydisk".to_string(),
            version: 1,
            rev: local.rev.max(remoto.rev) + u64::from(!igual),
            saved_at: agora_ms(),
            nodes,
            meta,
        },
        igual_ao_remoto: igual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::MemoriaStorage;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn categorias_e_nomes_seguros_windows() {
        assert_eq!(categoria("ferias.JPG", ""), "Fotos");
        assert_eq!(categoria("clip.mkv", ""), "Vídeos");
        assert_eq!(categoria("musica.flac", ""), "Músicas");
        assert_eq!(categoria("relatorio.pdf", ""), "Documentos");
        assert_eq!(categoria("instalador.exe", ""), "Programas");
        assert_eq!(categoria("backup.7z", ""), "Compactados");
        assert_eq!(categoria("semext", "video/mp4"), "Vídeos");
        assert_eq!(nome_seguro("CON.txt", "padrao"), "_CON.txt");
        assert_eq!(
            nome_seguro("a<b>c:d/e\\f|g?h*i...", "padrao"),
            "a_b_c_d_e_f_g_h_i"
        );
        assert_eq!(nome_seguro("   ", "fallback"), "fallback");
    }

    fn add_arq(
        st: &mut IndexStore,
        path: &str,
        msg_id: i64,
        size: u64,
        mtime: u64,
    ) -> Result<(), String> {
        let pt = Parte {
            msg_id,
            size,
            chat: None,
            dono: None,
            cx: None,
            thumb: None,
        };
        st.put_file(path, size, vec![pt], Some(mtime))
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    #[test]
    fn merge_3_vias_preserva_novos_e_propaga_delecoes() -> Result<(), String> {
        let mut base = IndexStore::new(PathBuf::from("/tmp/b.json"));
        add_arq(&mut base, "/comum.txt", 1, 10, 100)?;
        add_arq(&mut base, "/apagado-la.txt", 2, 20, 100)?;
        let base_j = base.to_json();

        let mut local = base.clone();
        add_arq(&mut local, "/novo-aqui.txt", 3, 30, 200)?;

        let mut remoto = base.clone();
        remoto
            .remove("/apagado-la.txt")
            .map_err(|e| e.to_string())?;
        add_arq(&mut remoto, "/novo-la.txt", 4, 40, 300)?;

        let res = mesclar_indices(Some(&base_j), &local.to_json(), &remoto.to_json());
        assert!(!res.igual_ao_remoto);
        let paths: HashSet<String> = res.json.nodes.iter().map(|n| n.path.clone()).collect();
        assert!(
            paths.contains("/comum.txt")
                && paths.contains("/novo-aqui.txt")
                && paths.contains("/novo-la.txt")
        );
        assert!(!paths.contains("/apagado-la.txt"));
        Ok(())
    }

    #[tokio::test]
    async fn importar_conversas_categoriza_e_deduplica() -> Result<(), String> {
        let mem = Arc::new(MemoriaStorage::novo());
        let chat_ref = ChatRef {
            kind: "self".to_string(),
            id: None,
            hash: None,
        };
        mem.injetar_mensagem(
            Some(&chat_ref),
            "foto.jpg",
            "image/jpeg",
            "",
            vec![1, 2, 3],
            1_700_000_000,
        );
        mem.injetar_mensagem(
            Some(&chat_ref),
            "filme.mp4",
            "video/mp4",
            "",
            vec![4, 5, 6, 7],
            1_700_000_010,
        );
        let backend = StorageBackend::Memoria(mem);
        let mut idx = IndexStore::new(PathBuf::from("/tmp/sync-test.json"));
        let mut convs = vec![ChatSyncConfig {
            key: "self".to_string(),
            title: "Mensagens Salvas".to_string(),
            kind: "salvas".to_string(),
            chat_ref,
            on: true,
            last_id: 0,
            at: 0,
            sinc: None,
            folder_path: None,
        }];
        let cancel = AtomicBool::new(false);
        let n1 = importar_conversas(&backend, &mut idx, &mut convs, &cancel, |_| {}).await?;
        assert_eq!(n1, 2);
        assert!(idx.get("/Mensagens Salvas/Fotos/foto.jpg").is_some());
        assert!(idx.get("/Mensagens Salvas/Vídeos/filme.mp4").is_some());

        // Segunda execucao nao duplica nada.
        let n2 = importar_conversas(&backend, &mut idx, &mut convs, &cancel, |_| {}).await?;
        assert_eq!(n2, 0);
        Ok(())
    }

    #[test]
    fn colisao_conversa_sync_com_pasta_canal_usa_sufixo_sync() {
        let mut idx = IndexStore::new(PathBuf::from("/tmp/colisao-sync.json"));
        idx.meta.insert(
            "pastas".to_string(),
            serde_json::json!({
                "/projetos": {
                    "path": "/Projetos",
                    "title": "Projetos",
                    "ref": { "type": "channel", "id": "111", "hash": "222" },
                    "lastId": 0,
                    "at": 1
                }
            }),
        );
        let conv_outro = ChatSyncConfig {
            key: "c999".to_string(),
            title: "Projetos".to_string(),
            kind: "canal".to_string(),
            chat_ref: ChatRef {
                kind: "channel".to_string(),
                id: Some("999".to_string()),
                hash: Some("333".to_string()),
            },
            on: true,
            last_id: 0,
            at: 0,
            sinc: None,
            folder_path: None,
        };
        assert_eq!(
            resolver_pasta_conversa(&idx, &conv_outro),
            "/Projetos (sync)"
        );

        let conv_mesmo = ChatSyncConfig {
            chat_ref: ChatRef {
                kind: "channel".to_string(),
                id: Some("111".to_string()),
                hash: Some("222".to_string()),
            },
            ..conv_outro
        };
        assert_eq!(resolver_pasta_conversa(&idx, &conv_mesmo), "/Projetos");
    }

    #[tokio::test]
    async fn stress_sync_paralelo_8_conversas_800_arquivos() -> Result<(), String> {
        let mem = Arc::new(MemoriaStorage::novo());
        let mut convs = Vec::new();
        for c in 0..8usize {
            let cid = format!("{}", 9000 + c);
            let chat_ref = ChatRef {
                kind: "channel".to_string(),
                id: Some(cid.clone()),
                hash: Some("123".to_string()),
            };
            for f in 0..100usize {
                let nome = format!("item_{f:03}.pdf");
                mem.injetar_mensagem(
                    Some(&chat_ref),
                    &nome,
                    "application/pdf",
                    "",
                    vec![1u8; 8],
                    1_700_000_000,
                );
            }
            convs.push(ChatSyncConfig {
                key: format!("c{cid}"),
                title: format!("Canal {c}"),
                kind: "canal".to_string(),
                chat_ref,
                on: true,
                last_id: 0,
                at: 0,
                sinc: None,
                folder_path: None,
            });
        }
        let backend = StorageBackend::Memoria(mem);
        let mut idx = IndexStore::new(PathBuf::from("/tmp/sync-stress.json"));
        let cancel = AtomicBool::new(false);
        let n1 = importar_conversas(&backend, &mut idx, &mut convs, &cancel, |_| {}).await?;
        assert_eq!(n1, 800);
        assert_eq!(idx.stats().files, 800);
        assert!(idx.get("/Telegram").is_none());
        let n2 = importar_conversas(&backend, &mut idx, &mut convs, &cancel, |_| {}).await?;
        assert_eq!(n2, 0);
        Ok(())
    }
}
