//! Criptografia opcional de arquivos (AES-256-CTR) e cofre de chave-mestra (scrypt + AES-256-GCM).
//! Formato 100% compativel com `src/cifra.js` da versao Electron.

use aes::Aes256;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ctr::cipher::{KeyIvInit, StreamCipher};
use rand::RngCore;
use scrypt::{scrypt, Params as ScryptParams};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;

type Aes256Ctr128BE = ctr::Ctr128BE<Aes256>;

const TAM_CHAVE: usize = 32;
const TAM_SAL: usize = 16;
const TAM_IV_GCM: usize = 12;
const TAM_IV_CTR: usize = 16;
const TAM_TAG_GCM: usize = 16;
const MIN_SENHA_CHARS: usize = 6;
const SCRYPT_LOG_N: u8 = 15;
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;

/// Cofre serializado no campo `meta.cifra` do indice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cofre {
    pub v: u32,
    pub id: String,
    pub sal: String,
    pub iv: String,
    pub chave: String,
    pub tag: String,
    pub at: u64,
}

/// Cifrador em fluxo AES-256-CTR para envio incremental ao Telegram.
pub struct CifradorFluxo {
    iv_b64: String,
    cipher: Aes256Ctr128BE,
}

impl CifradorFluxo {
    /// IV em base64 para registrar na parte do indice (`part.cx`).
    #[must_use]
    pub fn iv_b64(&self) -> &str {
        &self.iv_b64
    }

    /// Cifra um bloco de bytes no fluxo atual (retornando novo buffer).
    #[must_use]
    pub fn cifrar(&mut self, dados: &[u8]) -> Vec<u8> {
        let mut saida = dados.to_vec();
        self.cipher.apply_keystream(&mut saida);
        saida
    }

    /// Cifra bytes no lugar (zero alocacoes extras em hot paths de upload).
    pub fn cifrar_em_lugar(&mut self, dados: &mut [u8]) {
        self.cipher.apply_keystream(dados);
    }
}

fn agora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn derivar(senha: &str, sal: &[u8]) -> Result<[u8; TAM_CHAVE], String> {
    if sal.len() != TAM_SAL {
        return Err("Sal de criptografia com tamanho invalido.".to_string());
    }
    let normalizada: String = senha.nfc().collect();
    if normalizada.is_empty() {
        return Err("Senha de criptografia vazia.".to_string());
    }
    let params = ScryptParams::new(SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P, TAM_CHAVE)
        .map_err(|e| format!("Parametros scrypt invalidos: {e}"))?;
    let mut saida = [0u8; TAM_CHAVE];
    scrypt(normalizada.as_bytes(), sal, &params, &mut saida)
        .map_err(|e| format!("Falha ao derivar chave: {e}"))?;
    Ok(saida)
}

/// Impressao digital curta da chave-mestra (16 caracteres hex), compativel com `cifra.js`.
#[must_use]
pub fn id_chave(chave: &[u8; TAM_CHAVE]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"infinitydisk-id");
    hasher.update(chave);
    let digest = hasher.finalize();
    let hex_full = hex::encode(digest);
    hex_full.chars().take(16).collect()
}

/// Cria uma nova chave-mestra aleatoria e devolve `(chave, cofre)`.
///
/// # Errors
/// Retorna erro se a senha tiver menos de 6 caracteres ou se a derivacao falhar.
pub fn criar_cofre(senha: &str) -> Result<([u8; TAM_CHAVE], Cofre), String> {
    let mut chave = [0u8; TAM_CHAVE];
    rand::rngs::OsRng.fill_bytes(&mut chave);
    let cofre = embrulhar(&chave, senha)?;
    Ok((chave, cofre))
}

/// Embrulha uma chave-mestra existente com uma senha (scrypt + AES-256-GCM).
///
/// # Errors
/// Retorna erro se a senha tiver menos de 6 caracteres ou se o cifrador falhar.
pub fn embrulhar(chave: &[u8; TAM_CHAVE], senha: &str) -> Result<Cofre, String> {
    if senha.chars().count() < MIN_SENHA_CHARS {
        return Err("A senha precisa ter pelo menos 6 caracteres.".to_string());
    }
    let mut sal = [0u8; TAM_SAL];
    let mut iv = [0u8; TAM_IV_GCM];
    rand::rngs::OsRng.fill_bytes(&mut sal);
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let derivada = derivar(senha, &sal)?;
    let cipher = Aes256Gcm::new_from_slice(&derivada)
        .map_err(|e| format!("Falha ao iniciar AES-256-GCM: {e}"))?;
    let mut cifrado = cipher
        .encrypt(Nonce::from_slice(&iv), chave.as_slice())
        .map_err(|e| format!("Falha ao cifrar chave-mestra: {e}"))?;
    if cifrado.len() < TAM_TAG_GCM {
        return Err("Saida GCM incompleta.".to_string());
    }
    let tag = cifrado.split_off(cifrado.len() - TAM_TAG_GCM);
    Ok(Cofre {
        v: 1,
        id: id_chave(chave),
        sal: B64.encode(sal),
        iv: B64.encode(iv),
        chave: B64.encode(cifrado),
        tag: B64.encode(tag),
        at: agora_ms(),
    })
}

/// Abre o cofre com a senha e devolve a chave-mestra de 32 bytes.
///
/// # Errors
/// Retorna erro quando a senha esta incorreta ou o cofre esta corrompido.
pub fn abrir_cofre(cofre: &Cofre, senha: &str) -> Result<[u8; TAM_CHAVE], String> {
    let sal = B64
        .decode(&cofre.sal)
        .map_err(|_| "Senha de criptografia incorreta.".to_string())?;
    let iv = B64
        .decode(&cofre.iv)
        .map_err(|_| "Senha de criptografia incorreta.".to_string())?;
    let mut corpo = B64
        .decode(&cofre.chave)
        .map_err(|_| "Senha de criptografia incorreta.".to_string())?;
    let tag = B64
        .decode(&cofre.tag)
        .map_err(|_| "Senha de criptografia incorreta.".to_string())?;
    if iv.len() != TAM_IV_GCM || tag.len() != TAM_TAG_GCM {
        return Err("Senha de criptografia incorreta.".to_string());
    }
    corpo.extend_from_slice(&tag);
    let derivada =
        derivar(senha, &sal).map_err(|_| "Senha de criptografia incorreta.".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(&derivada)
        .map_err(|_| "Senha de criptografia incorreta.".to_string())?;
    let aberta = cipher
        .decrypt(Nonce::from_slice(&iv), corpo.as_slice())
        .map_err(|_| "Senha de criptografia incorreta.".to_string())?;
    if aberta.len() != TAM_CHAVE {
        return Err("Chave-mestra com tamanho invalido.".to_string());
    }
    let mut chave = [0u8; TAM_CHAVE];
    chave.copy_from_slice(&aberta);
    Ok(chave)
}

/// Calcula o valor do contador de 128 bits no deslocamento `offset` em bytes.
fn contador(iv: &[u8; TAM_IV_CTR], offset: u64) -> [u8; TAM_IV_CTR] {
    let base = u128::from_be_bytes(*iv);
    let blocos = u128::from(offset / 16);
    base.wrapping_add(blocos).to_be_bytes()
}

/// Cifra ou decifra (operacao simetrica em CTR) um trecho no lugar, sem alocar outro `Vec`.
///
/// # Errors
/// Retorna erro se o IV base64 nao decodificar para exatamente 16 bytes.
pub fn aplicar_ctr_em_lugar(
    chave: &[u8; TAM_CHAVE],
    iv_b64: &str,
    offset: u64,
    dados: &mut [u8],
) -> Result<(), String> {
    let iv_vec = B64
        .decode(iv_b64)
        .map_err(|e| format!("IV de criptografia invalido: {e}"))?;
    if iv_vec.len() != TAM_IV_CTR {
        return Err("IV de criptografia deve ter 16 bytes.".to_string());
    }
    let mut iv = [0u8; TAM_IV_CTR];
    iv.copy_from_slice(&iv_vec);
    let ctr_iv = contador(&iv, offset);
    let mut cipher = Aes256Ctr128BE::new(chave.into(), &ctr_iv.into());
    let pular = usize::try_from(offset % 16).unwrap_or(0);
    if pular > 0 {
        let mut descarte = [0u8; 16];
        cipher.apply_keystream(&mut descarte[..pular]);
    }
    cipher.apply_keystream(dados);
    Ok(())
}

/// Cifra ou decifra (operacao simetrica em CTR) um trecho que inicia em `offset`.
///
/// # Errors
/// Retorna erro se o IV base64 nao decodificar para exatamente 16 bytes.
pub fn aplicar_ctr(
    chave: &[u8; TAM_CHAVE],
    iv_b64: &str,
    offset: u64,
    dados: &[u8],
) -> Result<Vec<u8>, String> {
    let mut saida = dados.to_vec();
    aplicar_ctr_em_lugar(chave, iv_b64, offset, &mut saida)?;
    Ok(saida)
}

/// Cria um cifrador em fluxo AES-256-CTR com IV aleatorio de 16 bytes.
#[must_use]
pub fn novo_cifrador(chave: &[u8; TAM_CHAVE]) -> CifradorFluxo {
    let mut iv = [0u8; TAM_IV_CTR];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let cipher = Aes256Ctr128BE::new(chave.into(), &iv.into());
    CifradorFluxo {
        iv_b64: B64.encode(iv),
        cipher,
    }
}

/// Decodifica uma chave-mestra de 32 bytes em base64.
///
/// # Errors
/// Retorna erro se nao decodificar para 32 bytes.
pub fn decodificar_chave(chave_b64: &str) -> Result<[u8; TAM_CHAVE], String> {
    let bytes = B64
        .decode(chave_b64)
        .map_err(|e| format!("Chave base64 invalida: {e}"))?;
    if bytes.len() != TAM_CHAVE {
        return Err("Chave deve ter 32 bytes.".to_string());
    }
    let mut out = [0u8; TAM_CHAVE];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Codifica uma chave-mestra de 32 bytes em base64.
#[must_use]
pub fn codificar_chave(chave: &[u8; TAM_CHAVE]) -> String {
    B64.encode(chave)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chave_vetor() -> Result<[u8; 32], String> {
        let bytes = hex::decode("00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff")
            .map_err(|e| e.to_string())?;
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        Ok(out)
    }

    #[test]
    fn compatibilidade_vetores_node_cifra_js() -> Result<(), String> {
        let chave = chave_vetor()?;
        assert_eq!(id_chave(&chave), "450bcad03eff7715");

        let iv_b64 = "AQIDBAUGBwgJCgsMDQ4PEA==";
        let claro =
            b"InfinityDisk Rust+Tauri v2 teste de cifra AES-256-CTR com acentua\xc3\xa7\xc3\xa3o!";
        let esperado_hex = "0cee7d9348bb6a753751da24175e6ae35a7840938d96e0090168b09f3bee218d69ed7e11de15db5d186ca5992aad47a4cc3c5a872fcac8c4ce8563438de8ad6ac6e11ffb661eb4";
        let cifrado = aplicar_ctr(&chave, iv_b64, 0, claro)?;
        assert_eq!(hex::encode(&cifrado), esperado_hex);

        let fatia = aplicar_ctr(&chave, iv_b64, 19, &claro[19..45])?;
        assert_eq!(
            hex::encode(&fatia),
            "938d96e0090168b09f3bee218d69ed7e11de15db5d186ca5992a"
        );
        let decifrado = aplicar_ctr(&chave, iv_b64, 19, &fatia)?;
        assert_eq!(decifrado, &claro[19..45]);

        let cofre_node = Cofre {
            v: 1,
            id: "450bcad03eff7715".to_string(),
            sal: "s7y9xsCkgrQCleVcP4opMA==".to_string(),
            iv: "SCq73txknoRH1uil".to_string(),
            chave: "2McwlYmycUPmMxKhZA4IggYONtcBuo/52mOw7QpVQDY=".to_string(),
            tag: "826O0HRt7PO3x9JMKx/aNQ==".to_string(),
            at: 1_798_230_383_110,
        };
        // Testa NFD decomposto ("e" + combining acute) contra cofre gerado com NFC no Node.
        let aberta = abrir_cofre(&cofre_node, "se\u{0301}nha-segura-123")?;
        assert_eq!(aberta, chave);
        Ok(())
    }

    #[test]
    fn criar_abrir_trocar_e_rejeitar_senha_invalida() -> Result<(), String> {
        assert!(criar_cofre("12345").is_err());
        assert!(criar_cofre("").is_err());

        let (chave, cofre) = criar_cofre("senha-super-secreta")?;
        assert_eq!(cofre.v, 1);
        assert_eq!(cofre.id, id_chave(&chave));
        assert_eq!(abrir_cofre(&cofre, "senha-super-secreta")?, chave);
        assert!(abrir_cofre(&cofre, "senha-errada").is_err());

        let cofre2 = embrulhar(&chave, "nova-senha-forte")?;
        assert_eq!(cofre2.id, cofre.id);
        assert_eq!(abrir_cofre(&cofre2, "nova-senha-forte")?, chave);
        assert!(abrir_cofre(&cofre2, "senha-super-secreta").is_err());
        Ok(())
    }

    #[test]
    fn fluxo_ctr_e_offset_acima_de_4gb() -> Result<(), String> {
        let chave = chave_vetor()?;
        let mut fluxo = novo_cifrador(&chave);
        let p1 = fluxo.cifrar(b"primeira-parte-");
        let p2 = fluxo.cifrar(b"segunda-parte-1234567890");
        let mut junto = Vec::new();
        junto.extend_from_slice(&p1);
        junto.extend_from_slice(&p2);
        let dec = aplicar_ctr(&chave, fluxo.iv_b64(), 15, &junto[15..])?;
        assert_eq!(dec, b"segunda-parte-1234567890");

        let offset_grande = 5_000_000_007_u64;
        let payload = b"dados alem de 4 GiB";
        let enc = aplicar_ctr(&chave, fluxo.iv_b64(), offset_grande, payload)?;
        let dec_grande = aplicar_ctr(&chave, fluxo.iv_b64(), offset_grande, &enc)?;
        assert_eq!(dec_grande, payload);
        Ok(())
    }

    #[test]
    fn rejeita_iv_ou_cofre_envenenado() -> Result<(), String> {
        let chave = chave_vetor()?;
        assert!(aplicar_ctr(&chave, "nao-base64!!!", 0, b"abc").is_err());
        assert!(aplicar_ctr(&chave, &B64.encode([0u8; 8]), 0, b"abc").is_err());
        let cofre_corrompido = Cofre {
            v: 1,
            id: String::new(),
            sal: "invalido".to_string(),
            iv: String::new(),
            chave: String::new(),
            tag: String::new(),
            at: 0,
        };
        assert!(abrir_cofre(&cofre_corrompido, "qualquer-senha").is_err());
        Ok(())
    }
}
