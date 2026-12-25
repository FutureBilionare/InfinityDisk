//! Pastas na raiz da unidade sincronizadas 1:1 com canais privados do Telegram.
//! Compativel com `meta.pastas` de `src/pastas.js`.

use crate::index_store::{base_of, key_of, norm, parent_of, tag_parte, ChatRef, IndexStore, Parte};
use crate::sync::{caminho_livre, nome_seguro, PASTA_RAIZ};
use crate::telegram::StorageBackend;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::time::{SystemTime, UNIX_EPOCH};

const ESPERA_LEGENDA_MS: u64 = 10 * 60 * 1000;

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

/// Resumo exibido no painel "Pastas = canais privados".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumoPasta {
    pub chave: String,
    pub path: String,
    pub title: String,
    pub off: bool,
    pub apagado: bool,
    pub arquivos: usize,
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
    if key_of(&t) == key_of(PASTA_RAIZ) {
        return None;
    }
    Some(t)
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

/// Resolve ou cria o canal privado onde gravar um novo arquivo em `p` (`None` = canal principal).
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
    if norm(p) == top {
        return Ok(None);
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

async fn importar_um_canal(
    storage: &StorageBackend,
    index: &mut IndexStore,
    ent: &mut EntradaPasta,
    conhecidas: &mut HashSet<String>,
) -> Result<(usize, bool), String> {
    if index.get(&ent.path).is_none() {
        let _ = index.mkdirp(&ent.path, true).map_err(|e| e.to_string())?;
    }
    let ck = format!("c{}", ent.chat_ref.id.as_deref().unwrap_or(""));
    let msgs = storage.varrer_canal(&ent.chat_ref, ent.last_id).await?;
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

/// Importa arquivos enviados diretamente nos canais-pasta (pelo celular, por exemplo).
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
    let chaves: Vec<String> = mapa.keys().cloned().collect();
    let mut total = 0usize;
    let mut logs = Vec::new();
    let mut alterou = false;
    for k in chaves {
        let Some(mut ent) = mapa.get(&k).cloned() else {
            continue;
        };
        if ent.off {
            continue;
        }
        let (novos, mudou) = importar_um_canal(storage, index, &mut ent, &mut conhecidas).await?;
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

/// Lista resumida de todas as pastas-canais para exibicao no painel.
#[must_use]
pub fn lista(index: &IndexStore) -> Vec<ResumoPasta> {
    let mapa = ler_mapa(index);
    let mut saida: Vec<ResumoPasta> = mapa
        .into_iter()
        .map(|(chave, e)| {
            let prefixo = format!("{chave}/");
            let arquivos = if e.off {
                0
            } else {
                index
                    .nodes
                    .values()
                    .filter(|n| n.eh_arquivo() && key_of(&n.path).starts_with(&prefixo))
                    .count()
            };
            ResumoPasta {
                chave,
                path: e.path,
                title: e.title,
                off: e.off,
                apagado: e.apagado,
                arquivos,
            }
        })
        .collect();
    saida.sort_by_key(|a| a.path.to_lowercase());
    saida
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
}
