//! Pastas na raiz da unidade sincronizadas 1:1 com canais privados do Telegram.
//! Compativel com `meta.pastas` de `src/pastas.js`.

use crate::index_store::{base_of, key_of, norm, parent_of, tag_parte, ChatRef, IndexStore, Parte};
use crate::sync::categoria;
use crate::sync::{caminho_livre, nome_seguro, PASTA_RAIZ_LEGADA};
use crate::telegram::{MensagemMidia, StorageBackend, INBOX_CHANNEL_TITLE};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinSet;

const ESPERA_LEGENDA_MS: u64 = 10 * 60 * 1000;
const MAX_CONCORRENCIA_PASTAS: usize = 4;

/// Registro de uma pasta-canal persistido em `index.meta.pastas[chave]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntradaPasta {
    pub path: String,
    pub title: String,
    #[serde(rename = "ref")]
    pub chat_ref: ChatRef,
    #[serde(default)]
    pub last_id: i64,
    #[serde(default)]
    pub at: u64,
    #[serde(default)]
    pub off: bool,
    #[serde(default)]
    pub apagado: bool,
}

/// Item de arquivo exibido ao expandir uma pasta no painel para selecao multipla.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArquivoPasta {
    pub path: String,
    pub rel_path: String,
    pub nome: String,
    pub size: u64,
    pub mtime: u64,
    pub cifrado: bool,
}

/// Resultado da exclusao em lote de arquivos selecionados.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultadoApagarBulk {
    pub removidos: usize,
    pub mensagens_apagadas: usize,
}

/// Resumo exibido no painel "Pastas = canais privados".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumoPasta {
    pub chave: String,
    pub path: String,
    pub title: String,
    pub off: bool,
    pub apagado: bool,
    pub oculta: bool,
    pub arquivos: usize,
}

/// Retorna `true` para pastas ocultas/lixeira do sistema (`.Trash-*`, `$RECYCLE.BIN`,
/// `System Volume Information`, `.DS_Store`, `lost+found` e qualquer nome iniciado por `.`).
#[must_use]
pub fn eh_pasta_oculta_sistema(path_ou_nome: &str) -> bool {
    let limpo = path_ou_nome.trim().trim_start_matches(['/', '\\']);
    let seg = limpo.split(['/', '\\']).next().unwrap_or(limpo).trim();
    if seg.is_empty() {
        return false;
    }
    if seg.starts_with('.') {
        return true;
    }
    let baixa = seg.to_ascii_lowercase();
    matches!(
        baixa.as_str(),
        "$recycle.bin"
            | "system volume information"
            | "lost+found"
            | "recycler"
            | "thumbs.db"
            | "desktop.ini"
    )
}

fn agora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Pasta da raiz que contem `p` (`"/Fotos/2026/a.jpg"` -> `Some("/Fotos")`).
/// Retorna `None` para a raiz `/` e para `/Telegram`.
#[must_use]
pub fn topo(p: &str) -> Option<String> {
    let n = norm(p);
    let seg = n.split('/').nth(1)?;
    if seg.is_empty() {
        return None;
    }
    let t = format!("/{seg}");
    if key_of(&t) == key_of(PASTA_RAIZ_LEGADA) {
        return None;
    }
    Some(t)
}

/// Retorna `true` se a pasta raiz `top` pertence a uma conversa sincronizada (`meta.sync.chats`).
#[must_use]
pub fn eh_pasta_sync(index: &IndexStore, top: &str) -> bool {
    let k = key_of(top);
    if k == key_of(PASTA_RAIZ_LEGADA) {
        return true;
    }
    let Some(chats) = index
        .meta
        .get("sync")
        .and_then(|s| s.get("chats"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    chats.values().any(|c| {
        if let Some(fp) = c.get("folderPath").and_then(Value::as_str) {
            if key_of(fp) == k {
                return true;
            }
        }
        c.get("title")
            .and_then(Value::as_str)
            .is_some_and(|t| key_of(&format!("/{}", nome_seguro(t, "Conversa"))) == k)
    })
}

/// Carrega o mapa `meta.pastas` do indice.
#[must_use]
pub fn ler_mapa(index: &IndexStore) -> HashMap<String, EntradaPasta> {
    let Some(obj) = index.meta.get("pastas").and_then(Value::as_object) else {
        return HashMap::new();
    };
    let mut saida = HashMap::new();
    for (k, v) in obj {
        if let Ok(ent) = serde_json::from_value::<EntradaPasta>(v.clone()) {
            saida.insert(k.clone(), ent);
        }
    }
    saida
}

/// Persiste o mapa `meta.pastas` de volta no indice.
pub fn gravar_mapa<S: BuildHasher>(
    index: &mut IndexStore,
    mapa: &HashMap<String, EntradaPasta, S>,
) {
    let mut obj = Map::new();
    for (k, v) in mapa {
        if let Ok(val) = serde_json::to_value(v) {
            obj.insert(k.clone(), val);
        }
    }
    index.meta.insert("pastas".to_string(), Value::Object(obj));
    index.rev = index.rev.saturating_add(1);
}

/// Busca a entrada da pasta de topo `top` no mapa.
#[must_use]
pub fn entrada<S: BuildHasher>(
    mapa: &HashMap<String, EntradaPasta, S>,
    top: &str,
) -> Option<EntradaPasta> {
    mapa.get(&key_of(top)).cloned()
}

/// Busca a entrada correspondente ao `channel_id`.
#[must_use]
pub fn por_canal<'a, S: BuildHasher>(
    mapa: &'a HashMap<String, EntradaPasta, S>,
    canal_id: &str,
) -> Option<(&'a String, &'a EntradaPasta)> {
    mapa.iter()
        .find(|(_, e)| e.chat_ref.id.as_deref() == Some(canal_id))
}

/// Garante que o canal de uso `InfinityDisk` exista e esteja montado na raiz como `/InfinityDisk/`.
///
/// # Errors
/// Retorna erro se nao conseguir criar o canal no Telegram ou a pasta no indice.
pub async fn garantir_pasta_inbox(
    storage: &StorageBackend,
    index: &mut IndexStore,
) -> Result<(EntradaPasta, bool), String> {
    let pasta_inbox = format!("/{INBOX_CHANNEL_TITLE}");
    let chave = key_of(&pasta_inbox);
    let mut mapa = ler_mapa(index);
    if let Some(e) = mapa.get(&chave).cloned() {
        if !e.off && !e.apagado {
            if index.get(&e.path).is_none() {
                let _ = index.mkdirp(&e.path, true).map_err(|err| err.to_string())?;
            }
            return Ok((e, false));
        }
    }
    let (chat_ref, criado) = storage.ensure_inbox_channel().await?;
    let _ = index
        .mkdirp(&pasta_inbox, true)
        .map_err(|err| err.to_string())?;
    let ent = EntradaPasta {
        path: pasta_inbox,
        title: INBOX_CHANNEL_TITLE.to_string(),
        chat_ref,
        last_id: 0,
        at: agora_ms(),
        off: false,
        apagado: false,
    };
    mapa.insert(chave, ent.clone());
    gravar_mapa(index, &mapa);
    Ok((ent, criado))
}

/// Resolve ou cria o canal privado onde gravar um novo arquivo em `p` (`None` = canal principal).
/// Ignora pastas ocultas/lixeira do sistema para nao criar canais indesejados (`.Trash-*`, etc.).
///
/// # Errors
/// Retorna erro se nao conseguir criar o canal no Telegram.
pub async fn canal_para(
    storage: &StorageBackend,
    index: &mut IndexStore,
    p: &str,
) -> Result<Option<ChatRef>, String> {
    let Some(top) = topo(p) else {
        return Ok(None);
    };
    if eh_pasta_oculta_sistema(&top) {
        return Ok(None);
    }
    if norm(p) == top {
        let mapa = ler_mapa(index);
        let inbox_key = key_of(&format!("/{INBOX_CHANNEL_TITLE}"));
        return Ok(mapa
            .get(&inbox_key)
            .filter(|e| !e.off && !e.apagado)
            .map(|e| e.chat_ref.clone()));
    }
    if !index
        .get(&top)
        .is_some_and(crate::index_store::NoIndice::eh_pasta)
    {
        return Ok(None);
    }
    let mut mapa = ler_mapa(index);
    let k = key_of(&top);
    if let Some(e) = mapa.get(&k) {
        if !e.off {
            return Ok(Some(e.chat_ref.clone()));
        }
    }
    let e = criar_ou_religar(storage, &mut mapa, &top).await?;
    gravar_mapa(index, &mapa);
    Ok(Some(e.chat_ref))
}

fn resolver_canal_existente(
    idx: &mut IndexStore,
    p: &str,
    top: &str,
) -> Result<Option<ChatRef>, Option<String>> {
    if norm(p) == top {
        let mapa = ler_mapa(idx);
        let inbox_key = key_of(&format!("/{INBOX_CHANNEL_TITLE}"));
        return Ok(mapa
            .get(&inbox_key)
            .filter(|e| !e.off && !e.apagado)
            .map(|e| e.chat_ref.clone()));
    }
    if !idx
        .get(top)
        .is_some_and(crate::index_store::NoIndice::eh_pasta)
    {
        return Ok(None);
    }
    let mut mapa = ler_mapa(idx);
    let k = key_of(top);
    if let Some(e) = mapa.get_mut(&k) {
        if !e.off {
            return Ok(Some(e.chat_ref.clone()));
        }
        if !e.apagado {
            e.off = false;
            e.at = agora_ms();
            e.last_id = 0;
            let cref = e.chat_ref.clone();
            gravar_mapa(idx, &mapa);
            return Ok(Some(cref));
        }
    }
    Err(Some(base_of(top)))
}

/// Versao sem segurar o lock de `IndexStore` durante RPCs do Telegram (usada em `WebDAV` e `Engine`).
///
/// # Errors
/// Retorna erro se nao conseguir criar o canal privado no Telegram.
pub async fn canal_para_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
    p: &str,
) -> Result<Option<ChatRef>, String> {
    let Some(top) = topo(p) else {
        return Ok(None);
    };
    if eh_pasta_oculta_sistema(&top) {
        return Ok(None);
    }
    let titulo = {
        let mut idx = indice.lock().await;
        match resolver_canal_existente(&mut idx, p, &top) {
            Ok(res) => return Ok(res),
            Err(Some(t)) => t,
            Err(None) => return Ok(None),
        }
    };
    let chat_ref = storage.criar_canal(&titulo).await?;
    let mut idx = indice.lock().await;
    let mut mapa = ler_mapa(&idx);
    let k = key_of(&top);
    if let Some(ex) = mapa.get(&k).filter(|e| !e.off) {
        return Ok(Some(ex.chat_ref.clone()));
    }
    mapa.insert(
        k,
        EntradaPasta {
            path: top,
            title: titulo,
            chat_ref: chat_ref.clone(),
            last_id: 0,
            at: agora_ms(),
            off: false,
            apagado: false,
        },
    );
    gravar_mapa(&mut idx, &mapa);
    Ok(Some(chat_ref))
}

/// Garante `/InfinityDisk/` sem segurar lock de `IndexStore` durante RPCs do Telegram.
///
/// # Errors
/// Retorna erro se nao conseguir criar o canal de uso no Telegram ou a pasta no indice.
pub async fn garantir_pasta_inbox_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
) -> Result<(EntradaPasta, bool), String> {
    let pasta_inbox = format!("/{INBOX_CHANNEL_TITLE}");
    let chave = key_of(&pasta_inbox);
    {
        let mut idx = indice.lock().await;
        let mapa = ler_mapa(&idx);
        if let Some(e) = mapa.get(&chave).cloned() {
            if !e.off && !e.apagado {
                if idx.get(&e.path).is_none() {
                    let _ = idx.mkdirp(&e.path, true).map_err(|err| err.to_string())?;
                }
                criar_subpastas_inbox(&mut idx, &e.path);
                return Ok((e, false));
            }
        }
    }
    let (chat_ref, criado) = storage.ensure_inbox_channel().await?;
    let mut idx = indice.lock().await;
    let _ = idx
        .mkdirp(&pasta_inbox, true)
        .map_err(|err| err.to_string())?;
    criar_subpastas_inbox(&mut idx, &pasta_inbox);
    let mut mapa = ler_mapa(&idx);
    let ent = EntradaPasta {
        path: pasta_inbox,
        title: INBOX_CHANNEL_TITLE.to_string(),
        chat_ref,
        last_id: 0,
        at: agora_ms(),
        off: false,
        apagado: false,
    };
    mapa.insert(chave, ent.clone());
    gravar_mapa(&mut idx, &mapa);
    let _ = idx.save_now();
    Ok((ent, criado))
}

async fn criar_ou_religar(
    storage: &StorageBackend,
    mapa: &mut HashMap<String, EntradaPasta>,
    top: &str,
) -> Result<EntradaPasta, String> {
    let k = key_of(top);
    if let Some(antiga) = mapa.get_mut(&k) {
        if antiga.off && !antiga.apagado {
            antiga.off = false;
            antiga.at = agora_ms();
            antiga.last_id = 0;
            return Ok(antiga.clone());
        }
    }
    let titulo = base_of(top);
    let chat_ref = storage.criar_canal(&titulo).await?;
    let nova = EntradaPasta {
        path: top.to_string(),
        title: titulo,
        chat_ref,
        last_id: 0,
        at: agora_ms(),
        off: false,
        apagado: false,
    };
    mapa.insert(k, nova.clone());
    Ok(nova)
}

/// Gancho ao renomear/mover pasta na unidade. Retorna canal a renomear (se aplicavel) e pasta pendente.
pub fn ao_mover(
    index: &mut IndexStore,
    from: &str,
    to: &str,
    copia: bool,
) -> (Option<(ChatRef, String)>, Option<String>) {
    let de_top = topo(from);
    let para_top = topo(to);
    let mut renomear: Option<(ChatRef, String)> = None;
    if !copia {
        if let Some(ref dt) = de_top {
            let mut mapa = ler_mapa(index);
            if norm(from) == *dt {
                if let Some(mut ent) = mapa.remove(&key_of(dt)) {
                    if let Some(ref pt) = para_top {
                        if norm(to) == *pt {
                            ent.path.clone_from(pt);
                            ent.title = base_of(pt);
                            ent.at = agora_ms();
                            if !ent.off {
                                renomear = Some((ent.chat_ref.clone(), ent.title.clone()));
                            }
                            mapa.insert(key_of(pt), ent);
                            gravar_mapa(index, &mapa);
                            return (renomear, None);
                        }
                    }
                    ent.off = true;
                    ent.at = agora_ms();
                    mapa.insert(key_of(dt), ent);
                    gravar_mapa(index, &mapa);
                }
            }
        }
    }
    (renomear, para_top)
}

/// Gancho antes de apagar `p`: protege canal e mensagens quando a pasta-canal inteira sai da unidade.
pub fn antes_de_apagar(index: &mut IndexStore, p: &str) -> bool {
    let Some(top) = topo(p) else {
        return false;
    };
    if norm(p) != top {
        return false;
    }
    let mut mapa = ler_mapa(index);
    let k = key_of(&top);
    let Some(ent) = mapa.get_mut(&k) else {
        return false;
    };
    if ent.off {
        return false;
    }
    ent.off = true;
    ent.at = agora_ms();
    gravar_mapa(index, &mapa);
    true
}

/// Apaga uma pasta-canal especifica: se `apagar_no_telegram` for `true`, exclui tambem o canal
/// privado e todas as mensagens no Telegram (limpeza 100%); se `false`, remove so do disco/indice
/// mantendo o canal protegido no Telegram (`off = true`).
///
/// # Errors
/// Retorna erro se a pasta nao existir ou se a exclusao do canal no Telegram falhar.
pub async fn apagar_pasta(
    storage: &StorageBackend,
    index: &mut IndexStore,
    chave: &str,
    apagar_no_telegram: bool,
) -> Result<(EntradaPasta, Vec<Parte>), String> {
    let mut mapa = ler_mapa(index);
    let Some(mut ent) = mapa.get(chave).cloned() else {
        return Err("Pasta nao encontrada.".to_string());
    };
    if apagar_no_telegram && !ent.apagado {
        storage.apagar_canal(&ent.chat_ref).await?;
    }
    let mut restos_outros = Vec::new();
    if index.get(&ent.path).is_some() {
        let removidas = index.remove(&ent.path).map_err(|e| e.to_string())?;
        if apagar_no_telegram {
            for pt in removidas {
                let mesmo_canal =
                    pt.chat.as_ref().and_then(|c| c.id.as_deref()) == ent.chat_ref.id.as_deref();
                if !mesmo_canal {
                    restos_outros.push(pt);
                }
            }
        }
    }
    if apagar_no_telegram {
        mapa.remove(chave);
    } else {
        ent.off = true;
        ent.at = agora_ms();
        mapa.insert(chave.to_string(), ent.clone());
    }
    gravar_mapa(index, &mapa);
    Ok((ent, restos_outros))
}

/// Lista todos os arquivos dentro de uma pasta-canal (para selecao granular/bulk na interface).
///
/// # Errors
/// Retorna erro se a pasta nao existir no mapa nem no indice.
pub fn listar_arquivos_pasta(index: &IndexStore, chave: &str) -> Result<Vec<ArquivoPasta>, String> {
    let mapa = ler_mapa(index);
    let pasta_path = mapa
        .get(chave)
        .map(|e| e.path.clone())
        .or_else(|| index.get(chave).map(|n| n.path.clone()))
        .ok_or_else(|| "Pasta nao encontrada.".to_string())?;
    let caminhos = index.arquivos_sob(&pasta_path).map_err(|e| e.to_string())?;
    let prefixo = format!("{}/", pasta_path.trim_end_matches('/'));
    let mut itens = Vec::with_capacity(caminhos.len());
    for caminho in caminhos {
        let Some(no) = index.get(&caminho) else {
            continue;
        };
        let rel = caminho
            .strip_prefix(&prefixo)
            .unwrap_or(&caminho)
            .to_string();
        itens.push(ArquivoPasta {
            nome: base_of(&caminho),
            rel_path: rel,
            path: caminho,
            size: no.size.unwrap_or(0),
            mtime: no.mtime,
            cifrado: no.esta_cifrado(),
        });
    }
    itens.sort_by_key(|a| a.rel_path.to_lowercase());
    Ok(itens)
}

/// Remove varios arquivos selecionados em lote do indice local e apaga suas mensagens orfas no Telegram.
///
/// # Errors
/// Retorna erro se a lista estiver vazia ou se a exclusao no Telegram falhar.
pub async fn apagar_arquivos_bulk(
    storage: &StorageBackend,
    index: &mut IndexStore,
    caminhos: &[String],
) -> Result<ResultadoApagarBulk, String> {
    if caminhos.is_empty() {
        return Err("Selecione pelo menos um arquivo para apagar.".to_string());
    }
    let mut removidos = 0usize;
    let mut partes_removidas = Vec::new();
    for p in caminhos {
        let n = norm(p);
        if n == "/" {
            continue;
        }
        if let Ok(pts) = index.remove(&n) {
            removidos += 1;
            partes_removidas.extend(pts);
        }
    }
    let usadas = index.used_tags();
    let mut grupos: HashMap<String, (Option<ChatRef>, Vec<i64>)> = HashMap::new();
    for pt in partes_removidas {
        if pt.chat.is_some() && pt.dono != Some(true) {
            continue;
        }
        if usadas.contains(&tag_parte(&pt)) {
            continue;
        }
        let k = pt.chat.as_ref().map_or_else(String::new, |c| {
            serde_json::to_string(c).unwrap_or_default()
        });
        grupos
            .entry(k)
            .or_insert_with(|| (pt.chat.clone(), Vec::new()))
            .1
            .push(pt.msg_id);
    }
    let mut mensagens_apagadas = 0usize;
    for (_k, (chat_ref, mut ids)) in grupos {
        ids.sort_unstable();
        ids.dedup();
        storage.delete_messages(&ids, chat_ref.as_ref()).await?;
        mensagens_apagadas += ids.len();
    }
    Ok(ResultadoApagarBulk {
        removidos,
        mensagens_apagadas,
    })
}

/// Reativa uma pasta-canal anteriormente removida da unidade.
///
/// # Errors
/// Retorna erro se a pasta nao existir, o canal foi apagado no Telegram, ou houver conflito de nome.
pub fn reativar(index: &mut IndexStore, chave: &str) -> Result<EntradaPasta, String> {
    let mut mapa = ler_mapa(index);
    let Some(ent) = mapa.get_mut(chave) else {
        return Err("Pasta nao encontrada.".to_string());
    };
    if ent.apagado {
        return Err("Esse canal foi apagado no Telegram.".to_string());
    }
    let caminho = ent.path.clone();
    if index.get(&caminho).is_some() && key_of(&caminho) != chave {
        return Err(format!(
            "Ja existe outra pasta {caminho}. Renomeie ela primeiro."
        ));
    }
    ent.off = false;
    ent.last_id = 0;
    ent.at = agora_ms();
    let copia = ent.clone();
    let _ = index.mkdirp(&caminho, true).map_err(|e| e.to_string())?;
    gravar_mapa(index, &mapa);
    Ok(copia)
}

type GrupoOrigem = (Option<ChatRef>, Vec<(String, usize, i64)>);

fn coletar_grupos_realocacao(
    index: &IndexStore,
    top: &str,
    canal_ref: &ChatRef,
) -> Result<HashMap<String, GrupoOrigem>, String> {
    let arquivos = index.arquivos_sob(top).map_err(|e| e.to_string())?;
    let mut grupos: HashMap<String, GrupoOrigem> = HashMap::new();
    for caminho in arquivos {
        let Some(pts) = index.get(&caminho).and_then(|n| n.parts.as_ref()) else {
            continue;
        };
        for (i, pt) in pts.iter().enumerate() {
            let mesmo = pt
                .chat
                .as_ref()
                .is_some_and(|c| c.kind == "channel" && c.id == canal_ref.id);
            if mesmo {
                continue;
            }
            let chave_orig = pt.chat.as_ref().map_or_else(
                || "tdc".to_string(),
                |c| serde_json::to_string(c).unwrap_or_default(),
            );
            grupos
                .entry(chave_orig)
                .or_insert_with(|| (pt.chat.clone(), Vec::new()))
                .1
                .push((caminho.clone(), i, pt.msg_id));
        }
    }
    Ok(grupos)
}

/// Encaminha para o canal da pasta os arquivos que vieram de outro canal, devolvendo partes orfas.
///
/// # Errors
/// Retorna erro se falhar ao listar arquivos ou encaminhar mensagens.
pub async fn realocar(
    storage: &StorageBackend,
    index: &mut IndexStore,
    top: &str,
    canal_ref: &ChatRef,
) -> Result<(usize, Vec<Parte>), String> {
    let grupos = coletar_grupos_realocacao(index, top, canal_ref)?;
    let mut movidos = 0usize;
    let mut antigos = Vec::new();
    for (_chave, (origem, itens)) in grupos {
        for lote in itens.chunks(100) {
            let ids: Vec<i64> = lote.iter().map(|(_, _, id)| *id).collect();
            let Ok(novos) = storage.encaminhar(origem.as_ref(), &ids, canal_ref).await else {
                continue;
            };
            for (j, (caminho, idx_parte, _)) in lote.iter().enumerate() {
                let Some(Some(novo_id)) = novos.get(j) else {
                    continue;
                };
                if let Some(pt) = index
                    .get_mut(caminho)
                    .and_then(|n| n.parts.as_mut())
                    .and_then(|v| v.get_mut(*idx_parte))
                {
                    antigos.push(pt.clone());
                    pt.msg_id = *novo_id;
                    pt.chat = Some(canal_ref.clone());
                    pt.dono = Some(true);
                    movidos += 1;
                }
            }
        }
    }
    if movidos > 0 {
        index.rev = index.rev.saturating_add(1);
    }
    Ok((movidos, antigos))
}

fn atualizar_pasta_existente(
    c: &crate::telegram::CanalPrivadoTg,
    chave_antiga: &str,
    ent_antiga: &EntradaPasta,
    index: &mut IndexStore,
    mapa: &mut HashMap<String, EntradaPasta>,
) -> Option<String> {
    if ent_antiga.off || c.title == ent_antiga.title {
        return None;
    }
    let novo_path = format!("/{}", nome_seguro(&c.title, "Canal"));
    let mut atualizado = ent_antiga.clone();
    let mut evento = None;
    if key_of(&novo_path) != key_of(&ent_antiga.path)
        && index.get(&novo_path).is_none()
        && index.get(&ent_antiga.path).is_some()
    {
        let _ = index.move_node(&ent_antiga.path, &novo_path, false);
        mapa.remove(chave_antiga);
        evento = Some(format!(
            "Canal renomeado no Telegram: pasta {} agora e {novo_path}.",
            ent_antiga.path
        ));
        atualizado.path.clone_from(&novo_path);
    }
    atualizado.title.clone_from(&c.title);
    atualizado.at = agora_ms();
    mapa.insert(key_of(&atualizado.path), atualizado);
    evento
}

fn registrar_canal_novo(
    c: &crate::telegram::CanalPrivadoTg,
    index: &mut IndexStore,
    mapa: &mut HashMap<String, EntradaPasta>,
) -> Result<Option<String>, String> {
    if eh_pasta_oculta_sistema(&c.title) {
        return Ok(None);
    }
    let ja_no_sync = index
        .meta
        .get("sync")
        .and_then(|s| s.get("chats"))
        .and_then(|ch| ch.get(format!("c{}", c.id)))
        .and_then(|x| x.get("on"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if ja_no_sync {
        return Ok(None);
    }
    let mut p = format!("/{}", nome_seguro(&c.title, "Canal"));
    if index
        .get(&p)
        .is_some_and(crate::index_store::NoIndice::eh_arquivo)
    {
        return Ok(None);
    }
    if mapa.get(&key_of(&p)).is_some_and(|e| !e.off) {
        p = format!("{p} (canal)");
        if index.get(&p).is_some() || mapa.contains_key(&key_of(&p)) {
            return Ok(None);
        }
    }
    let no = index.mkdirp(&p, true).map_err(|e| e.to_string())?;
    mapa.insert(
        key_of(&no.path),
        EntradaPasta {
            path: no.path.clone(),
            title: c.title.clone(),
            chat_ref: ChatRef {
                kind: "channel".to_string(),
                id: Some(c.id.clone()),
                hash: Some(c.hash.clone()),
            },
            last_id: 0,
            at: agora_ms(),
            off: false,
            apagado: false,
        },
    );
    Ok(Some(format!(
        "Canal privado \"{}\" encontrado: virou a pasta {} na unidade.",
        c.title, no.path
    )))
}

/// Detecta canais privados novos, renomeados ou apagados no Telegram.
///
/// # Errors
/// Retorna erro se a consulta de canais falhar.
pub async fn detectar(
    storage: &StorageBackend,
    index: &mut IndexStore,
) -> Result<Vec<String>, String> {
    let canais = storage.meus_canais().await?;
    let mut mapa = ler_mapa(index);
    let mut eventos = Vec::new();
    let mut vistos = HashSet::new();
    let mut alterou = false;

    for c in &canais {
        vistos.insert(c.id.clone());
        let existente = por_canal(&mapa, &c.id).map(|(k, e)| (k.clone(), e.clone()));
        if let Some((chave_antiga, ent_antiga)) = existente {
            if let Some(ev) =
                atualizar_pasta_existente(c, &chave_antiga, &ent_antiga, index, &mut mapa)
            {
                eventos.push(ev);
                alterou = true;
            }
        } else if let Some(ev) = registrar_canal_novo(c, index, &mut mapa)? {
            eventos.push(ev);
            alterou = true;
        }
    }
    let chaves: Vec<String> = mapa.keys().cloned().collect();
    for k in chaves {
        let Some(ent) = mapa.get(&k).cloned() else {
            continue;
        };
        if ent.off
            || ent
                .chat_ref
                .id
                .as_deref()
                .is_some_and(|id| vistos.contains(id))
        {
            continue;
        }
        if storage.canal_existe(&ent.chat_ref).await {
            continue;
        }
        if let Some(m) = mapa.get_mut(&k) {
            m.off = true;
            m.apagado = true;
            m.at = agora_ms();
        }
        if index.get(&ent.path).is_some() {
            let _ = index.remove(&ent.path);
        }
        eventos.push(format!(
            "O canal \"{}\" foi apagado no Telegram: a pasta {} saiu da unidade.",
            ent.title, ent.path
        ));
        alterou = true;
    }
    if alterou {
        gravar_mapa(index, &mapa);
    }
    Ok(eventos)
}

fn destino_msg_canal(
    ent: &EntradaPasta,
    m: &crate::telegram::MensagemMidia,
    agora: u64,
) -> Result<Option<String>, i64> {
    if m.caption.starts_with("🔒 ") {
        return Ok(None);
    }
    let mut destino = format!(
        "{}/{}",
        ent.path,
        nome_seguro(&m.info.name, &format!("arquivo_{}", m.id))
    );
    if let Some(resto_leg) = m.caption.strip_prefix("📁 ") {
        if resto_leg.ends_with(')') && resto_leg.contains("(parte ") {
            return Ok(None);
        }
        let msg_ms = u64::try_from(m.date_sec).unwrap_or(0).saturating_mul(1000);
        if agora.saturating_sub(msg_ms) < ESPERA_LEGENDA_MS {
            return Err(m.id);
        }
        let orig = norm(resto_leg.trim());
        let rel_segs: Vec<String> = orig
            .split('/')
            .skip(2)
            .filter(|s| !s.is_empty())
            .map(|s| nome_seguro(s, "item"))
            .collect();
        if !rel_segs.is_empty() {
            destino = format!("{}/{}", ent.path, rel_segs.join("/"));
        }
    }
    Ok(Some(destino))
}

/// Subpastas criadas automaticamente dentro da pasta de uso.
const SUBPASTAS_INBOX: [&str; 3] = ["Documentos", "Vídeos", "Fotos"];

fn criar_subpastas_inbox(index: &mut IndexStore, raiz: &str) {
    for nome in SUBPASTAS_INBOX {
        // Falha so se o usuario tiver um arquivo com o mesmo nome; nesse caso fica como esta.
        let _ = index.mkdirp(&format!("{raiz}/{nome}"), true);
    }
}

/// O que chega solto na pasta de uso vai para Documentos, Vídeos ou Fotos; o resto fica na raiz.
fn separar_por_tipo(ent: &EntradaPasta, destino: String, mime: &str) -> String {
    if ent.title != INBOX_CHANNEL_TITLE || parent_of(&destino) != ent.path {
        return destino;
    }
    let nome = base_of(&destino);
    let tipo = categoria(&nome, mime);
    if SUBPASTAS_INBOX.contains(&tipo) {
        format!("{}/{tipo}/{nome}", ent.path)
    } else {
        destino
    }
}

fn aplicar_msgs_canal(
    index: &mut IndexStore,
    ent: &mut EntradaPasta,
    msgs: Vec<MensagemMidia>,
    conhecidas: &mut HashSet<String>,
) -> Result<(usize, bool), String> {
    if index.get(&ent.path).is_none() {
        let _ = index.mkdirp(&ent.path, true).map_err(|e| e.to_string())?;
    }
    let ck = format!("c{}", ent.chat_ref.id.as_deref().unwrap_or(""));
    let (mut maior, mut menor_adiado, mut novos, agora) =
        (ent.last_id, i64::MAX, 0usize, agora_ms());
    for m in msgs {
        maior = maior.max(m.id);
        let tag = format!("{ck}:{}", m.id);
        if conhecidas.contains(&tag) {
            continue;
        }
        let destino = match destino_msg_canal(ent, &m, agora) {
            Ok(Some(d)) => d,
            Ok(None) => continue,
            Err(adiado) => {
                menor_adiado = menor_adiado.min(adiado);
                continue;
            }
        };
        let destino = separar_por_tipo(ent, destino, &m.info.mime);
        let dir = parent_of(&destino);
        if index
            .get(&dir)
            .is_some_and(crate::index_store::NoIndice::eh_arquivo)
        {
            continue;
        }
        let _ = index.mkdirp(&dir, true).map_err(|e| e.to_string())?;
        let p = caminho_livre(index, &destino)?;
        let parte = Parte {
            msg_id: m.id,
            size: m.info.size,
            chat: Some(ent.chat_ref.clone()),
            dono: Some(true),
            cx: None,
            thumb: m.info.thumb,
        };
        let mtime = u64::try_from(m.date_sec)
            .ok()
            .map(|s| s.saturating_mul(1000))
            .filter(|&ms| ms > 0);
        let _ = index
            .put_file(&p, m.info.size, vec![parte], mtime)
            .map_err(|e| e.to_string())?;
        conhecidas.insert(tag);
        novos += 1;
    }
    if menor_adiado != i64::MAX {
        maior = ent.last_id.max(maior.min(menor_adiado.saturating_sub(1)));
    }
    let alterou = maior != ent.last_id;
    ent.last_id = maior;
    Ok((novos, alterou))
}

/// Importa arquivos novos de todos os canais-pasta em paralelo (`Semaphore` de 4 permissoes)
/// usando cursor incremental `last_id`, atualizando o indice em lote.
///
/// # Errors
/// Retorna erro se a varredura de canal ou gravacao no indice falhar.
pub async fn importar(
    storage: &StorageBackend,
    index: &mut IndexStore,
) -> Result<(usize, Vec<String>), String> {
    let mut conhecidas: HashSet<String> = HashSet::new();
    for no in index.nodes.values() {
        if let Some(pts) = &no.parts {
            for pt in pts {
                conhecidas.insert(tag_parte(pt));
            }
        }
    }
    let mut mapa = ler_mapa(index);
    let ativos: Vec<(String, ChatRef, i64)> = mapa
        .iter()
        .filter(|(_, e)| !e.off)
        .map(|(k, e)| (k.clone(), e.chat_ref.clone(), e.last_id))
        .collect();
    let sem = Arc::new(Semaphore::new(MAX_CONCORRENCIA_PASTAS));
    let mut tarefas: JoinSet<(String, Result<Vec<MensagemMidia>, String>)> = JoinSet::new();
    for (k, chat_ref, last_id) in ativos {
        let st = storage.clone();
        let sem_c = Arc::clone(&sem);
        tarefas.spawn(async move {
            let Ok(_permit) = sem_c.acquire_owned().await else {
                return (k, Err("Semaforo de pastas fechado.".to_string()));
            };
            let res = st.varrer_canal(&chat_ref, last_id).await;
            (k, res)
        });
    }
    let mut total = 0usize;
    let mut logs = Vec::new();
    let mut alterou = false;
    while let Some(joined) = tarefas.join_next().await {
        let (k, res) = joined.map_err(|e| format!("Task de pasta falhou: {e}"))?;
        let msgs = res?;
        let Some(mut ent) = mapa.get(&k).cloned() else {
            continue;
        };
        let (novos, mudou) = aplicar_msgs_canal(index, &mut ent, msgs, &mut conhecidas)?;
        if mudou {
            mapa.insert(k, ent.clone());
            alterou = true;
        }
        if novos > 0 {
            total += novos;
            logs.push(format!(
                "Canal \"{}\": {novos} arquivo(s) novo(s) na pasta {}.",
                ent.title, ent.path
            ));
        }
    }
    if alterou {
        gravar_mapa(index, &mapa);
    }
    Ok((total, logs))
}

/// Remove da pasta os arquivos cujas mensagens foram apagadas direto no canal do Telegram.
///
/// # Errors
/// Retorna erro se a consulta ao Telegram falhar.
pub async fn verificar_apagados(
    storage: &StorageBackend,
    index: &mut IndexStore,
) -> Result<(Vec<Parte>, Vec<String>), String> {
    let mapa = ler_mapa(index);
    let mut restos_orfas = Vec::new();
    let mut logs = Vec::new();
    for ent in mapa.values() {
        if ent.off {
            continue;
        }
        let arquivos = index.arquivos_sob(&ent.path).map_err(|e| e.to_string())?;
        let mut itens: Vec<(String, i64)> = Vec::new();
        for arq in arquivos {
            if let Some(no) = index.get(&arq) {
                if let Some(pts) = &no.parts {
                    for pt in pts {
                        if pt.chat.as_ref().and_then(|c| c.id.as_deref())
                            == ent.chat_ref.id.as_deref()
                        {
                            itens.push((arq.clone(), pt.msg_id));
                        }
                    }
                }
            }
        }
        let mut sumiram = HashSet::new();
        for lote in itens.chunks(100) {
            let ids: Vec<i64> = lote.iter().map(|(_, id)| *id).collect();
            let existe = storage.mensagens_existem(&ent.chat_ref, &ids).await?;
            for (j, (caminho, _)) in lote.iter().enumerate() {
                if existe.get(j).copied() == Some(false) {
                    sumiram.insert(caminho.clone());
                }
            }
        }
        let qtd = sumiram.len();
        for p in sumiram {
            if let Ok(rem) = index.remove(&p) {
                for pt in rem {
                    if pt.chat.as_ref().and_then(|c| c.id.as_deref()) != ent.chat_ref.id.as_deref()
                    {
                        restos_orfas.push(pt);
                    }
                }
            }
        }
        if qtd > 0 {
            logs.push(format!(
                "Canal \"{}\": {qtd} arquivo(s) apagado(s) no Telegram sairam da pasta.",
                ent.title
            ));
        }
    }
    Ok((restos_orfas, logs))
}

/// Lista resumida de todas as pastas-canais para exibicao no painel em passada unica O(N).
#[must_use]
pub fn lista(index: &IndexStore) -> Vec<ResumoPasta> {
    let mapa = ler_mapa(index);
    let contagens = index.contar_arquivos_por_topo();
    let mut saida: Vec<ResumoPasta> = mapa
        .into_iter()
        .map(|(chave, e)| {
            let arquivos = if e.off {
                0
            } else {
                contagens.get(&chave).copied().unwrap_or(0)
            };
            let oculta = eh_pasta_oculta_sistema(&e.path) || eh_pasta_oculta_sistema(&e.title);
            ResumoPasta {
                chave,
                path: e.path,
                title: e.title,
                off: e.off,
                apagado: e.apagado,
                oculta,
                arquivos,
            }
        })
        .collect();
    saida.sort_by_key(|a| a.path.to_lowercase());
    saida
}

/// Encaminha arquivos de `top` para `canal_ref` sem segurar lock de `IndexStore` durante RPCs.
///
/// # Errors
/// Retorna erro se a listagem da subarvore falhar.
pub async fn realocar_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
    top: &str,
    canal_ref: &ChatRef,
) -> Result<(usize, Vec<Parte>), String> {
    let grupos = {
        let idx = indice.lock().await;
        coletar_grupos_realocacao(&idx, top, canal_ref)?
    };
    let mut movidos = 0usize;
    let mut antigos = Vec::new();
    for (_chave, (origem, itens)) in grupos {
        for lote in itens.chunks(100) {
            let ids: Vec<i64> = lote.iter().map(|(_, _, id)| *id).collect();
            let Ok(novos) = storage.encaminhar(origem.as_ref(), &ids, canal_ref).await else {
                continue;
            };
            let mut idx = indice.lock().await;
            for (j, (caminho, idx_parte, _)) in lote.iter().enumerate() {
                let Some(Some(novo_id)) = novos.get(j) else {
                    continue;
                };
                if let Some(pt) = idx
                    .get_mut(caminho)
                    .and_then(|n| n.parts.as_mut())
                    .and_then(|v| v.get_mut(*idx_parte))
                {
                    antigos.push(pt.clone());
                    pt.msg_id = *novo_id;
                    pt.chat = Some(canal_ref.clone());
                    pt.dono = Some(true);
                    movidos += 1;
                }
            }
            if movidos > 0 {
                idx.rev = idx.rev.saturating_add(1);
            }
        }
    }
    Ok((movidos, antigos))
}

fn aplicar_canais_detectados(
    idx: &mut IndexStore,
    canais: &[crate::telegram::CanalPrivadoTg],
    confirmados_apagados: &HashSet<String>,
) -> Result<Vec<String>, String> {
    let mut mapa = ler_mapa(idx);
    let mut eventos = Vec::new();
    let mut alterou = false;
    for c in canais {
        let existente = por_canal(&mapa, &c.id).map(|(k, e)| (k.clone(), e.clone()));
        if let Some((chave_antiga, ent_antiga)) = existente {
            if let Some(ev) =
                atualizar_pasta_existente(c, &chave_antiga, &ent_antiga, idx, &mut mapa)
            {
                eventos.push(ev);
                alterou = true;
            }
        } else if let Some(ev) = registrar_canal_novo(c, idx, &mut mapa)? {
            eventos.push(ev);
            alterou = true;
        }
    }
    for k in confirmados_apagados {
        let Some(ent) = mapa.get(k).cloned() else {
            continue;
        };
        if let Some(m) = mapa.get_mut(k) {
            m.off = true;
            m.apagado = true;
            m.at = agora_ms();
        }
        if idx.get(&ent.path).is_some() {
            let _ = idx.remove(&ent.path);
        }
        eventos.push(format!(
            "O canal \"{}\" foi apagado no Telegram: a pasta {} saiu da unidade.",
            ent.title, ent.path
        ));
        alterou = true;
    }
    if alterou {
        gravar_mapa(idx, &mapa);
    }
    Ok(eventos)
}

/// Detecta canais privados novos/renomeados/apagados sem segurar lock durante rede.
///
/// # Errors
/// Retorna erro se a consulta de canais falhar.
pub async fn detectar_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
) -> Result<Vec<String>, String> {
    let canais = storage.meus_canais().await?;
    let vistos: HashSet<String> = canais.iter().map(|c| c.id.clone()).collect();
    let suspeitos_apagados: Vec<(String, ChatRef)> = {
        let idx = indice.lock().await;
        ler_mapa(&idx)
            .into_iter()
            .filter(|(_, e)| {
                !e.off
                    && !e
                        .chat_ref
                        .id
                        .as_deref()
                        .is_some_and(|id| vistos.contains(id))
            })
            .map(|(k, e)| (k, e.chat_ref))
            .collect()
    };
    let mut confirmados_apagados = HashSet::new();
    for (k, cref) in suspeitos_apagados {
        if !storage.canal_existe(&cref).await {
            confirmados_apagados.insert(k);
        }
    }
    let mut idx = indice.lock().await;
    aplicar_canais_detectados(&mut idx, &canais, &confirmados_apagados)
}

fn aplicar_importacao_pastas(
    idx: &mut IndexStore,
    recebidos: Vec<(String, Vec<MensagemMidia>)>,
) -> Result<(usize, Vec<String>), String> {
    let mut conhecidas: HashSet<String> = idx.used_tags();
    let mut mapa = ler_mapa(idx);
    let mut total = 0usize;
    let mut logs = Vec::new();
    let mut alterou = false;
    for (k, msgs) in recebidos {
        let Some(mut ent) = mapa.get(&k).cloned() else {
            continue;
        };
        let (novos, mudou) = aplicar_msgs_canal(idx, &mut ent, msgs, &mut conhecidas)?;
        if mudou {
            mapa.insert(k, ent.clone());
            alterou = true;
        }
        if novos > 0 {
            total += novos;
            logs.push(format!(
                "Canal \"{}\": {novos} arquivo(s) novo(s) na pasta {}.",
                ent.title, ent.path
            ));
        }
    }
    if alterou {
        gravar_mapa(idx, &mapa);
    }
    Ok((total, logs))
}

/// Importa arquivos novos dos canais-pasta em paralelo sem segurar lock durante a rede.
///
/// # Errors
/// Retorna erro se a varredura ou atualizacao do indice falhar.
pub async fn importar_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
) -> Result<(usize, Vec<String>), String> {
    let ativos: Vec<(String, ChatRef, i64)> = {
        let idx = indice.lock().await;
        ler_mapa(&idx)
            .into_iter()
            .filter(|(_, e)| !e.off)
            .map(|(k, e)| (k, e.chat_ref, e.last_id))
            .collect()
    };
    let sem = Arc::new(Semaphore::new(MAX_CONCORRENCIA_PASTAS));
    let mut tarefas: JoinSet<(String, Result<Vec<MensagemMidia>, String>)> = JoinSet::new();
    for (k, chat_ref, last_id) in ativos {
        let st = storage.clone();
        let sem_c = Arc::clone(&sem);
        tarefas.spawn(async move {
            let Ok(_permit) = sem_c.acquire_owned().await else {
                return (k, Err("Semaforo de pastas fechado.".to_string()));
            };
            (k, st.varrer_canal(&chat_ref, last_id).await)
        });
    }
    let mut recebidos = Vec::new();
    while let Some(joined) = tarefas.join_next().await {
        let (k, res) = joined.map_err(|e| format!("Task de pasta falhou: {e}"))?;
        let msgs = res?;
        if !msgs.is_empty() {
            recebidos.push((k, msgs));
        }
    }
    if recebidos.is_empty() {
        return Ok((0, Vec::new()));
    }
    let mut idx = indice.lock().await;
    aplicar_importacao_pastas(&mut idx, recebidos)
}

fn coletar_alvos_verificacao(idx: &IndexStore) -> Vec<(EntradaPasta, Vec<(String, i64)>)> {
    let mapa = ler_mapa(idx);
    let mut saida = Vec::new();
    for ent in mapa.into_values().filter(|e| !e.off) {
        let Ok(arqs) = idx.arquivos_sob(&ent.path) else {
            continue;
        };
        let mut itens = Vec::new();
        for arq in arqs {
            if let Some(pts) = idx.get(&arq).and_then(|n| n.parts.as_ref()) {
                for pt in pts {
                    if pt.chat.as_ref().and_then(|c| c.id.as_deref()) == ent.chat_ref.id.as_deref()
                    {
                        itens.push((arq.clone(), pt.msg_id));
                    }
                }
            }
        }
        if !itens.is_empty() {
            saida.push((ent, itens));
        }
    }
    saida
}

/// Verifica mensagens apagadas nos canais sem segurar lock durante RPCs.
///
/// # Errors
/// Retorna erro se a consulta ao Telegram falhar.
pub async fn verificar_apagados_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
) -> Result<(Vec<Parte>, Vec<String>), String> {
    let alvos = {
        let idx = indice.lock().await;
        coletar_alvos_verificacao(&idx)
    };
    let mut restos_orfas = Vec::new();
    let mut logs = Vec::new();
    for (ent, itens) in alvos {
        let mut sumiram = HashSet::new();
        for lote in itens.chunks(100) {
            let ids: Vec<i64> = lote.iter().map(|(_, id)| *id).collect();
            let existe = storage.mensagens_existem(&ent.chat_ref, &ids).await?;
            for (j, (caminho, _)) in lote.iter().enumerate() {
                if existe.get(j).copied() == Some(false) {
                    sumiram.insert(caminho.clone());
                }
            }
        }
        if sumiram.is_empty() {
            continue;
        }
        let qtd = sumiram.len();
        let mut idx = indice.lock().await;
        for p in sumiram {
            if let Ok(rem) = idx.remove(&p) {
                for pt in rem {
                    if pt.chat.as_ref().and_then(|c| c.id.as_deref()) != ent.chat_ref.id.as_deref()
                    {
                        restos_orfas.push(pt);
                    }
                }
            }
        }
        logs.push(format!(
            "Canal \"{}\": {qtd} arquivo(s) apagado(s) no Telegram sairam da pasta.",
            ent.title
        ));
    }
    Ok((restos_orfas, logs))
}

/// Apaga pasta-canal sem segurar lock durante exclusao do canal no Telegram.
///
/// # Errors
/// Retorna erro se a pasta nao existir ou a exclusao no Telegram falhar.
pub async fn apagar_pasta_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
    chave: &str,
    apagar_no_telegram: bool,
) -> Result<(EntradaPasta, Vec<Parte>), String> {
    let ent = {
        let idx = indice.lock().await;
        ler_mapa(&idx)
            .get(chave)
            .cloned()
            .ok_or_else(|| "Pasta nao encontrada.".to_string())?
    };
    if apagar_no_telegram && !ent.apagado {
        storage.apagar_canal(&ent.chat_ref).await?;
    }
    let mut idx = indice.lock().await;
    let mut mapa = ler_mapa(&idx);
    let mut restos_outros = Vec::new();
    if idx.get(&ent.path).is_some() {
        let removidas = idx.remove(&ent.path).map_err(|e| e.to_string())?;
        if apagar_no_telegram {
            for pt in removidas {
                let mesmo =
                    pt.chat.as_ref().and_then(|c| c.id.as_deref()) == ent.chat_ref.id.as_deref();
                if !mesmo {
                    restos_outros.push(pt);
                }
            }
        }
    }
    if apagar_no_telegram {
        mapa.remove(chave);
    } else if let Some(m) = mapa.get_mut(chave) {
        m.off = true;
        m.at = agora_ms();
    }
    gravar_mapa(&mut idx, &mapa);
    let _ = idx.save_now();
    Ok((ent, restos_outros))
}

/// Remove varios arquivos em lote sem segurar lock durante `deleteMessages` no Telegram.
///
/// # Errors
/// Retorna erro se a lista estiver vazia ou se a exclusao no Telegram falhar.
pub async fn apagar_arquivos_bulk_lock_safe(
    storage: &StorageBackend,
    indice: &Arc<AsyncMutex<IndexStore>>,
    caminhos: &[String],
) -> Result<ResultadoApagarBulk, String> {
    if caminhos.is_empty() {
        return Err("Selecione pelo menos um arquivo para apagar.".to_string());
    }
    let (removidos, grupos) = {
        let mut idx = indice.lock().await;
        let mut rem_count = 0usize;
        let mut partes_removidas = Vec::new();
        for p in caminhos {
            let n = norm(p);
            if n == "/" {
                continue;
            }
            if let Ok(pts) = idx.remove(&n) {
                rem_count += 1;
                partes_removidas.extend(pts);
            }
        }
        let usadas = idx.used_tags();
        let mut grupos: HashMap<String, (Option<ChatRef>, Vec<i64>)> = HashMap::new();
        for pt in partes_removidas {
            if (pt.chat.is_some() && pt.dono != Some(true)) || usadas.contains(&tag_parte(&pt)) {
                continue;
            }
            let k = pt.chat.as_ref().map_or_else(String::new, |c| {
                serde_json::to_string(c).unwrap_or_default()
            });
            grupos
                .entry(k)
                .or_insert_with(|| (pt.chat.clone(), Vec::new()))
                .1
                .push(pt.msg_id);
        }
        let _ = idx.save_now();
        (rem_count, grupos)
    };
    let mut mensagens_apagadas = 0usize;
    for (_k, (chat_ref, mut ids)) in grupos {
        ids.sort_unstable();
        ids.dedup();
        storage.delete_messages(&ids, chat_ref.as_ref()).await?;
        mensagens_apagadas += ids.len();
    }
    Ok(ResultadoApagarBulk {
        removidos,
        mensagens_apagadas,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::MemoriaStorage;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[tokio::test]
    async fn ciclo_completo_pastas_canais_protecao_e_reativacao() -> Result<(), String> {
        let mem = Arc::new(MemoriaStorage::novo());
        let backend = StorageBackend::Memoria(Arc::clone(&mem));
        let mut idx = IndexStore::new(PathBuf::from("/tmp/pastas-test.json"));
        idx.mkdir("/Projetos").map_err(|e| e.to_string())?;

        // Primeiro arquivo em /Projetos cria canal privado automaticamente.
        let canal = canal_para(&backend, &mut idx, "/Projetos/doc.txt")
            .await?
            .ok_or_else(|| "canal nao criado".to_string())?;
        assert_eq!(canal.kind, "channel");
        assert!(canal_para(&backend, &mut idx, "/Telegram/algo.txt")
            .await?
            .is_none());

        // Canal criado pelo celular vira pasta na unidade e importa arquivos dele.
        mem.injetar_canal("777", "888", "Celular");
        let ch_cel = ChatRef {
            kind: "channel".to_string(),
            id: Some("777".to_string()),
            hash: Some("888".to_string()),
        };
        mem.injetar_mensagem(
            Some(&ch_cel),
            "nota.pdf",
            "application/pdf",
            "",
            vec![9, 8, 7],
            1_700_000_000,
        );
        let evs = detectar(&backend, &mut idx).await?;
        assert_eq!(evs.len(), 1);
        assert!(idx.get("/Celular").is_some());

        let (novos, _) = importar(&backend, &mut idx).await?;
        assert_eq!(novos, 1);
        assert!(idx.get("/Celular/nota.pdf").is_some());

        // Apagar pasta inteira protege o canal (retorna true e marca off=true).
        assert!(antes_de_apagar(&mut idx, "/Celular"));
        let _ = idx.remove("/Celular").map_err(|e| e.to_string())?;
        let resumo = lista(&idx);
        assert!(resumo.iter().any(|p| p.chave == "/celular" && p.off));

        // Reativar devolve a pasta.
        let reat = reativar(&mut idx, "/celular")?;
        assert!(!reat.off);
        assert!(idx.get("/Celular").is_some());
        Ok(())
    }

    fn injetar_arq_pasta(
        mem: &MemoriaStorage,
        idx: &mut IndexStore,
        canal: &ChatRef,
        path: &str,
        dados: Vec<u8>,
    ) -> Result<(), String> {
        let nome = base_of(path);
        let size = dados.len() as u64;
        let mid = mem.injetar_mensagem(
            Some(canal),
            &nome,
            "application/octet-stream",
            "",
            dados,
            1_700_000_000,
        );
        let pt = Parte {
            msg_id: mid,
            size,
            chat: Some(canal.clone()),
            dono: Some(true),
            cx: None,
            thumb: None,
        };
        idx.put_file(path, size, vec![pt], None)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    #[tokio::test]
    async fn apagar_completo_e_bulk_removem_mensagens_indice_e_canal() -> Result<(), String> {
        let mem = Arc::new(MemoriaStorage::novo());
        let backend = StorageBackend::Memoria(Arc::clone(&mem));
        let mut idx = IndexStore::new(PathBuf::from("/tmp/pastas-del100.json"));
        idx.mkdir("/Temp").map_err(|e| e.to_string())?;
        let canal = canal_para(&backend, &mut idx, "/Temp/a.bin")
            .await?
            .ok_or_else(|| "canal ausente".to_string())?;
        injetar_arq_pasta(&mem, &mut idx, &canal, "/Temp/a.bin", vec![1, 2, 3])?;
        injetar_arq_pasta(&mem, &mut idx, &canal, "/Temp/b.bin", vec![4, 5])?;

        let arqs = listar_arquivos_pasta(&idx, "/temp")?;
        assert_eq!(arqs.len(), 2);

        let bulk = apagar_arquivos_bulk(&backend, &mut idx, &["/Temp/b.bin".to_string()]).await?;
        assert_eq!(bulk.removidos, 1);
        assert_eq!(bulk.mensagens_apagadas, 1);
        assert!(idx.get("/Temp/b.bin").is_none());
        assert!(idx.get("/Temp/a.bin").is_some());

        let (ent, _) = apagar_pasta(&backend, &mut idx, "/temp", true).await?;
        assert_eq!(ent.path, "/Temp");
        assert!(idx.get("/Temp").is_none());
        assert_eq!(lista(&idx).len(), 0);
        assert!(!backend.canal_existe(&canal).await);
        assert_eq!(mem.total_mensagens(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn canal_inbox_infinitydisk_separado_do_canal_logs() -> Result<(), String> {
        let mem = Arc::new(MemoriaStorage::novo());
        let backend = StorageBackend::Memoria(Arc::clone(&mem));
        let mut idx = IndexStore::new(PathBuf::from("/tmp/pastas-inbox.json"));

        let (ent, criado) = garantir_pasta_inbox(&backend, &mut idx).await?;
        assert!(criado);
        assert_eq!(ent.path, "/InfinityDisk");
        assert!(idx.get("/InfinityDisk").is_some());
        let solto = |n: &str| format!("/InfinityDisk/{n}");
        assert_eq!(
            separar_por_tipo(&ent, solto("a.pdf"), ""),
            solto("Documentos/a.pdf")
        );
        assert_eq!(
            separar_por_tipo(&ent, solto("v.mp4"), ""),
            solto("Vídeos/v.mp4")
        );
        assert_eq!(
            separar_por_tipo(&ent, solto("x"), "image/jpeg"),
            solto("Fotos/x")
        );
        assert_eq!(separar_por_tipo(&ent, solto("a.zip"), ""), solto("a.zip"));

        // Arquivo enviado em /InfinityDisk/foto.jpg vai para o canal de uso InfinityDisk.
        let dest = canal_para(&backend, &mut idx, "/InfinityDisk/foto.jpg")
            .await?
            .ok_or_else(|| "canal inbox ausente".to_string())?;
        assert_eq!(dest.id, ent.chat_ref.id);

        // Arquivo enviado pelo celular no canal InfinityDisk aparece em /InfinityDisk/ no disco.
        mem.injetar_mensagem(
            Some(&ent.chat_ref),
            "celular.jpg",
            "image/jpeg",
            "",
            vec![7, 8, 9],
            1_700_000_000,
        );
        let (novos, _) = importar(&backend, &mut idx).await?;
        assert_eq!(novos, 1);
        assert!(idx.get("/InfinityDisk/Fotos/celular.jpg").is_some());
        Ok(())
    }

    #[tokio::test]
    async fn ignora_pastas_ocultas_lixeira_e_marca_oculta_na_lista() -> Result<(), String> {
        assert!(eh_pasta_oculta_sistema("/.Trash-1000"));
        assert!(eh_pasta_oculta_sistema(".DS_Store"));
        assert!(eh_pasta_oculta_sistema("/$RECYCLE.BIN"));
        assert!(eh_pasta_oculta_sistema("/System Volume Information"));
        assert!(!eh_pasta_oculta_sistema("/Fotos"));

        let mem = Arc::new(MemoriaStorage::novo());
        let backend = StorageBackend::Memoria(Arc::clone(&mem));
        let mut idx = IndexStore::new(PathBuf::from("/tmp/pastas-ocultas.json"));
        idx.mkdir("/.Trash-1000").map_err(|e| e.to_string())?;
        // Nao deve auto-criar canal para .Trash-1000.
        assert!(canal_para(&backend, &mut idx, "/.Trash-1000/lixo.jpg")
            .await?
            .is_none());

        // Mas uma pasta oculta ja salva no indice aparece com oculta=true para o usuario poder apagar.
        let mut mapa = ler_mapa(&idx);
        mapa.insert(
            "/.trash-1000".to_string(),
            EntradaPasta {
                path: "/.Trash-1000".to_string(),
                title: ".Trash-1000".to_string(),
                chat_ref: ChatRef {
                    kind: "channel".to_string(),
                    id: Some("999".to_string()),
                    hash: Some("111".to_string()),
                },
                last_id: 0,
                at: 1,
                off: false,
                apagado: false,
            },
        );
        gravar_mapa(&mut idx, &mapa);
        let resumo = lista(&idx);
        assert_eq!(resumo.len(), 1);
        assert!(resumo[0].oculta);
        Ok(())
    }
}
