//! Servidor `WebDAV` local (`127.0.0.1`) em `axum`, ligado ao `IndexStore`, `StorageBackend`
//! (`Telegram` ou `Memoria`) e `cifra` AES-256-CTR.
//! Suporta `OPTIONS`, `PROPFIND`, `PROPPATCH`, `GET` (com `Range`), `HEAD`, `PUT` em fluxo
//! (partes > 2 GB), `DELETE`, `MKCOL`, `MOVE`, `COPY`, `LOCK` e `UNLOCK`.

use crate::index_store::{
    base_of, norm, parent_of, tag_parte, ChatRef, ErroIndice, IndexStore, NoIndice, Parte,
};
use crate::pastas;
use crate::telegram::{EnvioFluxo, StorageBackend, CHUNK_DOWNLOAD};
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use axum::Router;
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::StreamExt;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;

pub const PART_SIZE: u64 = 1900 * 1024 * 1024;
const FAKE_TOTAL: u64 = 1_125_899_906_842_624; // 1 PiB
const CARENCIA_APAGAR_PADRAO_MS: u64 = 2 * 60 * 1000;
const INTERVALO_EVENTO_PROGRESSO_MS: u64 = 250;
const BLOCO_STREAM_PARALELO: u64 = CHUNK_DOWNLOAD * 4;
const PATH_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Transferencia ativa exibida na interface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AtividadeTransferencia {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub done: u64,
    pub total: u64,
    pub started: u64,
}

/// Eventos emitidos pelo servidor `WebDAV` para o motor principal.
#[derive(Debug, Clone)]
pub enum EventoDrive {
    Log(String),
    IndiceAlterado,
    AtividadeMudou,
    PastaPendente(String),
    RenomearCanal { chat_ref: ChatRef, titulo: String },
}

/// Estado compartilhado entre handlers HTTP do servidor `WebDAV`.
#[derive(Clone)]
pub struct DriveContext {
    pub indice: Arc<AsyncMutex<IndexStore>>,
    pub storage: StorageBackend,
    pub token: Option<String>,
    pub part_size: u64,
    pub carencia_apagar_ms: u64,
    pub cifrar_envios: Arc<AtomicBool>,
    pub ativas: Arc<Mutex<HashMap<String, AtividadeTransferencia>>>,
    ultimo_evento_ms: Arc<AtomicU64>,
    pub eventos_tx: mpsc::UnboundedSender<EventoDrive>,
}

/// Instancia em execucao do servidor `WebDAV` local.
pub struct DriveServer {
    pub port: u16,
    pub ctx: DriveContext,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl DriveServer {
    /// Inicia o servidor `WebDAV` em `127.0.0.1:0` (porta livre atribuida pelo SO).
    ///
    /// # Errors
    /// Retorna erro se nao conseguir abrir socket TCP em loopback.
    pub async fn iniciar(ctx: DriveContext) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("Falha ao abrir porta WebDAV em 127.0.0.1: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Falha ao consultar porta WebDAV: {e}"))?
            .port();
        let app = Router::new()
            .fallback(tratar_requisicao)
            .with_state(ctx.clone());
        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Ok(Self {
            port,
            ctx,
            shutdown_tx: Some(tx),
            task: Some(task),
        })
    }

    /// Encerra o servidor `WebDAV` graciosamente.
    pub async fn encerrar(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), h).await;
        }
    }

    /// Lista transferencias ativas no momento.
    #[must_use]
    pub fn ativas(&self) -> Vec<AtividadeTransferencia> {
        self.ctx
            .ativas
            .lock()
            .map_or_else(|_| Vec::new(), |g| g.values().cloned().collect())
    }
}

impl DriveContext {
    /// Constroi contexto padrao com tamanho de parte de 1900 MiB.
    #[must_use]
    pub fn novo(
        indice: Arc<AsyncMutex<IndexStore>>,
        storage: StorageBackend,
        token: Option<String>,
        cifrar_envios: Arc<AtomicBool>,
        eventos_tx: mpsc::UnboundedSender<EventoDrive>,
    ) -> Self {
        Self {
            indice,
            storage,
            token,
            part_size: PART_SIZE,
            carencia_apagar_ms: CARENCIA_APAGAR_PADRAO_MS,
            cifrar_envios,
            ativas: Arc::new(Mutex::new(HashMap::new())),
            ultimo_evento_ms: Arc::new(AtomicU64::new(0)),
            eventos_tx,
        }
    }

    fn log(&self, msg: String) {
        let _ = self.eventos_tx.send(EventoDrive::Log(msg));
    }

    fn track(&self, kind: &str, name: &str, total: u64) -> String {
        let mut rnd = [0u8; 4];
        rand::rngs::OsRng.fill_bytes(&mut rnd);
        let id = hex::encode(rnd);
        let item = AtividadeTransferencia {
            id: id.clone(),
            kind: kind.to_string(),
            name: name.to_string(),
            done: 0,
            total,
            started: agora_ms(),
        };
        if let Ok(mut g) = self.ativas.lock() {
            g.insert(id.clone(), item);
        }
        let _ = self.eventos_tx.send(EventoDrive::AtividadeMudou);
        id
    }

    fn atualizar_progresso(&self, id: &str, done: u64) {
        if let Ok(mut g) = self.ativas.lock() {
            if let Some(it) = g.get_mut(id) {
                it.done = done;
            }
        }
        let agora = agora_ms();
        let anterior = self.ultimo_evento_ms.load(Ordering::Relaxed);
        if agora.saturating_sub(anterior) >= INTERVALO_EVENTO_PROGRESSO_MS
            && self
                .ultimo_evento_ms
                .compare_exchange(anterior, agora, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            let _ = self.eventos_tx.send(EventoDrive::AtividadeMudou);
        }
    }

    fn untrack(&self, id: &str) {
        if let Ok(mut g) = self.ativas.lock() {
            g.remove(id);
        }
        let _ = self.eventos_tx.send(EventoDrive::AtividadeMudou);
    }
}

fn agora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

fn formatar_http_date(ms: u64) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(0);
    DateTime::<Utc>::from_timestamp(secs, 0)
        .unwrap_or(DateTime::UNIX_EPOCH)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn formatar_iso_date(ms: u64) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(0);
    DateTime::<Utc>::from_timestamp(secs, 0)
        .unwrap_or(DateTime::UNIX_EPOCH)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn esc_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn href_of(p: &str, is_dir: bool) -> String {
    let enc: String = p
        .split('/')
        .map(|seg| utf8_percent_encode(seg, PATH_ENCODE_SET).to_string())
        .collect::<Vec<_>>()
        .join("/");
    if is_dir && !enc.ends_with('/') {
        format!("{enc}/")
    } else {
        enc
    }
}

fn mime_para_caminho(p: &str) -> &'static str {
    let ext = p.rsplit('.').next().map_or_default(str::to_ascii_lowercase);
    match ext.as_str() {
        "txt" => "text/plain",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn etag_do_no(no: &NoIndice) -> String {
    let tags: Vec<String> = no
        .parts
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|x| match &x.chat {
            Some(c) => {
                let l = c.kind.chars().next().unwrap_or('u');
                format!("{l}{}.{}", c.id.as_deref().unwrap_or(""), x.msg_id)
            }
            None => x.msg_id.to_string(),
        })
        .collect();
    format!("\"{}-{}\"", tags.join("-"), no.size.unwrap_or(0))
}

fn path_da_req(uri_path: &str) -> String {
    let dec = percent_encoding::percent_decode_str(uri_path).decode_utf8_lossy();
    norm(&dec)
}

fn resposta_simples(status: StatusCode, corpo: impl Into<Body>) -> Response<Body> {
    let mut resp = Response::new(corpo.into());
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert("DAV", HeaderValue::from_static("1,2"));
    h.insert("MS-Author-Via", HeaderValue::from_static("DAV"));
    resp
}

fn erro_indice_para_http(err: &ErroIndice) -> Response<Body> {
    let status = match err {
        ErroIndice::NaoEncontrado(_) => StatusCode::NOT_FOUND,
        ErroIndice::JaExiste(_) => StatusCode::PRECONDITION_FAILED,
        ErroIndice::EhPasta(_) => StatusCode::METHOD_NOT_ALLOWED,
        ErroIndice::NaoEhPasta(_) => StatusCode::CONFLICT,
        ErroIndice::SemPermissao(_) => StatusCode::FORBIDDEN,
        ErroIndice::Invalido(_) => StatusCode::BAD_REQUEST,
        ErroIndice::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    resposta_simples(status, err.to_string())
}

fn validar_auth(ctx: &DriveContext, headers: &HeaderMap) -> bool {
    let Some(ref esperado) = ctx.token else {
        return true;
    };
    let esperado_hdr = format!("Bearer {esperado}");
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == esperado_hdr)
}

async fn tratar_requisicao(State(ctx): State<DriveContext>, req: Request<Body>) -> Response<Body> {
    if !validar_auth(&ctx, req.headers()) {
        let mut r = resposta_simples(StatusCode::UNAUTHORIZED, "");
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return r;
    }
    let metodo = req.method().as_str().to_string();
    let caminho = path_da_req(req.uri().path());
    match metodo.as_str() {
        "OPTIONS" => {
            let mut r = resposta_simples(StatusCode::OK, "");
            r.headers_mut().insert(
                header::ALLOW,
                HeaderValue::from_static(
                    "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, MKCOL, MOVE, COPY, LOCK, UNLOCK",
                ),
            );
            r
        }
        "PROPFIND" => tratar_propfind(&ctx, req.headers(), &caminho).await,
        "PROPPATCH" => tratar_proppatch(&ctx, &caminho).await,
        "GET" | "HEAD" => {
            tratar_get(&ctx, req.method() == Method::HEAD, req.headers(), &caminho).await
        }
        "PUT" => tratar_put(&ctx, req, &caminho).await,
        "DELETE" => tratar_delete(&ctx, &caminho).await,
        "MKCOL" => tratar_mkcol(&ctx, &caminho).await,
        "MOVE" => tratar_move_copy(&ctx, req.headers(), &caminho, false).await,
        "COPY" => tratar_move_copy(&ctx, req.headers(), &caminho, true).await,
        "LOCK" => tratar_lock(&ctx, &caminho).await,
        "UNLOCK" => resposta_simples(StatusCode::NO_CONTENT, ""),
        _ => resposta_simples(StatusCode::METHOD_NOT_ALLOWED, ""),
    }
}

fn prop_xml(no: &NoIndice, usado_raiz: Option<u64>) -> String {
    let is_dir = no.eh_pasta();
    let mtime = formatar_http_date(no.mtime);
    let ctime = formatar_iso_date(if no.ctime > 0 { no.ctime } else { no.mtime });
    let nome = if no.path == "/" {
        "InfinityDisk".to_string()
    } else {
        base_of(&no.path)
    };
    let mut props = format!(
        "<D:displayname>{}</D:displayname><D:getlastmodified>{mtime}</D:getlastmodified><D:creationdate>{ctime}</D:creationdate>",
        esc_xml(&nome)
    );
    if is_dir {
        props.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
        if let Some(used) = usado_raiz {
            let disp = FAKE_TOTAL.saturating_sub(used);
            let _ = write!(
                props,
                "<D:quota-used-bytes>{used}</D:quota-used-bytes><D:quota-available-bytes>{disp}</D:quota-available-bytes>"
            );
        }
    } else {
        let len = no.size.unwrap_or(0);
        let content_type = mime_para_caminho(&no.path);
        let etag = etag_do_no(no);
        let _ = write!(
            props,
            "<D:resourcetype/><D:getcontentlength>{len}</D:getcontentlength><D:getcontenttype>{content_type}</D:getcontenttype><D:getetag>{}</D:getetag>",
            esc_xml(&etag)
        );
    }
    props.push_str("<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock>");
    format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop>{props}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        esc_xml(&href_of(&no.path, is_dir))
    )
}

async fn tratar_propfind(ctx: &DriveContext, headers: &HeaderMap, caminho: &str) -> Response<Body> {
    let depth = headers
        .get("depth")
        .and_then(|v| v.to_str().ok())
        .map_or(1, |s| i32::from(s.trim() != "0"));
    let (no, filhos, usado) = {
        let idx = ctx.indice.lock().await;
        let Some(no) = idx.get(caminho).cloned() else {
            return resposta_simples(StatusCode::NOT_FOUND, "");
        };
        let filhos = if depth > 0 && no.eh_pasta() {
            idx.list(caminho)
        } else {
            Vec::new()
        };
        let usado = (no.path == "/").then(|| idx.stats().bytes);
        (no, filhos, usado)
    };
    let mut xml = String::with_capacity(256 + filhos.len().saturating_mul(380));
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    xml.push_str(&prop_xml(&no, usado));
    for f in &filhos {
        xml.push_str(&prop_xml(f, None));
    }
    xml.push_str("</D:multistatus>");
    let mut r = resposta_simples(StatusCode::MULTI_STATUS, xml);
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

async fn tratar_proppatch(ctx: &DriveContext, caminho: &str) -> Response<Body> {
    let no = { ctx.indice.lock().await.get(caminho).cloned() };
    let Some(no) = no else {
        return resposta_simples(StatusCode::NOT_FOUND, "");
    };
    let href = esc_xml(&href_of(&no.path, no.eh_pasta()));
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\"><D:response><D:href>{href}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
    );
    let mut r = resposta_simples(StatusCode::MULTI_STATUS, xml);
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    r
}

fn parsear_range(header_val: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header_val.trim().strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    if size == 0 {
        return Some(Err(()));
    }
    if a.is_empty() {
        let sufixo: u64 = b.parse().ok()?;
        if sufixo == 0 {
            return Some(Err(()));
        }
        return Some(Ok((size.saturating_sub(sufixo), size - 1)));
    }
    let inicio: u64 = a.parse().ok()?;
    let fim: u64 = if b.is_empty() {
        size - 1
    } else {
        b.parse::<u64>().ok()?.min(size - 1)
    };
    if inicio >= size || inicio > fim {
        return Some(Err(()));
    }
    Some(Ok((inicio, fim)))
}

async fn tratar_get(
    ctx: &DriveContext,
    eh_head: bool,
    headers: &HeaderMap,
    caminho: &str,
) -> Response<Body> {
    let (no, filhos) = {
        let idx = ctx.indice.lock().await;
        let Some(no) = idx.get(caminho).cloned() else {
            return resposta_simples(StatusCode::NOT_FOUND, "");
        };
        let filhos = if no.eh_pasta() {
            idx.list(caminho)
        } else {
            Vec::new()
        };
        (no, filhos)
    };
    if no.eh_pasta() {
        return responder_html_pasta(&no, &filhos, eh_head);
    }
    let size = no.size.unwrap_or(0);
    let (start, end, status) = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        Some(rng) if size > 0 => match parsear_range(rng, size) {
            Some(Ok((s, e))) => (s, e, StatusCode::PARTIAL_CONTENT),
            Some(Err(())) => {
                let mut r = resposta_simples(StatusCode::RANGE_NOT_SATISFIABLE, "");
                if let Ok(hv) = HeaderValue::from_str(&format!("bytes */{size}")) {
                    r.headers_mut().insert(header::CONTENT_RANGE, hv);
                }
                return r;
            }
            None => (0, size.saturating_sub(1), StatusCode::OK),
        },
        _ => (0, size.saturating_sub(1), StatusCode::OK),
    };
    if no.esta_cifrado() && ctx.storage.chave_cifra().is_none() {
        ctx.log(format!("Arquivo cifrado sem a senha neste PC: {}", no.path));
        return resposta_simples(
            StatusCode::FORBIDDEN,
            "Arquivo cifrado: falta a senha de criptografia neste PC",
        );
    }
    let len = if size == 0 { 0 } else { end - start + 1 };
    let corpo = if eh_head || size == 0 {
        Body::empty()
    } else {
        criar_stream_leitura(ctx.clone(), no.clone(), start, end)
    };
    montar_resposta_get(status, &no, start, end, size, len, corpo)
}

fn responder_html_pasta(no: &NoIndice, filhos: &[NoIndice], eh_head: bool) -> Response<Body> {
    let html = if eh_head {
        String::new()
    } else {
        let mut itens = String::new();
        for c in filhos {
            let _ = write!(
                itens,
                "<li><a href=\"{}\">{}{}</a></li>",
                esc_xml(&href_of(&c.path, c.eh_pasta())),
                esc_xml(&base_of(&c.path)),
                if c.eh_pasta() { "/" } else { "" }
            );
        }
        format!(
            "<!doctype html><meta charset=\"utf-8\"><h3>{}</h3><ul>{itens}</ul>",
            esc_xml(&no.path)
        )
    };
    let mut r = resposta_simples(StatusCode::OK, html);
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    r
}

fn montar_resposta_get(
    status: StatusCode,
    no: &NoIndice,
    start: u64,
    end: u64,
    size: u64,
    len: u64,
    corpo: Body,
) -> Response<Body> {
    let mut r = resposta_simples(status, corpo);
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_para_caminho(&no.path)),
    );
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(hv) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&formatar_http_date(no.mtime)) {
        h.insert(header::LAST_MODIFIED, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&etag_do_no(no)) {
        h.insert(header::ETAG, hv);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(hv) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
            h.insert(header::CONTENT_RANGE, hv);
        }
    }
    r
}

fn criar_stream_leitura(ctx: DriveContext, no: NoIndice, start: u64, end: u64) -> Body {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let total = end - start + 1;
    let track_id = ctx.track("baixando", &base_of(&no.path), total);
    tokio::spawn(async move {
        let mut part_start = 0u64;
        let mut lidos = 0u64;
        let mut blocos_consec = 0u32;
        let partes = no.parts.unwrap_or_default();
        'outer: for part in partes {
            let part_end = part_start.saturating_add(part.size).saturating_sub(1);
            if part.size > 0 && part_end >= start && part_start <= end {
                let rel_s = start.max(part_start) - part_start;
                let rel_e = end.min(part_end) - part_start;
                let mut cursor = rel_s;
                while cursor <= rel_e {
                    // Leituras pequenas (icones/cabecalhos) puxam 1 MiB; streaming continuo acelera 4x em paralelo.
                    let janela = if blocos_consec >= 2 {
                        BLOCO_STREAM_PARALELO
                    } else {
                        CHUNK_DOWNLOAD
                    };
                    let fim_bloco = cursor.saturating_add(janela).saturating_sub(1).min(rel_e);
                    match ctx.storage.read_range(&part, cursor, fim_bloco).await {
                        Ok(bytes) if !bytes.is_empty() => {
                            let n = bytes.len() as u64;
                            lidos = lidos.saturating_add(n);
                            blocos_consec = blocos_consec.saturating_add(1);
                            ctx.atualizar_progresso(&track_id, lidos);
                            if tx.send(Ok(Bytes::from(bytes))).await.is_err() {
                                break 'outer;
                            }
                            cursor = cursor.saturating_add(n);
                        }
                        Ok(_) => break,
                        Err(e) => {
                            ctx.log(format!("Falha ao ler {}: {e}", no.path));
                            let _ = tx.send(Err(std::io::Error::other(e))).await;
                            break 'outer;
                        }
                    }
                }
            }
            part_start = part_start.saturating_add(part.size);
        }
        ctx.untrack(&track_id);
    });
    Body::from_stream(ReceiverStream::new(rx))
}

struct EstadoPut {
    caminho: String,
    nome: String,
    total: Option<u64>,
    n_partes: Option<u64>,
    chave: Option<[u8; 32]>,
    canal_ref: Option<ChatRef>,
    partes: Vec<Parte>,
    envio: Option<EnvioFluxo>,
    no_envio: u64,
    enviado_antes: u64,
    track_id: String,
}

impl EstadoPut {
    fn novo(
        ctx: &DriveContext,
        caminho: &str,
        total: Option<u64>,
        chave: Option<[u8; 32]>,
        canal_ref: Option<ChatRef>,
    ) -> Self {
        let nome = base_of(caminho);
        let track_id = ctx.track("enviando", &nome, total.unwrap_or(0));
        Self {
            caminho: caminho.to_string(),
            nome,
            total,
            n_partes: total.map(|t| t.div_ceil(ctx.part_size).max(1)),
            chave,
            canal_ref,
            partes: Vec::new(),
            envio: None,
            no_envio: 0,
            enviado_antes: 0,
            track_id,
        }
    }

    fn abrir_parte(&mut self, ctx: &DriveContext) -> Result<(), String> {
        let i = self.partes.len() as u64;
        let tam = self.total.map(|tot| {
            ctx.part_size
                .min(tot.saturating_sub(i.saturating_mul(ctx.part_size)))
        });
        let multi = self.n_partes.map_or(i > 0, |n| n > 1);
        let nome_tg = if self.chave.is_some() {
            let mut rnd = [0u8; 8];
            rand::rngs::OsRng.fill_bytes(&mut rnd);
            format!("{}.tdc", hex::encode(rnd))
        } else if multi {
            format!("{}.parte{:03}", self.nome, i + 1)
        } else {
            self.nome.clone()
        };
        let env = ctx
            .storage
            .novo_envio(nome_tg, tam, self.canal_ref.clone(), self.chave)?;
        self.envio = Some(env);
        self.no_envio = 0;
        Ok(())
    }

    async fn fechar_parte(&mut self) -> Result<(), String> {
        let Some(env) = self.envio.take() else {
            return Ok(());
        };
        let i = self.partes.len() as u64;
        let caption = if self.chave.is_some() {
            "🔒 InfinityDisk (arquivo cifrado)".to_string()
        } else if self.n_partes.is_some_and(|n| n > 1) || (self.n_partes.is_none() && i > 0) {
            let sufixo = self.n_partes.map_or(String::new(), |n| format!("/{n}"));
            format!("📁 {} (parte {}{sufixo})", self.caminho, i + 1)
        } else {
            format!("📁 {}", self.caminho)
        };
        let res = env.concluir(&caption).await?;
        self.enviado_antes = self.enviado_antes.saturating_add(res.size);
        self.partes.push(Parte {
            msg_id: res.msg_id,
            size: res.size,
            chat: self.canal_ref.clone(),
            dono: self.canal_ref.as_ref().map(|_| true),
            cx: res.cx,
            thumb: None,
        });
        self.no_envio = 0;
        Ok(())
    }
}

async fn validar_alvo_put(ctx: &DriveContext, caminho: &str) -> Result<bool, Response<Body>> {
    if caminho == "/" {
        return Err(resposta_simples(StatusCode::METHOD_NOT_ALLOWED, ""));
    }
    let idx = ctx.indice.lock().await;
    let pai = parent_of(caminho);
    if !idx.get(&pai).is_some_and(NoIndice::eh_pasta) {
        return Err(resposta_simples(
            StatusCode::CONFLICT,
            "Pasta pai nao existe",
        ));
    }
    if let Some(ex) = idx.get(caminho) {
        if ex.eh_pasta() {
            return Err(resposta_simples(StatusCode::METHOD_NOT_ALLOWED, ""));
        }
        return Ok(true);
    }
    Ok(false)
}

async fn consumir_stream_put(
    ctx: &DriveContext,
    st: &mut EstadoPut,
    body: Body,
) -> Result<(), String> {
    let mut stream = body.into_data_stream();
    while let Some(item) = stream.next().await {
        let mut chunk = item.map_err(|e| format!("Falha ao ler corpo PUT: {e}"))?;
        while !chunk.is_empty() {
            if st.envio.is_none() {
                st.abrir_parte(ctx)?;
            }
            let livre = ctx.part_size.saturating_sub(st.no_envio);
            let take = usize::try_from(livre)
                .unwrap_or(chunk.len())
                .min(chunk.len());
            let fatia = chunk.split_to(take);
            if let Some(ref mut env) = st.envio {
                let rec = env.escrever(&fatia).await?;
                ctx.atualizar_progresso(&st.track_id, st.enviado_antes.saturating_add(rec));
            }
            st.no_envio = st.no_envio.saturating_add(take as u64);
            if st.no_envio >= ctx.part_size {
                st.fechar_parte().await?;
            }
        }
    }
    if st.envio.is_some() && st.no_envio > 0 {
        st.fechar_parte().await?;
    }
    let recebido: u64 = st.partes.iter().map(|p| p.size).sum();
    if let Some(tot) = st.total {
        if recebido != tot {
            return Err(format!("Envio incompleto ({recebido} de {tot} bytes)"));
        }
    }
    Ok(())
}

async fn desfazer_put(ctx: &DriveContext, st: &mut EstadoPut) {
    if let Some(ref mut env) = st.envio {
        env.cancelar();
    }
    if !st.partes.is_empty() {
        let ids: Vec<i64> = st.partes.iter().map(|p| p.msg_id).collect();
        let _ = ctx
            .storage
            .delete_messages(&ids, st.canal_ref.as_ref())
            .await;
    }
    ctx.untrack(&st.track_id);
}

async fn tratar_put(ctx: &DriveContext, req: Request<Body>, caminho: &str) -> Response<Body> {
    let existed = match validar_alvo_put(ctx, caminho).await {
        Ok(ex) => ex,
        Err(resp) => return resp,
    };
    let total = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let chave = ctx
        .cifrar_envios
        .load(Ordering::Acquire)
        .then(|| ctx.storage.chave_cifra())
        .flatten();
    let canal_ref = match pastas::canal_para_lock_safe(&ctx.storage, &ctx.indice, caminho).await {
        Ok(c) => c,
        Err(e) => return resposta_simples(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let mut st = EstadoPut::novo(ctx, caminho, total, chave, canal_ref);
    if let Err(e) = consumir_stream_put(ctx, &mut st, req.into_body()).await {
        desfazer_put(ctx, &mut st).await;
        return resposta_simples(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    ctx.untrack(&st.track_id);
    let size: u64 = st.partes.iter().map(|p| p.size).sum();
    let antigas = {
        let mut idx = ctx.indice.lock().await;
        match idx.put_file(caminho, size, st.partes, None) {
            Ok(old) => old,
            Err(e) => return erro_indice_para_http(&e),
        }
    };
    let _ = ctx.eventos_tx.send(EventoDrive::IndiceAlterado);
    ctx.log(format!(
        "Enviado ao Telegram: {caminho} ({size} bytes{})",
        if chave.is_some() { ", cifrado" } else { "" }
    ));
    agendar_apagar_orfas(ctx.clone(), antigas, ctx.carencia_apagar_ms);
    let status = if existed {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    };
    resposta_simples(status, "")
}

/// Apaga do Telegram as mensagens que nenhum arquivo do indice usa mais.
pub async fn apagar_orfas_agora(ctx: &DriveContext, partes: Vec<Parte>) {
    if partes.is_empty() {
        return;
    }
    let usadas: HashSet<String> = { ctx.indice.lock().await.used_tags() };
    let mut grupos: HashMap<String, (Option<ChatRef>, Vec<i64>)> = HashMap::new();
    for x in partes {
        if x.chat.is_some() && x.dono != Some(true) {
            continue;
        }
        if usadas.contains(&tag_parte(&x)) {
            continue;
        }
        let k = x.chat.as_ref().map_or_else(String::new, |c| {
            serde_json::to_string(c).unwrap_or_default()
        });
        grupos
            .entry(k)
            .or_insert_with(|| (x.chat.clone(), Vec::new()))
            .1
            .push(x.msg_id);
    }
    for (_k, (chat_ref, ids)) in grupos {
        if let Err(e) = ctx.storage.delete_messages(&ids, chat_ref.as_ref()).await {
            ctx.log(format!("Nao consegui apagar mensagens antigas: {e}"));
        }
    }
}

fn agendar_apagar_orfas(ctx: DriveContext, partes: Vec<Parte>, carencia_ms: u64) {
    if partes.is_empty() {
        return;
    }
    tokio::spawn(async move {
        if carencia_ms > 0 {
            tokio::time::sleep(Duration::from_millis(carencia_ms)).await;
        }
        apagar_orfas_agora(&ctx, partes).await;
    });
}

async fn tratar_delete(ctx: &DriveContext, caminho: &str) -> Response<Body> {
    let (manter, removidas) = {
        let mut idx = ctx.indice.lock().await;
        let manter = pastas::antes_de_apagar(&mut idx, caminho);
        match idx.remove(caminho) {
            Ok(rem) => (manter, rem),
            Err(e) => return erro_indice_para_http(&e),
        }
    };
    let _ = ctx.eventos_tx.send(EventoDrive::IndiceAlterado);
    if !manter {
        apagar_orfas_agora(ctx, removidas).await;
    }
    resposta_simples(StatusCode::NO_CONTENT, "")
}

async fn tratar_mkcol(ctx: &DriveContext, caminho: &str) -> Response<Body> {
    {
        let mut idx = ctx.indice.lock().await;
        if idx.get(caminho).is_some() {
            return resposta_simples(StatusCode::METHOD_NOT_ALLOWED, "");
        }
        if idx.get(&parent_of(caminho)).is_none() {
            return resposta_simples(StatusCode::CONFLICT, "");
        }
        if let Err(e) = idx.mkdir(caminho) {
            return erro_indice_para_http(&e);
        }
    }
    let _ = ctx.eventos_tx.send(EventoDrive::IndiceAlterado);
    if let Some(top) = pastas::topo(caminho) {
        if !pastas::eh_pasta_oculta_sistema(&top) {
            let _ = ctx.eventos_tx.send(EventoDrive::PastaPendente(top));
        }
    }
    resposta_simples(StatusCode::CREATED, "")
}

fn extrair_destino(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("destination")?.to_str().ok()?.trim();
    let path_bruto = if let Some(pos) = raw.find("://") {
        let resto = &raw[pos + 3..];
        resto.find('/').map_or("/", |i| &resto[i..])
    } else {
        raw
    };
    let sem_query = path_bruto.split('?').next().unwrap_or(path_bruto);
    Some(path_da_req(sem_query))
}

async fn tratar_move_copy(
    ctx: &DriveContext,
    headers: &HeaderMap,
    caminho: &str,
    eh_copy: bool,
) -> Response<Body> {
    let Some(destino) = extrair_destino(headers) else {
        return resposta_simples(StatusCode::BAD_REQUEST, "Sem Destination");
    };
    let overwrite = headers
        .get("overwrite")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| !v.eq_ignore_ascii_case("F"));
    let (existed, removidas, renomear, pendente) = {
        let mut idx = ctx.indice.lock().await;
        let existed = idx.get(&destino).is_some();
        let res = if eh_copy {
            idx.copy_node(caminho, &destino, overwrite)
        } else {
            idx.move_node(caminho, &destino, overwrite)
        };
        let removidas = match res {
            Ok(r) => r,
            Err(e) => return erro_indice_para_http(&e),
        };
        let (ren, pend) = pastas::ao_mover(&mut idx, caminho, &destino, eh_copy);
        (existed, removidas, ren, pend)
    };
    let _ = ctx.eventos_tx.send(EventoDrive::IndiceAlterado);
    apagar_orfas_agora(ctx, removidas).await;
    if let Some((chat_ref, titulo)) = renomear {
        let _ = ctx
            .eventos_tx
            .send(EventoDrive::RenomearCanal { chat_ref, titulo });
    }
    if let Some(top) = pendente {
        let _ = ctx.eventos_tx.send(EventoDrive::PastaPendente(top));
    }
    resposta_simples(
        if existed {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CREATED
        },
        "",
    )
}

async fn tratar_lock(ctx: &DriveContext, caminho: &str) -> Response<Body> {
    let mut rnd = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut rnd);
    let token = format!("opaquelocktoken:{}", hex::encode(rnd));
    {
        let mut idx = ctx.indice.lock().await;
        if idx.get(caminho).is_none()
            && idx.get(&parent_of(caminho)).is_some_and(NoIndice::eh_pasta)
        {
            let _ = idx.put_file(caminho, 0, Vec::new(), None);
        }
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:timeout>Second-3600</D:timeout><D:locktoken><D:href>{token}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>"
    );
    let mut r = resposta_simples(StatusCode::OK, xml);
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    if let Ok(hv) = HeaderValue::from_str(&format!("<{token}>")) {
        r.headers_mut().insert("Lock-Token", hv);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::MemoriaStorage;
    use std::path::PathBuf;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn http_req(
        port: u16,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<(u16, String, Vec<u8>), String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| e.to_string())?;
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (k, v) in headers {
            let _ = write!(raw, "{k}: {v}\r\n");
        }
        raw.push_str("\r\n");
        stream
            .write_all(raw.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stream.write_all(body).await.map_err(|e| e.to_string())?;
        let mut resp = Vec::new();
        stream
            .read_to_end(&mut resp)
            .await
            .map_err(|e| e.to_string())?;
        let sep = resp
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| "resposta HTTP sem cabecalho".to_string())?;
        let head = String::from_utf8_lossy(&resp[..sep]).to_string();
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("status invalido: {head}"))?;
        Ok((status, head, resp[sep + 4..].to_vec()))
    }

    async fn iniciar_servidor_teste(
        part_size: u64,
        cifrar: bool,
    ) -> Result<(DriveServer, Arc<MemoriaStorage>), String> {
        let mem = Arc::new(MemoriaStorage::novo());
        let backend = StorageBackend::Memoria(Arc::clone(&mem));
        if cifrar {
            backend.definir_chave_cifra(Some([0xAB; 32]));
        }
        let idx = Arc::new(AsyncMutex::new(IndexStore::new(PathBuf::from(
            "/tmp/webdav-test-idx.json",
        ))));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut ctx = DriveContext::novo(
            idx,
            backend,
            Some("tok-secreto".to_string()),
            Arc::new(AtomicBool::new(cifrar)),
            tx,
        );
        ctx.part_size = part_size;
        ctx.carencia_apagar_ms = 0;
        let srv = DriveServer::iniciar(ctx).await?;
        Ok((srv, mem))
    }

    #[tokio::test]
    async fn webdav_fluxo_completo_multipart_cifrado_range_move_delete() -> Result<(), String> {
        let (mut srv, mem) = iniciar_servidor_teste(50, true).await?;
        let auth = [("Authorization", "Bearer tok-secreto")];

        // 401 sem token.
        let (st_unauth, _, _) = http_req(srv.port, "OPTIONS", "/", &[], &[]).await?;
        assert_eq!(st_unauth, 401);

        // OPTIONS + MKCOL + PUT multipart (130 bytes -> 3 partes cifradas de 50+50+30).
        let (st_opt, _, _) = http_req(srv.port, "OPTIONS", "/", &auth, &[]).await?;
        assert_eq!(st_opt, 200);
        let (st_mk, _, _) = http_req(srv.port, "MKCOL", "/Docs", &auth, &[]).await?;
        assert_eq!(st_mk, 201);
        let payload: Vec<u8> = (0u8..130u8).collect();
        let (st_put, _, _) = http_req(srv.port, "PUT", "/Docs/grande.bin", &auth, &payload).await?;
        assert_eq!(st_put, 201);

        // GET completo + GET Range cruzando fronteira de partes (45..105) + 416 invalido.
        let (st_get, _, corpo) = http_req(srv.port, "GET", "/Docs/grande.bin", &auth, &[]).await?;
        assert_eq!(st_get, 200);
        assert_eq!(corpo, payload);

        let rng_hdr = [
            ("Authorization", "Bearer tok-secreto"),
            ("Range", "bytes=45-104"),
        ];
        let (st_206, _, fatia) =
            http_req(srv.port, "GET", "/Docs/grande.bin", &rng_hdr, &[]).await?;
        assert_eq!(st_206, 206);
        assert_eq!(fatia, &payload[45..105]);

        let bad_rng = [
            ("Authorization", "Bearer tok-secreto"),
            ("Range", "bytes=999-1000"),
        ];
        let (st_416, _, _) = http_req(srv.port, "GET", "/Docs/grande.bin", &bad_rng, &[]).await?;
        assert_eq!(st_416, 416);

        // PROPFIND Depth 1 + MOVE + DELETE arquivo limpa mensagens orfas.
        let (st_pf, _, xml) = http_req(srv.port, "PROPFIND", "/Docs", &auth, &[]).await?;
        assert_eq!(st_pf, 207);
        assert!(String::from_utf8_lossy(&xml).contains("grande.bin"));

        let mv_hdr = [
            ("Authorization", "Bearer tok-secreto"),
            ("Destination", "http://127.0.0.1/Docs/renomeado.bin"),
        ];
        let (status_move, _, _) =
            http_req(srv.port, "MOVE", "/Docs/grande.bin", &mv_hdr, &[]).await?;
        assert_eq!(status_move, 201);

        let (st_del, _, _) =
            http_req(srv.port, "DELETE", "/Docs/renomeado.bin", &auth, &[]).await?;
        assert_eq!(st_del, 204);
        assert_eq!(mem.total_mensagens(), 0);
        srv.encerrar().await;
        Ok(())
    }

    #[tokio::test]
    async fn ataque_put_abortado_faz_rollback_e_concorrencia_nao_corrompe() -> Result<(), String> {
        let (mut srv, mem) = iniciar_servidor_teste(64, false).await?;
        let auth = [("Authorization", "Bearer tok-secreto")];

        // PUT abortado no meio (anuncia Content-Length: 200, envia 100 e fecha socket).
        let mut s = TcpStream::connect(("127.0.0.1", srv.port))
            .await
            .map_err(|e| e.to_string())?;
        let req = format!(
            "PUT /quebrado.bin HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer tok-secreto\r\nContent-Length: 200\r\n\r\n",
            srv.port
        );
        s.write_all(req.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        s.write_all(&[7u8; 100]).await.map_err(|e| e.to_string())?;
        drop(s);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(srv.ctx.indice.lock().await.get("/quebrado.bin").is_none());
        assert_eq!(mem.total_mensagens(), 0);

        // 20 PUTs simultaneos em paralelo nao corrompem o indice.
        let mut tasks = tokio::task::JoinSet::new();
        let port = srv.port;
        for i in 0..20usize {
            tasks.spawn(async move {
                let p = format!("/arq_{i:02}.txt");
                let body = format!("conteudo-{i}");
                http_req(
                    port,
                    "PUT",
                    &p,
                    &[("Authorization", "Bearer tok-secreto")],
                    body.as_bytes(),
                )
                .await
            });
        }
        while let Some(r) = tasks.join_next().await {
            let (code, _, _) = r.map_err(|e| e.to_string())??;
            assert!(code == 201 || code == 204);
        }
        assert_eq!(srv.ctx.indice.lock().await.stats().files, 20);

        // Path traversal nao escapa da raiz nem apaga `/`.
        let (st_del_root, _, _) = http_req(srv.port, "DELETE", "/../../..", &auth, &[]).await?;
        assert_eq!(st_del_root, 403);
        srv.encerrar().await;
        Ok(())
    }

    #[tokio::test]
    async fn ataque_acentos_copy_compartilha_msg_lock_e_ranges_especiais() -> Result<(), String> {
        let (mut srv, mem) = iniciar_servidor_teste(1024, false).await?;
        let auth = [("Authorization", "Bearer tok-secreto")];

        // LOCK cria arquivo vazio e devolve Lock-Token; UNLOCK devolve 204.
        let (st_lk, head_lk, _) = http_req(srv.port, "LOCK", "/novo.txt", &auth, &[]).await?;
        assert_eq!(st_lk, 200);
        assert!(head_lk.to_ascii_lowercase().contains("lock-token:"));
        let (st_ul, _, _) = http_req(srv.port, "UNLOCK", "/novo.txt", &auth, &[]).await?;
        assert_eq!(st_ul, 204);

        // Arquivo com espacos e acentos + ranges sufixo e aberto.
        let encoded = "/Caf%C3%A9%20e%20A%C3%A7%C3%BAcar.txt";
        let dados = b"0123456789abcdefghij";
        let (st_put, _, _) = http_req(srv.port, "PUT", encoded, &auth, dados).await?;
        assert_eq!(st_put, 201);
        assert_eq!(mem.total_mensagens(), 1);

        let rng_suf = [
            ("Authorization", "Bearer tok-secreto"),
            ("Range", "bytes=-5"),
        ];
        let (st_s, _, b_s) = http_req(srv.port, "GET", encoded, &rng_suf, &[]).await?;
        assert_eq!(st_s, 206);
        assert_eq!(b_s, b"fghij");

        let rng_open = [
            ("Authorization", "Bearer tok-secreto"),
            ("Range", "bytes=15-"),
        ];
        let (st_o, _, b_o) = http_req(srv.port, "GET", encoded, &rng_open, &[]).await?;
        assert_eq!(st_o, 206);
        assert_eq!(b_o, b"fghij");

        // COPY compartilha a mesma mensagem; apagar copia NAO apaga a mensagem do original.
        let cp_hdr = [
            ("Authorization", "Bearer tok-secreto"),
            ("Destination", "http://127.0.0.1/copia.txt"),
        ];
        let (st_cp, _, _) = http_req(srv.port, "COPY", encoded, &cp_hdr, &[]).await?;
        assert_eq!(st_cp, 201);
        let (st_del, _, _) = http_req(srv.port, "DELETE", "/copia.txt", &auth, &[]).await?;
        assert_eq!(st_del, 204);
        assert_eq!(mem.total_mensagens(), 1);
        let (st_orig, _, corpo) = http_req(srv.port, "GET", encoded, &auth, &[]).await?;
        assert_eq!(st_orig, 200);
        assert_eq!(corpo, dados);

        srv.encerrar().await;
        Ok(())
    }
}
