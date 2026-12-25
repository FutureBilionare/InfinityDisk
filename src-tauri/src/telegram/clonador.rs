//! Encaminhamento nativo. Só os IDs e os metadados de agrupamento ficam em memória.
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

fn tamanho(fila: &[Item]) -> usize {
    match fila[0].album {
        None => 1,
        Some(id) => fila.iter().take_while(|m| m.album == Some(id)).count(),
    }
}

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
        req: &tl::functions::messages::ForwardMessages,
    ) -> Result<Vec<i32>, String> {
        loop {
            self.controle.esperar(0).await?;
            let resposta = match self.tg.invocar_resiliente(req, 60).await {
                Err(InvocationError::Rpc(rpc))
                    if rpc.code == 420 || rpc.name.starts_with("SLOWMODE_WAIT") =>
                {
                    let segundos = u64::from(rpc.value.unwrap_or(60).max(1));
                    self.log(format!("Telegram pediu uma pausa de {segundos} s"), 0, 0);
                    self.controle.esperar(segundos * 1000).await?;
                    continue;
                }
                Err(e) => return Err(traduzir_erro_tg(&e.to_string())),
                Ok(v) => v,
            };
            let updates = match resposta {
                tl::enums::Updates::Updates(u) => u.updates,
                tl::enums::Updates::Combined(u) => u.updates,
                _ => Vec::new(),
            };
            return req
                .random_id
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
                .collect();
        }
    }

    async fn copiar(
        &self,
        p: &Pedido,
        origem: &ChatRef,
        destino: &ChatRef,
        fila: &[Item],
    ) -> Result<(), String> {
        let mut feitos = 0;
        let mut ultimo = 0;
        let total = fila.len();
        self.log(format!("{total} mensagens para encaminhar"), 0, total);
        while feitos < total {
            let lote = &fila[feitos..feitos + tamanho(&fila[feitos..])];
            let req = tl::functions::messages::ForwardMessages {
                silent: true,
                background: false,
                with_my_score: false,
                drop_author: false,
                drop_media_captions: false,
                noforwards: false,
                allow_paid_floodskip: false,
                from_ephemeral: false,
                from_peer: input_peer_from_ref(origem)?,
                to_peer: input_peer_from_ref(destino)?,
                id: lote.iter().map(|m| m.id).collect(),
                random_id: lote.iter().map(|_| rand::random()).collect(),
                top_msg_id: p.topico,
                reply_to: None,
                schedule_date: None,
                schedule_repeat_period: None,
                send_as: None,
                quick_reply_shortcut: None,
                effect: None,
                video_timestamp: None,
                allow_paid_stars: None,
                suggested_post: None,
            };
            let ids = self.enviar(&req).await?;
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
