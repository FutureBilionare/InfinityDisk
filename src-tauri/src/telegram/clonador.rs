//! Publicação direta em ordem. Mantém apenas uma página de mensagens em memória.
use super::{input_peer_from_ref, traduzir_erro_tg, ChatRef, TelegramStorage};
use grammers_mtsender::InvocationError;
use grammers_tl_types as tl;
use serde::Deserialize;
use std::sync::atomic::{AtomicU8, Ordering};
use tauri::{AppHandle, Emitter};
use tokio::time::{sleep, Duration, Instant};

#[derive(Default)]
pub(crate) struct Controle {
    pub trava: tokio::sync::Mutex<()>,
    modo: AtomicU8,
}

impl Controle {
    pub fn definir(&self, acao: &str) -> Result<(), String> {
        let modo = match acao {
            "retomar" => 0,
            "pausar" => 1,
            "cancelar" => 2,
            _ => return Err("Controle inválido".into()),
        };
        self.modo.store(modo, Ordering::Release);
        Ok(())
    }
    async fn esperar(&self, ms: u64) -> Result<(), String> {
        let fim = Instant::now() + Duration::from_millis(ms);
        loop {
            match self.modo.load(Ordering::Acquire) {
                2 => return Err("Cancelado. Os envios concluídos foram mantidos.".into()),
                0 if Instant::now() >= fim => return Ok(()),
                _ => sleep(Duration::from_millis(100)).await,
            }
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Pedido {
    origem: String,
    destino: String,
    nome: String,
    topico: Option<i32>,
    lotes: [usize; 3],
    minutos: u64,
}

#[derive(Clone, Copy)]
struct Item {
    id: i32,
    album: Option<i64>,
}

fn pausa(antes: usize, depois: usize, lotes: [usize; 3], minutos: u64) -> u64 {
    lotes
        .into_iter()
        .zip([5, 30, minutos * 60])
        .filter_map(|(n, s)| (antes / n != depois / n).then_some(s))
        .max()
        .unwrap_or(0)
}

// IDs locais seguem a ordem do chat, inclusive para mensagens encaminhadas
// com datas originais diferentes e páginas de histórico sobrepostas.
fn ordenar(fila: &mut Vec<Item>) {
    fila.sort_unstable_by_key(|m| m.id);
    fila.dedup_by_key(|m| m.id);
}

fn conferir_ordem(anterior: i32, ids: &[i32]) -> Result<i32, String> {
    ids.iter().try_fold(anterior, |ultimo, &id| {
        if id > ultimo {
            Ok(id)
        } else {
            Err(
                "O Telegram devolveu IDs fora de ordem. Confira o destino antes de continuar."
                    .into(),
            )
        }
    })
}

fn espera_telegram(prazo: Option<u32>) -> (u64, u64) {
    let segundos = u64::from(prazo.unwrap_or(60).max(1));
    (segundos, segundos + 5)
}

fn tamanho(fila: &[Item]) -> usize {
    match fila[0].album {
        None => 1,
        Some(id) => fila.iter().take_while(|m| m.album == Some(id)).count(),
    }
}

type Conteudo = tl::types::InputSingleMedia;

fn preparar(msg: &grammers_client::message::Message, random_id: i64) -> Result<Conteudo, String> {
    use tl::enums::{InputMedia as I, MessageMedia as M};
    let tl::enums::Message::Message(raw) = &msg.raw else {
        return Err("Mensagem de serviço.".into());
    };
    if raw.noforwards {
        return Err("Conteúdo protegido pelo Telegram.".into());
    }
    let mut media = match &raw.media {
        None | Some(M::Empty | M::WebPage(_)) if !raw.message.is_empty() => I::Empty,
        Some(M::Photo(p)) if p.ttl_seconds.is_some() => return Err("Foto temporária.".into()),
        Some(M::Document(d)) if d.ttl_seconds.is_some() => return Err("Arquivo temporário.".into()),
        Some(
            M::Photo(_) | M::Document(_) | M::Contact(_) | M::Geo(_) | M::Venue(_) | M::Poll(_),
        ) => msg
            .media()
            .and_then(|m| m.to_raw_input_media())
            .ok_or("Mídia indisponível.")?,
        _ => return Err("Tipo de mensagem sem suporte para publicação direta.".into()),
    };
    match (&raw.media, &mut media) {
        (Some(M::Photo(m)), I::Photo(p)) => p.spoiler = m.spoiler,
        (Some(M::Document(m)), I::Document(d)) => d.spoiler = m.spoiler,
        _ => (),
    }
    Ok(Conteudo {
        random_id,
        media,
        message: raw.message.clone(),
        entities: raw.entities.clone(),
    })
}

fn resposta_topico(topico: Option<i32>) -> Option<tl::enums::InputReplyTo> {
    topico.map(|id| {
        tl::types::InputReplyToMessage {
            reply_to_msg_id: id,
            top_msg_id: Some(id),
            reply_to_peer_id: None,
            quote_text: None,
            quote_entities: None,
            quote_offset: None,
            monoforum_peer_id: None,
            todo_item_id: None,
            poll_option: None,
            quote_rich: None,
        }
        .into()
    })
}

async fn publicar(
    tg: &TelegramStorage,
    peer: tl::enums::InputPeer,
    topico: Option<i32>,
    mut partes: Vec<Conteudo>,
    invert_media: bool,
    preview: bool,
) -> Result<tl::enums::Updates, InvocationError> {
    use tl::functions::messages::{SendMedia, SendMessage, SendMultiMedia};
    let reply_to = resposta_topico(topico);
    if partes.len() > 1 {
        let req = SendMultiMedia {
            peer,
            reply_to,
            multi_media: partes.into_iter().map(Into::into).collect(),
            silent: true,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media,
            allow_paid_floodskip: false,
            schedule_date: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
        };
        return tg.invocar_resiliente(&req, 60).await;
    }
    let Some(Conteudo {
        media,
        random_id,
        message,
        entities,
    }) = partes.pop()
    else {
        return Err(InvocationError::Dropped("Lote vazio"));
    };
    if matches!(media, tl::enums::InputMedia::Empty) {
        let req = SendMessage {
            peer,
            reply_to,
            message,
            entities,
            random_id,
            no_webpage: !preview,
            silent: true,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media,
            allow_paid_floodskip: false,
            reply_markup: None,
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
            rich_message: None,
        };
        tg.invocar_resiliente(&req, 60).await
    } else {
        let req = SendMedia {
            peer,
            reply_to,
            media,
            message,
            entities,
            random_id,
            silent: true,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media,
            allow_paid_floodskip: false,
            reply_markup: None,
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
        };
        tg.invocar_resiliente(&req, 60).await
    }
}

fn confirmar(resposta: tl::enums::Updates, chaves: &[i64]) -> Result<Vec<i32>, String> {
    let updates = match resposta {
        tl::enums::Updates::UpdateShortSentMessage(m) if chaves.len() == 1 => {
            return Ok(vec![m.id])
        }
        tl::enums::Updates::Updates(u) => u.updates,
        tl::enums::Updates::Combined(u) => u.updates,
        _ => Vec::new(),
    };
    chaves
        .iter()
        .map(|r| {
            updates
                .iter()
                .find_map(|u| match u {
                    tl::enums::Update::MessageId(m) if m.random_id == *r => Some(m.id),
                    _ => None,
                })
                .ok_or_else(|| {
                    "Envio sem confirmação. Confira o destino antes de repetir.".to_string()
                })
        })
        .collect()
}

type Cache = std::collections::HashMap<i32, grammers_client::message::Message>;

struct Execucao<'a> {
    tg: &'a TelegramStorage,
    controle: &'a Controle,
    app: &'a AppHandle,
}

impl Execucao<'_> {
    fn log(&self, texto: String, feitos: usize, total: usize) {
        let _ = self.app.emit("clonagem", (texto, feitos, total));
    }
    async fn ler(&self, origem: &ChatRef) -> Result<Vec<Item>, String> {
        let cliente = self.tg.client_ativo();
        let mut historico = cliente.iter_messages(self.tg.peer_ref_de(Some(origem))?);
        let mut fila = Vec::new();
        loop {
            self.controle.esperar(0).await?;
            let Some(msg) = historico
                .next()
                .await
                .map_err(|e| traduzir_erro_tg(&e.to_string()))?
            else {
                break;
            };
            if let tl::enums::Message::Message(raw) = &msg.raw {
                if raw.noforwards {
                    return Err("A origem protege o conteúdo contra encaminhamento.".into());
                }
                fila.push(Item {
                    id: msg.id(),
                    album: msg.grouped_id(),
                });
                if fila.len() % 500 == 0 {
                    self.log(format!("Lidas {} mensagens", fila.len()), 0, 0);
                }
            }
        }
        if fila.is_empty() {
            return Err("Nenhuma mensagem disponível para copiar.".into());
        }
        ordenar(&mut fila);
        Ok(fila)
    }

    async fn enviar(
        &self,
        p: &Pedido,
        origem: &ChatRef,
        destino: &ChatRef,
        fila: &[Item],
        cache: &mut Cache,
    ) -> Result<Vec<i32>, String> {
        let lote = &fila[..tamanho(fila)];
        let ids: Vec<_> = lote.iter().map(|m| m.id).collect();
        let chaves: Vec<i64> = lote.iter().map(|_| rand::random()).collect();
        let mut renovou = false;
        loop {
            self.controle.esperar(0).await?;
            if ids.iter().any(|id| !cache.contains_key(id)) {
                let pagina: Vec<_> = fila.iter().take(50).map(|m| m.id).collect();
                let peer = self.tg.peer_ref_de(Some(origem))?;
                let mensagens = match self
                    .tg
                    .client_ativo()
                    .get_messages_by_id(peer, &pagina)
                    .await
                {
                    Err(InvocationError::Rpc(rpc)) if rpc.code == 420 => {
                        self.aguardar(&ids, rpc.value).await?;
                        continue;
                    }
                    Err(e) => return Err(traduzir_erro_tg(&e.to_string())),
                    Ok(v) => v,
                };
                cache.clear();
                cache.extend(mensagens.into_iter().flatten().map(|m| (m.id(), m)));
            }
            let mut partes = Vec::new();
            let mut invert = false;
            let mut preview = false;
            for (item, &chave) in lote.iter().zip(&chaves) {
                let msg = cache
                    .get(&item.id)
                    .ok_or_else(|| format!("Mensagem {} desapareceu da origem.", item.id))?;
                if msg.grouped_id() != item.album {
                    return Err(format!("O álbum da mensagem {} mudou.", item.id));
                }
                if let tl::enums::Message::Message(raw) = &msg.raw {
                    invert |= raw.invert_media;
                    preview |= matches!(raw.media, Some(tl::enums::MessageMedia::WebPage(_)));
                }
                partes
                    .push(preparar(msg, chave).map_err(|e| format!("Mensagem {} · {e}", item.id))?);
            }
            self.controle.esperar(0).await?;
            match publicar(
                self.tg,
                input_peer_from_ref(destino)?,
                p.topico,
                partes,
                invert,
                preview,
            )
            .await
            {
                Err(InvocationError::Rpc(rpc))
                    if rpc.code == 420 || rpc.name.starts_with("SLOWMODE_WAIT") =>
                {
                    self.aguardar(&ids, rpc.value).await?;
                    cache.clear();
                }
                Err(InvocationError::Rpc(rpc))
                    if !renovou && rpc.name.starts_with("FILE_REFERENCE") =>
                {
                    renovou = true;
                    cache.clear();
                }
                Err(e) => {
                    return Err(format!(
                        "Origem {ids:?} · {}",
                        traduzir_erro_tg(&e.to_string())
                    ))
                }
                Ok(resposta) => return confirmar(resposta, &chaves),
            }
        }
    }

    async fn aguardar(&self, ids: &[i32], valor: Option<u32>) -> Result<(), String> {
        let (prazo, espera) = espera_telegram(valor);
        self.log(format!("FloodWait na origem {ids:?} · Telegram pediu {prazo} s. Aguardando {espera} s antes de tentar novamente."),0,0);
        self.controle.esperar(espera * 1000).await
    }

    async fn copiar(
        &self,
        p: &Pedido,
        origem: &ChatRef,
        destino: &ChatRef,
        fila: &[Item],
    ) -> Result<(), String> {
        let mut cache = Cache::new();
        let mut feitos = 0;
        let mut ultimo = 0;
        let total = fila.len();
        self.log(format!("{total} mensagens para publicar"), 0, total);
        while feitos < total {
            let lote = &fila[feitos..feitos + tamanho(&fila[feitos..])];
            let ids = self
                .enviar(p, origem, destino, &fila[feitos..], &mut cache)
                .await?;
            ultimo = conferir_ordem(ultimo, &ids)?;
            let antes = feitos;
            for (msg, id) in lote.iter().zip(ids) {
                feitos += 1;
                self.log(
                    format!("{feitos}  |  Origem {} → Destino {id}", msg.id),
                    feitos,
                    total,
                );
            }
            if feitos < total {
                let s = pausa(antes, feitos, p.lotes, p.minutos);
                if s > 0 {
                    self.log(format!("Pausa operacional de {s} s"), feitos, total);
                }
                self.controle.esperar((s * 1000).max(800)).await?;
            }
        }
        Ok(())
    }
}

pub(crate) async fn executar(
    tg: &TelegramStorage,
    controle: &Controle,
    app: &AppHandle,
    p: Pedido,
) -> Result<(), String> {
    let _guarda = controle
        .trava
        .try_lock()
        .map_err(|_| "Já existe uma clonagem em andamento.")?;
    controle.definir("retomar")?;
    if p.lotes[0] == 0
        || p.lotes[0] >= p.lotes[1]
        || p.lotes[1] >= p.lotes[2]
        || !(1..=60).contains(&p.minutos)
    {
        return Err("Use três lotes crescentes e uma pausa de 1 a 60 minutos.".into());
    }
    let exec = Execucao { tg, controle, app };
    let chats = tg.listar_conversas().await?;
    let buscar = |key: &str| {
        chats
            .iter()
            .find(|c| c.key == key)
            .ok_or("Conversa indisponível. Atualize a lista.")
    };
    let origem = &buscar(&p.origem)?.chat_ref;
    if p.origem == p.destino {
        return Err("Escolha outro destino.".into());
    }
    let novo = matches!(p.destino.as_str(), "canal" | "grupo");
    if novo && (p.nome.trim().is_empty() || p.topico.is_some()) {
        return Err("Informe o nome do novo destino.".into());
    }
    if !novo {
        let chat = buscar(&p.destino)?;
        if let Some(id) = p.topico {
            let req = tl::functions::messages::GetForumTopicsById {
                peer: input_peer_from_ref(&chat.chat_ref)?,
                topics: vec![id],
            };
            let tl::enums::messages::ForumTopics::Topics(res) = tg
                .invocar_resiliente(&req, 30)
                .await
                .map_err(|e| e.to_string())?;
            if !res
                .topics
                .iter()
                .any(|t| matches!(t,tl::enums::ForumTopic::Topic(v) if v.id==id && !v.closed))
            {
                return Err("Tópico inexistente ou fechado.".into());
            }
        }
    }
    exec.log("Lendo histórico da origem…".into(), 0, 0);
    let fila = exec.ler(origem).await?;
    controle.esperar(0).await?;
    let destino = if novo {
        let chat = tg
            .criar_destino(p.nome.trim(), "", p.destino == "grupo")
            .await?;
        exec.log(format!("Destino criado · {}", p.nome), 0, fila.len());
        chat
    } else {
        buscar(&p.destino)?.chat_ref.clone()
    };
    exec.copiar(&p, origem, &destino, &fila).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmar_envio_direto_e_album() {
        let curto = tl::enums::Updates::UpdateShortSentMessage(tl::types::UpdateShortSentMessage {
            out: true,
            id: 17,
            pts: 1,
            pts_count: 1,
            date: 0,
            media: None,
            entities: None,
            ttl_period: None,
        });
        assert_eq!(confirmar(curto, &[44]), Ok(vec![17]));
        let album = tl::enums::Updates::Updates(tl::types::Updates {
            updates: vec![
                tl::types::UpdateMessageId {
                    id: 19,
                    random_id: 46,
                }
                .into(),
                tl::types::UpdateMessageId {
                    id: 18,
                    random_id: 45,
                }
                .into(),
            ],
            users: vec![],
            chats: vec![],
            date: 0,
            seq: 0,
        });
        assert_eq!(confirmar(album.clone(), &[45, 46]), Ok(vec![18, 19]));
        assert!(confirmar(album, &[45, 47]).is_err());
    }

    #[test]
    fn flood_wait_respeita_prazo_e_margem() {
        assert_eq!(espera_telegram(Some(1733)), (1733, 1738));
        assert_eq!(espera_telegram(None), (60, 65));
        assert_eq!(espera_telegram(Some(u32::MAX)).1, u64::from(u32::MAX) + 5);
    }

    #[test]
    fn ordem_mista_com_pagina_repetida() {
        // Foto legendada, três textos, ZIP, chamada e dois vídeos.
        let mut fila: Vec<_> = [31, 30, 26, 24, 24, 22, 21, 20, 18]
            .into_iter()
            .map(|id| Item { id, album: None })
            .collect();
        ordenar(&mut fila);
        assert_eq!(
            fila.iter().map(|m| m.id).collect::<Vec<_>>(),
            [18, 20, 21, 22, 24, 26, 30, 31]
        );
        assert_eq!(conferir_ordem(8, &[10, 11]), Ok(11));
        assert!(conferir_ordem(11, &[11]).is_err());
        assert!(conferir_ordem(11, &[13, 12]).is_err());
    }

    #[test]
    fn lotes_e_albuns() {
        let lotes = [60, 300, 1200];
        assert_eq!(pausa(58, 59, lotes, 2), 0);
        assert_eq!(pausa(59, 60, lotes, 2), 5);
        assert_eq!(pausa(298, 302, lotes, 2), 30);
        assert_eq!(pausa(1199, 1200, lotes, 2), 120);
        let a = Item {
            id: 1,
            album: Some(8),
        };
        let b = Item { album: None, ..a };
        assert_eq!(tamanho(&[a, a, b]), 2);
        assert_eq!(tamanho(&[b, b]), 1);
    }
    #[tokio::test]
    async fn cancelar_durante_pausa() {
        let c = Controle::default();
        c.definir("pausar").unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), c.esperar(0))
                .await
                .is_err()
        );
        c.definir("cancelar").unwrap();
        assert!(c.esperar(120000).await.is_err());
    }
}
