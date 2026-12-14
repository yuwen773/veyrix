use super::*;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCryptCloseAlgorithmProvider, BCryptDestroyKey,
    BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptOpenAlgorithmProvider,
    BCryptSignHash,
};

const MANIFEST_DOMAIN: &[u8] = b"veyrix-plugin/manifest/v1\0";
const CATALOG_DOMAIN: &[u8] = b"veyrix-plugin/catalog/v1\0";
const KEY_ID: &str = "signature-test-key";

struct TestSigner {
    algorithm: *mut c_void,
    key: *mut c_void,
    key_id: String,
    coordinates: [u8; 64],
}

impl TestSigner {
    fn new(key_id: &str) -> Self {
        let mut algorithm = null_mut();
        let mut key = null_mut();
        unsafe {
            status(
                BCryptOpenAlgorithmProvider(
                    &mut algorithm,
                    BCRYPT_ECDSA_P256_ALGORITHM,
                    null(),
                    0 as BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
                ),
                "open algorithm",
            );
            status(
                BCryptGenerateKeyPair(algorithm, &mut key, 256, 0),
                "generate key",
            );
            status(BCryptFinalizeKeyPair(key, 0), "finalize key");
        }

        let mut size = 0;
        unsafe {
            status(
                BCryptExportKey(
                    key,
                    null_mut(),
                    BCRYPT_ECCPUBLIC_BLOB,
                    null_mut(),
                    0,
                    &mut size,
                    0,
                ),
                "size public key",
            );
        }
        let mut public = vec![0u8; size as usize];
        unsafe {
            status(
                BCryptExportKey(
                    key,
                    null_mut(),
                    BCRYPT_ECCPUBLIC_BLOB,
                    public.as_mut_ptr(),
                    public.len() as u32,
                    &mut size,
                    0,
                ),
                "export public key",
            );
        }
        assert_eq!(public.len(), 72);
        assert_eq!(
            u32::from_le_bytes(public[..4].try_into().unwrap()),
            BCRYPT_ECDSA_PUBLIC_P256_MAGIC
        );
        assert_eq!(u32::from_le_bytes(public[4..8].try_into().unwrap()), 32);
        let mut coordinates = [0u8; 64];
        coordinates.copy_from_slice(&public[8..]);
        Self {
            algorithm,
            key,
            key_id: key_id.into(),
            coordinates,
        }
    }

    fn trust_key(&self) -> TrustKey<'_> {
        TrustKey {
            id: &self.key_id,
            coordinates: self.coordinates,
        }
    }

    fn envelope(&self, payload: &[u8], domain: &[u8]) -> Vec<u8> {
        self.envelope_with_payload_text(STANDARD.encode(payload), domain)
    }

    fn envelope_with_payload_text(&self, payload: String, domain: &[u8]) -> Vec<u8> {
        let mut hash = Sha256::new();
        hash.update(domain);
        hash.update(self.key_id.as_bytes());
        hash.update([0]);
        hash.update(payload.as_bytes());
        let digest: [u8; 32] = hash.finalize().into();

        let mut size = 0;
        unsafe {
            status(
                BCryptSignHash(
                    self.key,
                    null(),
                    digest.as_ptr(),
                    digest.len() as u32,
                    null_mut(),
                    0,
                    &mut size,
                    0,
                ),
                "size signature",
            );
        }
        let mut signature = vec![0u8; size as usize];
        unsafe {
            status(
                BCryptSignHash(
                    self.key,
                    null(),
                    digest.as_ptr(),
                    digest.len() as u32,
                    signature.as_mut_ptr(),
                    signature.len() as u32,
                    &mut size,
                    0,
                ),
                "sign document",
            );
        }
        serde_json::to_vec(&serde_json::json!({
            "key_id": self.key_id,
            "payload": payload,
            "signature": hex(&signature),
        }))
        .unwrap()
    }
}

impl Drop for TestSigner {
    fn drop(&mut self) {
        unsafe {
            if !self.key.is_null() {
                BCryptDestroyKey(self.key);
            }
            if !self.algorithm.is_null() {
                BCryptCloseAlgorithmProvider(self.algorithm, 0);
            }
        }
    }
}

fn status(value: i32, operation: &str) {
    assert!(value >= 0, "{operation} failed with NTSTATUS {value:#x}");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn valid_signed_document_round_trips_the_exact_payload() {
    let signer = TestSigner::new(KEY_ID);
    let signed = signer.envelope(br#"{"value":"payload"}"#, CATALOG_DOMAIN);

    let verified = verify_signed_document(&signed, CATALOG_DOMAIN, &[signer.trust_key()]).unwrap();

    assert_eq!(verified.key_id, KEY_ID);
    assert_eq!(verified.payload_bytes().unwrap(), br#"{"value":"payload"}"#);
}

#[test]
fn unknown_key_is_rejected_before_signature_verification() {
    let signer = TestSigner::new(KEY_ID);
    let signed = signer.envelope(b"payload", CATALOG_DOMAIN);
    let other = TestSigner::new("other-key");

    assert_eq!(
        verify_signed_document(&signed, CATALOG_DOMAIN, &[other.trust_key()]).unwrap_err(),
        SignatureError::UnknownKey
    );
}

#[test]
fn payload_tampering_is_rejected() {
    let signer = TestSigner::new(KEY_ID);
    let signed = signer.envelope(b"original", CATALOG_DOMAIN);
    let mut envelope: serde_json::Value = serde_json::from_slice(&signed).unwrap();
    envelope["payload"] = STANDARD.encode(b"tampered").into();
    let tampered = serde_json::to_vec(&envelope).unwrap();

    assert_eq!(
        verify_signed_document(&tampered, CATALOG_DOMAIN, &[signer.trust_key()]).unwrap_err(),
        SignatureError::InvalidSignature
    );
}

#[test]
fn signature_tampering_is_rejected() {
    let signer = TestSigner::new(KEY_ID);
    let signed = signer.envelope(b"payload", CATALOG_DOMAIN);
    let mut envelope: serde_json::Value = serde_json::from_slice(&signed).unwrap();
    let signature = envelope["signature"].as_str().unwrap();
    let replacement = if signature.ends_with('0') { "1" } else { "0" };
    envelope["signature"] = format!("{}{replacement}", &signature[..signature.len() - 1]).into();
    let tampered = serde_json::to_vec(&envelope).unwrap();

    assert_eq!(
        verify_signed_document(&tampered, CATALOG_DOMAIN, &[signer.trust_key()]).unwrap_err(),
        SignatureError::InvalidSignature
    );
}

#[test]
fn document_domains_are_separated() {
    let signer = TestSigner::new(KEY_ID);
    let manifest = signer.envelope(b"manifest", MANIFEST_DOMAIN);
    let catalog = signer.envelope(b"catalog", CATALOG_DOMAIN);

    assert!(verify_signed_document(&manifest, CATALOG_DOMAIN, &[signer.trust_key()]).is_err());
    assert!(verify_signed_document(&catalog, MANIFEST_DOMAIN, &[signer.trust_key()]).is_err());
    assert!(verify_signed_document(&manifest, MANIFEST_DOMAIN, &[signer.trust_key()]).is_ok());
    assert!(verify_signed_document(&catalog, CATALOG_DOMAIN, &[signer.trust_key()]).is_ok());
}

#[test]
fn oversized_documents_are_rejected_before_json_parsing() {
    let bytes = vec![b' '; MAX_SIGNED_DOCUMENT_BYTES + 1];

    assert_eq!(
        verify_signed_document(&bytes, CATALOG_DOMAIN, &[]).unwrap_err(),
        SignatureError::Size
    );
}

#[test]
fn unknown_envelope_fields_malformed_hex_and_payload_are_rejected() {
    let signer = TestSigner::new(KEY_ID);
    let signed = signer.envelope(b"payload", CATALOG_DOMAIN);

    let mut unknown: serde_json::Value = serde_json::from_slice(&signed).unwrap();
    unknown["extra"] = true.into();
    assert_eq!(
        verify_signed_document(
            &serde_json::to_vec(&unknown).unwrap(),
            CATALOG_DOMAIN,
            &[signer.trust_key()]
        )
        .unwrap_err(),
        SignatureError::Encoding
    );

    let mut short_signature: serde_json::Value = serde_json::from_slice(&signed).unwrap();
    short_signature["signature"] = "00".into();
    assert_eq!(
        verify_signed_document(
            &serde_json::to_vec(&short_signature).unwrap(),
            CATALOG_DOMAIN,
            &[signer.trust_key()]
        )
        .unwrap_err(),
        SignatureError::Encoding
    );

    let invalid_payload = signer.envelope_with_payload_text("not base64".into(), CATALOG_DOMAIN);
    let envelope: serde_json::Value = serde_json::from_slice(&invalid_payload).unwrap();
    let verified = verify_signed_document(
        &serde_json::to_vec(&envelope).unwrap(),
        CATALOG_DOMAIN,
        &[signer.trust_key()],
    )
    .unwrap();
    assert_eq!(
        verified.payload_bytes().unwrap_err(),
        SignatureError::Encoding
    );
}

#[test]
fn decode_hex_requires_exact_case_insensitive_hex() {
    assert_eq!(decode_hex::<2>("00aF"), Some([0x00, 0xaf]));
    assert_eq!(decode_hex::<2>("0a"), None);
    assert_eq!(decode_hex::<2>("0gzz"), None);
    assert_eq!(decode_hex::<2>("000"), None);
}
