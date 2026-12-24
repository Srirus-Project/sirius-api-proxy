//! From an encrypted table to its checked JSON.
use crate::{
    error::MasterError,
    json_shape::validate_json,
    limits::{MAX_ENCRYPTED, MAX_JSON},
    manifest::Entry,
    rijndael::Rijndael256,
};
use flate2::read::GzDecoder;
use sirius_core::digest::digest;
use std::io::Read;

pub fn key_from_hex(value: &str) -> Result<[u8; 32], MasterError> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(MasterError::Key);
    }
    let mut key = [0; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).map_err(|_| MasterError::Key)?;
    }
    Ok(key)
}
pub struct MasterDecoder {
    cipher: Rijndael256,
    iv: [u8; 32],
}
impl MasterDecoder {
    pub fn new(key: &[u8; 32], iv: [u8; 32]) -> Self {
        Self {
            cipher: Rijndael256::new(key),
            iv,
        }
    }
    pub fn decode(&self, entry: &Entry, data: &[u8]) -> Result<Vec<u8>, MasterError> {
        if data.len() as u64 > MAX_ENCRYPTED {
            return Err(MasterError::Limit);
        }
        if data.len() as u64 != entry.size || !digest(data).eq_ignore_ascii_case(&entry.hash) {
            return Err(MasterError::Integrity);
        }
        let ciphertext = data.get(32..).ok_or(MasterError::Cipher)?;
        let plaintext = self.cipher.decrypt(ciphertext, &self.iv)?;
        let compressed = plaintext.get(32..).ok_or(MasterError::Cipher)?;
        let mut json = Vec::new();
        GzDecoder::new(compressed)
            .take(MAX_JSON + 1)
            .read_to_end(&mut json)
            .map_err(|_| MasterError::Cipher)?;
        if json.len() as u64 > MAX_JSON {
            return Err(MasterError::Limit);
        }
        // Validate without rewriting numbers or the original table schema.
        validate_json(&json).map_err(|_| MasterError::Format)?;
        Ok(json)
    }
}
