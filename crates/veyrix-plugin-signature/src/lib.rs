use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const MAX_SIGNED_DOCUMENT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureError {
    Size,
    Encoding,
    UnknownKey,
    Cryptography(i32),
    InvalidSignature,
}

pub struct TrustKey<'a> {
    pub id: &'a str,
    pub coordinates: [u8; 64],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    key_id: String,
    payload: String,
    signature: String,
}

#[derive(Debug)]
pub struct VerifiedSignedDocument {
    pub key_id: String,
    payload: String,
}

impl VerifiedSignedDocument {
    pub fn payload_bytes(&self) -> Result<Vec<u8>, SignatureError> {
        let bytes = STANDARD
            .decode(&self.payload)
            .map_err(|_| SignatureError::Encoding)?;
        if bytes.len() > MAX_SIGNED_DOCUMENT_BYTES {
            return Err(SignatureError::Size);
        }
        Ok(bytes)
    }
}

pub fn verify_signed_document(
    bytes: &[u8],
    domain: &[u8],
    keys: &[TrustKey<'_>],
) -> Result<VerifiedSignedDocument, SignatureError> {
    if bytes.len() > MAX_SIGNED_DOCUMENT_BYTES {
        return Err(SignatureError::Size);
    }
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| SignatureError::Encoding)?;
    let key = keys
        .iter()
        .find(|key| key.id == envelope.key_id)
        .ok_or(SignatureError::UnknownKey)?;
    let signature = decode_hex::<64>(&envelope.signature).ok_or(SignatureError::Encoding)?;
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(envelope.key_id.as_bytes());
    hash.update([0]);
    hash.update(envelope.payload.as_bytes());
    verify_p256(&key.coordinates, &hash.finalize().into(), &signature)?;
    Ok(VerifiedSignedDocument {
        key_id: envelope.key_id,
        payload: envelope.payload,
    })
}

pub fn decode_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let input = text.as_bytes();
    if input.len() != 2 * N || !input.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut bytes = [0u8; N];
    let (pairs, _) = input.as_chunks::<2>();
    for (value, pair) in bytes.iter_mut().zip(pairs) {
        *value = (pair[0] as char).to_digit(16)? as u8 * 16 + (pair[1] as char).to_digit(16)? as u8;
    }
    Some(bytes)
}

#[cfg(windows)]
fn verify_p256(
    coordinates: &[u8; 64],
    digest: &[u8; 32],
    signature: &[u8; 64],
) -> Result<(), SignatureError> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
        BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptImportKeyPair,
        BCryptOpenAlgorithmProvider, BCryptVerifySignature,
    };

    let mut public_key = [0u8; 72];
    public_key[..4].copy_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
    public_key[4..8].copy_from_slice(&32u32.to_le_bytes());
    public_key[8..].copy_from_slice(coordinates);

    let mut algorithm = null_mut();
    let mut key = null_mut();
    unsafe {
        let status =
            BCryptOpenAlgorithmProvider(&mut algorithm, BCRYPT_ECDSA_P256_ALGORITHM, null(), 0);
        if status < 0 {
            return Err(SignatureError::Cryptography(status));
        }
        let imported = BCryptImportKeyPair(
            algorithm,
            null_mut(),
            BCRYPT_ECCPUBLIC_BLOB,
            &mut key,
            public_key.as_ptr(),
            public_key.len() as u32,
            0,
        );
        let result = if imported < 0 {
            Err(SignatureError::Cryptography(imported))
        } else {
            let status = BCryptVerifySignature(
                key,
                null(),
                digest.as_ptr(),
                digest.len() as u32,
                signature.as_ptr(),
                signature.len() as u32,
                0,
            );
            BCryptDestroyKey(key);
            if status < 0 {
                Err(SignatureError::InvalidSignature)
            } else {
                Ok(())
            }
        };
        BCryptCloseAlgorithmProvider(algorithm, 0);
        result
    }
}

#[cfg(not(windows))]
fn verify_p256(
    _coordinates: &[u8; 64],
    _digest: &[u8; 32],
    _signature: &[u8; 64],
) -> Result<(), SignatureError> {
    Err(SignatureError::Cryptography(0))
}

#[cfg(all(test, windows))]
mod tests;
