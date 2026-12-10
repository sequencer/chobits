//! Canonical JSON hashing and ML-DSA-44 envelope signing/verification for Misakas federation.

use crate::federation::types::{
    Address, AttachmentManifest, DeliveryReceipt, Envelope, SignedEnvelope,
};
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use ml_dsa::{EncodedVerifyingKey, Generate, MlDsa44, Seed, Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Write};
use zeroize::Zeroizing;

const ENVELOPE_CONTEXT: &[u8] = b"misakas/envelope/v2";
const RECEIPT_CONTEXT: &[u8] = b"misakas/receipt/v2";

/// Signed asynchronous receipt pushed from a destination site to an origin site upon deferred
/// admission (e.g. after an inbound hold is released or a queued request advances).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedReceipt {
    pub signer_site: String,
    pub receipt: DeliveryReceipt,
    pub signature_b64: String,
}

/// A site's ML-DSA-44 signing identity.
#[derive(Clone)]
pub struct SiteIdentity {
    pub site_id: String,
    signing_key: SigningKey<MlDsa44>,
}

impl SiteIdentity {
    /// Generate a fresh random ML-DSA-44 keypair for a site.
    pub fn generate(site_id: impl Into<String>) -> Self {
        Self {
            site_id: site_id.into(),
            signing_key: SigningKey::generate_from_rng(&mut rand::rng()),
        }
    }

    /// Construct from a 32-byte base64-encoded ML-DSA-44 seed.
    pub fn from_seed_b64(site_id: impl Into<String>, seed_b64: &str) -> Result<Self> {
        let bytes = Zeroizing::new(
            STANDARD
                .decode(seed_b64.trim())
                .context("Invalid base64 site signing key")?,
        );
        let seed =
            <&Seed>::try_from(bytes.as_slice()).context("ML-DSA-44 seed must be 32 bytes")?;
        Ok(Self {
            site_id: site_id.into(),
            signing_key: SigningKey::from_seed(seed),
        })
    }

    /// Load the ML-DSA seed, or atomically publish a new private seed on first startup.
    pub fn load_or_create(site_id: impl Into<String>, path: &std::path::Path) -> Result<Self> {
        let site_id = site_id.into();
        let read_seed = || std::fs::read_to_string(path).map(Zeroizing::new);
        match read_seed() {
            Ok(seed) => return Self::from_seed_b64(&site_id, &seed),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        std::fs::create_dir_all(parent)?;
        let identity = Self::generate(&site_id);
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(Zeroizing::new(identity.seed_b64()).as_bytes())?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(path) {
            Ok(_) => Ok(identity),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                Self::from_seed_b64(site_id, &read_seed()?)
            }
            Err(err) => Err(err.error.into()),
        }
    }

    pub fn seed_b64(&self) -> String {
        STANDARD.encode(self.signing_key.as_seed())
    }

    pub fn public_key_b64(&self) -> String {
        STANDARD.encode(self.signing_key.as_ref().encode())
    }

    /// Deterministic RFC 9562 UUIDv8 seeded from this site's ML-DSA-44 public key.
    pub fn site_uuid(&self) -> uuid::Uuid {
        derive_deterministic_uuid("misakas/site/v1", &self.public_key_b64(), &[])
    }

    /// Deterministic RFC 9562 UUIDv8 seeded from this site's ML-DSA-44 public key, kind, and subject.
    pub fn actor_uuid(&self, kind: &str, subject_key: &str) -> uuid::Uuid {
        derive_deterministic_uuid(
            "misakas/id/v1",
            &self.public_key_b64(),
            &[kind, subject_key],
        )
    }

    fn sign(&self, canonical: &[u8], context: &[u8]) -> Result<String> {
        let signature = self
            .signing_key
            .expanded_key()
            .sign_randomized(canonical, context, &mut rand::rngs::SysRng)
            .context("ML-DSA-44 signing failed")?;
        Ok(STANDARD.encode(signature.encode()))
    }

    /// Sign a V2 envelope over its canonical JSON serialization.
    pub fn sign_envelope(&self, envelope: Envelope) -> Result<SignedEnvelope> {
        envelope.validate()?;
        anyhow::ensure!(
            envelope.origin_site == self.site_id,
            "Cannot sign envelope for origin {} with key for {}",
            envelope.origin_site,
            self.site_id
        );
        let canonical = canonical_bytes(&envelope)?;
        let content_hash = sha256_hex(&canonical);
        Ok(SignedEnvelope {
            envelope,
            content_hash,
            signature_b64: self.sign(&canonical, ENVELOPE_CONTEXT)?,
        })
    }

    /// Sign a `DeliveryReceipt` over its canonical JSON serialization for deferred receipt push.
    pub fn sign_receipt(&self, receipt: DeliveryReceipt) -> Result<SignedReceipt> {
        anyhow::ensure!(
            receipt.local_recipient.site == self.site_id,
            "Cannot sign receipt for recipient {} with key for {}",
            receipt.local_recipient,
            self.site_id
        );
        let canonical = canonical_bytes(&receipt)?;
        Ok(SignedReceipt {
            signer_site: self.site_id.clone(),
            receipt,
            signature_b64: self.sign(&canonical, RECEIPT_CONTEXT)?,
        })
    }
}

/// Verify a signed deferred delivery receipt against the destination site's published public key.
pub fn verify_signed_receipt(signed: &SignedReceipt, public_key_b64: &str) -> Result<()> {
    anyhow::ensure!(
        signed.receipt.local_recipient.site == signed.signer_site,
        "Receipt signer {} cannot speak for recipient {}",
        signed.signer_site,
        signed.receipt.local_recipient
    );
    verify_signature(
        public_key_b64,
        &signed.signature_b64,
        &canonical_bytes(&signed.receipt)?,
        RECEIPT_CONTEXT,
    )
    .context("Receipt signature verification failed")
}

fn verify_signature(
    public_key_b64: &str,
    signature_b64: &str,
    canonical: &[u8],
    context: &[u8],
) -> Result<()> {
    let key = STANDARD
        .decode(public_key_b64.trim())
        .context("Invalid base64 public key")?;
    let encoded_key = <&EncodedVerifyingKey<MlDsa44>>::try_from(key.as_slice())
        .context("Invalid ML-DSA-44 public key length")?;
    let signature = STANDARD
        .decode(signature_b64.trim())
        .context("Invalid base64 signature")?;
    let signature = Signature::<MlDsa44>::try_from(signature.as_slice())
        .context("Invalid ML-DSA-44 signature encoding")?;
    anyhow::ensure!(
        VerifyingKey::<MlDsa44>::decode(encoded_key)
            .verify_with_context(canonical, context, &signature),
        "Invalid ML-DSA-44 signature"
    );
    Ok(())
}

/// Verify a signed envelope against the origin site's published ML-DSA-44 public key.
/// Also verifies that `origin_site` can speak for `from`, and recomputes `content_hash`.
pub fn verify_signed_envelope(signed: &SignedEnvelope, public_key_b64: &str) -> Result<String> {
    signed.envelope.validate()?;
    let canonical = canonical_bytes(&signed.envelope)?;
    let computed_hash = sha256_hex(&canonical);
    anyhow::ensure!(
        computed_hash == signed.content_hash,
        "Envelope content_hash mismatch"
    );
    verify_signature(
        public_key_b64,
        &signed.signature_b64,
        &canonical,
        ENVELOPE_CONTEXT,
    )
    .context("Origin signature verification failed")?;
    Ok(computed_hash)
}

/// Compute SHA-256 hex digest of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Derive a deterministic RFC 9562 UUIDv8 from domain, site ML-DSA-44 public key, and parts.
pub fn derive_deterministic_uuid(domain: &str, site_pubkey_b64: &str, parts: &[&str]) -> uuid::Uuid {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\0");
    hasher.update(site_pubkey_b64.trim().as_bytes());
    for part in parts {
        hasher.update(b"\0");
        hasher.update(&(part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80; // Version 8 (deterministic SHA-256)
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 9562 variant
    uuid::Uuid::from_bytes(bytes)
}

/// Deterministic canonical JSON bytes (recursively sorted object keys, no extra whitespace).
pub fn canonical_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let raw = serde_json::to_value(value)?;
    let sorted = sort_value(raw);
    Ok(serde_json::to_vec(&sorted)?)
}

/// SHA-256 hash of a serializable value's canonical JSON representation.
pub fn canonical_hash<T: Serialize>(value: &T) -> Result<String> {
    Ok(sha256_hex(&canonical_bytes(value)?))
}

/// Hash of recipient list (`to` and `cc`) for hold-release binding.
pub fn recipients_hash(to: &[Address], cc: &[Address]) -> Result<String> {
    #[derive(Serialize)]
    struct Recipients<'a> {
        to: &'a [Address],
        cc: &'a [Address],
    }
    canonical_hash(&Recipients { to, cc })
}

/// Hash of attachment manifest list for hold-release binding.
pub fn attachments_hash(attachments: &[AttachmentManifest]) -> Result<String> {
    canonical_hash(&attachments)
}

fn sort_value(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> =
                map.into_iter().map(|(k, v)| (k, sort_value(v))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut sorted = Map::with_capacity(entries.len());
            for (k, v) in entries {
                sorted.insert(k, v);
            }
            Value::Object(sorted)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(sort_value).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::types::{MessageKind, Payload};
    use chrono::Utc;

    #[test]
    fn sign_and_verify_envelope_detects_tampering() {
        let id = SiteIdentity::generate("site-a");
        let env = Envelope {
            version: crate::federation::types::ENVELOPE_VERSION,
            origin_site: "site-a".into(),
            message_id: "msg-1".into(),
            from: "planner@site-a".parse().unwrap(),
            to: vec!["review@site-b".parse().unwrap()],
            cc: vec!["alice@site-a".parse().unwrap()],
            in_reply_to: None,
            references: vec![],
            issued_at: Utc::now(),
            expires_at: None,
            kind: MessageKind::JobRequest,
            payload: Payload {
                text: "Please review".into(),
                model: None,
                harness: None,
                outcome: None,
                turn_id: None,
                request_message_id: None,
                canonical_message_id: None,
                metadata: None,
            },
            attachments: vec![],
            sponsored_by: None,
            invoked_by: None,
        };
        let mut signed = id.sign_envelope(env).unwrap();
        assert!(verify_signed_envelope(&signed, &id.public_key_b64()).is_ok());

        assert_eq!(STANDARD.decode(id.public_key_b64()).unwrap().len(), 1312);
        assert_eq!(STANDARD.decode(&signed.signature_b64).unwrap().len(), 2420);
        let mut legacy = signed.clone();
        legacy.envelope.version = 1;
        assert!(legacy.envelope.validate().is_err());
        legacy = signed.clone();
        legacy.signature_b64 = STANDARD.encode([0; 64]);
        assert!(verify_signed_envelope(&legacy, &id.public_key_b64()).is_err());
        assert!(verify_signed_envelope(&signed, &STANDARD.encode([0; 32])).is_err());

        // Wrong key fails
        let other = SiteIdentity::generate("site-a");
        assert!(verify_signed_envelope(&signed, &other.public_key_b64()).is_err());

        // Tampered text fails
        signed.envelope.payload.text = "Tampered".into();
        signed.content_hash = canonical_hash(&signed.envelope).unwrap();
        assert!(verify_signed_envelope(&signed, &id.public_key_b64()).is_err());
    }

    #[test]
    fn receipt_requires_its_own_signing_context_and_original_contents() {
        let id = SiteIdentity::generate("site-b");
        let receipt = DeliveryReceipt {
            receipt_id: uuid::Uuid::new_v4(),
            origin_site: "site-a".into(),
            message_id: "msg-1".into(),
            local_recipient: "review@site-b".parse().unwrap(),
            delivery_role: "to".into(),
            content_hash: "hash".into(),
            status: "held".into(),
            pending_request_id: None,
            bound_child_address: None,
            admitted_turn_id: None,
            hold_id: None,
            received_at: Utc::now(),
        };
        let mut signed = id.sign_receipt(receipt).unwrap();
        let public_key = id.public_key_b64();
        verify_signed_receipt(&signed, &public_key).unwrap();
        let canonical = canonical_bytes(&signed.receipt).unwrap();
        assert!(
            verify_signature(
                &public_key,
                &signed.signature_b64,
                &canonical,
                ENVELOPE_CONTEXT
            )
            .is_err()
        );
        signed.receipt.status = "admitted".into();
        assert!(verify_signed_receipt(&signed, &public_key).is_err());
    }

    #[test]
    fn persisted_identity_survives_restart_and_rejects_invalid_seed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site-ml-dsa-44.key");
        let original = SiteIdentity::load_or_create("site-a", &path).unwrap();
        let reloaded = SiteIdentity::load_or_create("site-a", &path).unwrap();
        assert_eq!(original.public_key_b64(), reloaded.public_key_b64());
        std::fs::write(&path, "invalid seed").unwrap();
        assert!(SiteIdentity::load_or_create("site-a", &path).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "invalid seed");
    }

    #[test]
    fn deterministic_uuid_v8_avoids_same_site_name_collisions() {
        let laptop_a = SiteIdentity::generate("laptop");
        let laptop_b = SiteIdentity::generate("laptop");
        assert_ne!(laptop_a.site_uuid(), laptop_b.site_uuid());
        assert_eq!(
            laptop_a.actor_uuid("human", "local-owner"),
            laptop_a.actor_uuid("human", "local-owner")
        );
        assert_ne!(
            laptop_a.actor_uuid("human", "local-owner"),
            laptop_b.actor_uuid("human", "local-owner")
        );
        assert_eq!(laptop_a.site_uuid().get_version_num(), 8);
    }
}
