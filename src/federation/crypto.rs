//! RFC 8785 (JCS) canonical JSON, §2.2/§5.2 hashes, and ML-DSA-44 signing/verification.

pub use crate::federation::types::SignedReceipt;
use crate::federation::types::{
    Address, AttachmentManifest, AttachmentUpload, CheckpointRequest, DeliveryReceipt,
    ENVELOPE_VERSION, Envelope, MessageKind, Payload, PeerControlPayload, PeerPairAckPayload,
    PeerPairRequestPayload, PeerSlotSyncPayload, SignedEnvelope, SignedPeerControl,
    SignedPeerPair, SignedPeerPairAck, SignedPeerSlotSync, WorkerRunUsage, WorkerStatusEvent,
    derive_site_uuid,
    derive_uuid_v8,
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use ml_dsa::{EncodedVerifyingKey, Generate, MlDsa44, Seed, Signature, SigningKey, VerifyingKey};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{ErrorKind, Write};
use zeroize::Zeroizing;

pub const ENVELOPE_CONTEXT: &[u8] = b"chobits/envelope/v2";
pub const RECEIPT_CONTEXT: &[u8] = b"chobits/receipt/v2";
pub const CONTROL_CONTEXT: &[u8] = b"chobits/control/v2";
pub const PAIR_CONTEXT: &[u8] = b"chobits/pair/v2";
pub const SLOT_SYNC_CONTEXT: &[u8] = b"chobits/slot-sync/v2";

/// RFC 7493 I-JSON IEEE-754 safe integer bounds `[-(2^53 - 1), 2^53 - 1]`.
pub const MAX_SAFE_INTEGER: i128 = (1i128 << 53) - 1;
pub const MIN_SAFE_INTEGER: i128 = -MAX_SAFE_INTEGER;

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

    /// Load the ML-DSA seed (`0600`), or atomically publish a new private seed on first startup.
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(parent)?;
        let identity = Self::generate(&site_id);
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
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

    /// Deterministic RFC 9562 UUIDv8 seeded from this site's ML-DSA-44 public key (`chobits/site/v1`).
    pub fn site_uuid(&self) -> uuid::Uuid {
        derive_site_uuid(&self.public_key_b64())
    }

    /// Deterministic RFC 9562 UUIDv8 seeded from this site's ML-DSA-44 public key, kind, and subject.
    pub fn actor_uuid(&self, kind: &str, subject_key: &str) -> uuid::Uuid {
        derive_uuid_v8(
            "chobits/id/v1",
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

    /// Sign a V2 envelope over its RFC 8785 canonical JSON representation.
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

    /// Sign a `DeliveryReceipt` over its RFC 8785 canonical JSON representation.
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

    /// Sign a `PeerControlPayload` (`edit` or `withdraw`) under `"chobits/control/v2"`.
    pub fn sign_peer_control(
        &self,
        control: PeerControlPayload,
        inline_attachments: Vec<AttachmentUpload>,
    ) -> Result<SignedPeerControl> {
        anyhow::ensure!(
            control.version == ENVELOPE_VERSION,
            "PeerControl version must be {ENVELOPE_VERSION}"
        );
        anyhow::ensure!(
            control.origin_site == self.site_id && control.actor.site == self.site_id,
            "Cannot sign peer control for origin {} / actor {} with key for {}",
            control.origin_site,
            control.actor,
            self.site_id
        );
        let canonical = canonical_bytes(&control)?;
        Ok(SignedPeerControl {
            control,
            signature_b64: self.sign(&canonical, CONTROL_CONTEXT)?,
            inline_attachments,
        })
    }

    /// Sign a `PeerPairRequestPayload` under `"chobits/pair/v2"`.
    pub fn sign_peer_pair(&self, payload: PeerPairRequestPayload) -> Result<SignedPeerPair> {
        anyhow::ensure!(
            payload.site_id == self.site_id,
            "Cannot sign pair request for {} with key for {}",
            payload.site_id,
            self.site_id
        );
        anyhow::ensure!(
            payload.public_key_b64 == self.public_key_b64(),
            "Pair request public_key_b64 does not match site signing key"
        );
        let canonical = canonical_bytes(&payload)?;
        Ok(SignedPeerPair {
            payload,
            signature_b64: self.sign(&canonical, PAIR_CONTEXT)?,
        })
    }

    /// Sign a `PeerPairAckPayload` under `"chobits/pair/v2"`.
    pub fn sign_peer_pair_ack(&self, payload: PeerPairAckPayload) -> Result<SignedPeerPairAck> {
        anyhow::ensure!(
            payload.site_id == self.site_id,
            "Cannot sign pair ack for {} with key for {}",
            payload.site_id,
            self.site_id
        );
        let canonical = canonical_bytes(&payload)?;
        Ok(SignedPeerPairAck {
            payload,
            signature_b64: self.sign(&canonical, PAIR_CONTEXT)?,
        })
    }

    /// Sign a `PeerSlotSyncPayload` under `"chobits/slot-sync/v2"`.
    pub fn sign_peer_slot_sync(&self, payload: PeerSlotSyncPayload) -> Result<SignedPeerSlotSync> {
        anyhow::ensure!(
            payload.version == ENVELOPE_VERSION,
            "PeerSlotSync version must be {ENVELOPE_VERSION}"
        );
        anyhow::ensure!(
            payload.origin_site == self.site_id,
            "Cannot sign slot sync for {} with key for {}",
            payload.origin_site,
            self.site_id
        );
        let canonical = canonical_bytes(&payload)?;
        Ok(SignedPeerSlotSync {
            payload,
            signature_b64: self.sign(&canonical, SLOT_SYNC_CONTEXT)?,
        })
    }
}

/// Decode and validate a base64-encoded 1312-byte FIPS 204 ML-DSA-44 public key.
pub fn decode_ml_dsa_44_public_key(public_key_b64: &str) -> Result<VerifyingKey<MlDsa44>> {
    let key = STANDARD
        .decode(public_key_b64.trim())
        .context("Invalid base64 public key")?;
    let encoded_key = <&EncodedVerifyingKey<MlDsa44>>::try_from(key.as_slice())
        .context("Invalid ML-DSA-44 public key length (expected 1312 bytes)")?;
    Ok(VerifyingKey::<MlDsa44>::decode(encoded_key))
}

fn verify_signature(
    public_key_b64: &str,
    signature_b64: &str,
    canonical: &[u8],
    context: &[u8],
) -> Result<()> {
    let vk = decode_ml_dsa_44_public_key(public_key_b64)?;
    let signature = STANDARD
        .decode(signature_b64.trim())
        .context("Invalid base64 signature")?;
    let signature = Signature::<MlDsa44>::try_from(signature.as_slice())
        .context("Invalid ML-DSA-44 signature encoding (expected 2420 bytes)")?;
    anyhow::ensure!(
        vk.verify_with_context(canonical, context, &signature),
        "Invalid ML-DSA-44 signature"
    );
    Ok(())
}

/// Verify a signed envelope against the origin site's published ML-DSA-44 public key.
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

/// Verify a signed envelope directly from its verbatim wire JSON substring (preserving RFC 3339
/// timestamps and exact numeric/key formatting for RFC 8785 verification).
pub fn verify_signed_envelope_verbatim(
    raw_envelope_json: &str,
    content_hash: &str,
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<(Envelope, String)> {
    let canonical = canonical_bytes_from_json_str(raw_envelope_json)?;
    let computed_hash = sha256_hex(&canonical);
    anyhow::ensure!(
        computed_hash == content_hash,
        "Envelope content_hash mismatch"
    );
    verify_signature(public_key_b64, signature_b64, &canonical, ENVELOPE_CONTEXT)
        .context("Origin signature verification failed")?;
    let envelope: Envelope = serde_json::from_str(raw_envelope_json)
        .context("Deserializing verified verbatim envelope")?;
    envelope.validate()?;
    Ok((envelope, computed_hash))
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

/// Verify a signed delivery receipt directly from its verbatim wire JSON substring.
pub fn verify_signed_receipt_verbatim(
    raw_receipt_json: &str,
    signer_site: &str,
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<DeliveryReceipt> {
    let canonical = canonical_bytes_from_json_str(raw_receipt_json)?;
    verify_signature(public_key_b64, signature_b64, &canonical, RECEIPT_CONTEXT)
        .context("Receipt signature verification failed")?;
    let receipt: DeliveryReceipt =
        serde_json::from_str(raw_receipt_json).context("Deserializing verified receipt")?;
    anyhow::ensure!(
        receipt.local_recipient.site == signer_site,
        "Receipt signer {} cannot speak for recipient {}",
        signer_site,
        receipt.local_recipient
    );
    Ok(receipt)
}

/// Verify a `SignedPeerControl` against the origin site's ML-DSA-44 public key (`chobits/control/v2`).
pub fn verify_signed_peer_control(
    signed: &SignedPeerControl,
    public_key_b64: &str,
) -> Result<()> {
    anyhow::ensure!(
        signed.control.version == ENVELOPE_VERSION,
        "Unsupported PeerControl version: {}",
        signed.control.version
    );
    anyhow::ensure!(
        signed.control.origin_site == signed.control.actor.site,
        "PeerControl origin_site {} does not match actor site {}",
        signed.control.origin_site,
        signed.control.actor.site
    );
    verify_signature(
        public_key_b64,
        &signed.signature_b64,
        &canonical_bytes(&signed.control)?,
        CONTROL_CONTEXT,
    )
    .context("PeerControl signature verification failed")
}

/// Verify a `SignedPeerControl` directly from its verbatim wire JSON substring.
pub fn verify_signed_peer_control_verbatim(
    raw_control_json: &str,
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<PeerControlPayload> {
    let canonical = canonical_bytes_from_json_str(raw_control_json)?;
    verify_signature(public_key_b64, signature_b64, &canonical, CONTROL_CONTEXT)
        .context("PeerControl signature verification failed")?;
    let control: PeerControlPayload =
        serde_json::from_str(raw_control_json).context("Deserializing verified PeerControl")?;
    anyhow::ensure!(
        control.version == ENVELOPE_VERSION,
        "Unsupported PeerControl version: {}",
        control.version
    );
    anyhow::ensure!(
        control.origin_site == control.actor.site,
        "PeerControl origin_site {} does not match actor site {}",
        control.origin_site,
        control.actor.site
    );
    Ok(control)
}

/// Verify a `SignedPeerPair` proof-of-possession signature and deterministic `site_uuid` (§3.1).
pub fn verify_signed_peer_pair(signed: &SignedPeerPair) -> Result<()> {
    let _ = decode_ml_dsa_44_public_key(&signed.payload.public_key_b64)?;
    let expected_uuid = derive_site_uuid(&signed.payload.public_key_b64);
    anyhow::ensure!(
        signed.payload.site_uuid == expected_uuid,
        "PeerPair site_uuid {} does not match public key derivation {}",
        signed.payload.site_uuid,
        expected_uuid
    );
    verify_signature(
        &signed.payload.public_key_b64,
        &signed.signature_b64,
        &canonical_bytes(&signed.payload)?,
        PAIR_CONTEXT,
    )
    .context("PeerPair PoP signature verification failed")
}

/// Verify a `SignedPeerPair` directly from its verbatim wire JSON substring.
pub fn verify_signed_peer_pair_verbatim(
    raw_payload_json: &str,
    signature_b64: &str,
) -> Result<PeerPairRequestPayload> {
    let canonical = canonical_bytes_from_json_str(raw_payload_json)?;
    let payload: PeerPairRequestPayload = serde_json::from_str(raw_payload_json)
        .context("Deserializing PeerPairRequestPayload")?;
    let _ = decode_ml_dsa_44_public_key(&payload.public_key_b64)?;
    let expected_uuid = derive_site_uuid(&payload.public_key_b64);
    anyhow::ensure!(
        payload.site_uuid == expected_uuid,
        "PeerPair site_uuid {} does not match public key derivation {}",
        payload.site_uuid,
        expected_uuid
    );
    verify_signature(&payload.public_key_b64, signature_b64, &canonical, PAIR_CONTEXT)
        .context("PeerPair PoP signature verification failed")?;
    Ok(payload)
}

/// Verify a `SignedPeerPairAck` against the responder peer's ML-DSA-44 public key (`chobits/pair/v2`).
pub fn verify_signed_peer_pair_ack(
    signed: &SignedPeerPairAck,
    public_key_b64: &str,
) -> Result<()> {
    let expected_uuid = derive_site_uuid(&signed.payload.public_key_b64);
    anyhow::ensure!(
        signed.payload.site_uuid == expected_uuid,
        "PeerPairAck site_uuid {} does not match public key derivation {}",
        signed.payload.site_uuid,
        expected_uuid
    );
    verify_signature(
        public_key_b64,
        &signed.signature_b64,
        &canonical_bytes(&signed.payload)?,
        PAIR_CONTEXT,
    )
    .context("PeerPairAck signature verification failed")
}

/// Verify a `SignedPeerPairAck` directly from its verbatim wire JSON substring.
pub fn verify_signed_peer_pair_ack_verbatim(
    raw_payload_json: &str,
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<PeerPairAckPayload> {
    let canonical = canonical_bytes_from_json_str(raw_payload_json)?;
    verify_signature(public_key_b64, signature_b64, &canonical, PAIR_CONTEXT)
        .context("PeerPairAck signature verification failed")?;
    let payload: PeerPairAckPayload =
        serde_json::from_str(raw_payload_json).context("Deserializing PeerPairAckPayload")?;
    let expected_uuid = derive_site_uuid(&payload.public_key_b64);
    anyhow::ensure!(
        payload.site_uuid == expected_uuid,
        "PeerPairAck site_uuid {} does not match public key derivation {}",
        payload.site_uuid,
        expected_uuid
    );
    Ok(payload)
}

/// Verify a `SignedPeerSlotSync` against the origin site's ML-DSA-44 public key (`chobits/slot-sync/v2`).
pub fn verify_signed_peer_slot_sync(
    signed: &SignedPeerSlotSync,
    public_key_b64: &str,
) -> Result<()> {
    anyhow::ensure!(
        signed.payload.version == ENVELOPE_VERSION,
        "Unsupported PeerSlotSync version: {}",
        signed.payload.version
    );
    verify_signature(
        public_key_b64,
        &signed.signature_b64,
        &canonical_bytes(&signed.payload)?,
        SLOT_SYNC_CONTEXT,
    )
    .context("PeerSlotSync signature verification failed")
}

/// Verify a `SignedPeerSlotSync` directly from its verbatim wire JSON substring.
pub fn verify_signed_peer_slot_sync_verbatim(
    raw_payload_json: &str,
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<PeerSlotSyncPayload> {
    let canonical = canonical_bytes_from_json_str(raw_payload_json)?;
    verify_signature(public_key_b64, signature_b64, &canonical, SLOT_SYNC_CONTEXT)
        .context("PeerSlotSync signature verification failed")?;
    let payload: PeerSlotSyncPayload =
        serde_json::from_str(raw_payload_json).context("Deserializing PeerSlotSyncPayload")?;
    anyhow::ensure!(
        payload.version == ENVELOPE_VERSION,
        "Unsupported PeerSlotSync version: {}",
        payload.version
    );
    Ok(payload)
}

/// Compute lowercase 64-char hex SHA-256 digest of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Derive a deterministic RFC 9562 UUIDv8 from domain, site ML-DSA-44 public key, and parts.
pub fn derive_deterministic_uuid(domain: &str, site_pubkey_b64: &str, parts: &[&str]) -> uuid::Uuid {
    derive_uuid_v8(domain, site_pubkey_b64, parts)
}

// ---------------------------------------------------------------------------
// Strict RFC 8785 (JCS) JSON parser & canonicalizer
// ---------------------------------------------------------------------------

enum JcsValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<JcsValue>),
    Object(Vec<(String, JcsValue)>),
}

struct JsonScanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JcsValue> {
        if depth > 256 {
            bail!("JSON nesting depth exceeds 256");
        }
        self.skip_ws();
        match self.peek() {
            Some(b'n') => {
                if self.src[self.pos..].starts_with("null") {
                    self.pos += 4;
                    Ok(JcsValue::Null)
                } else {
                    bail!("Invalid JSON token at byte {}", self.pos)
                }
            }
            Some(b't') => {
                if self.src[self.pos..].starts_with("true") {
                    self.pos += 4;
                    Ok(JcsValue::Bool(true))
                } else {
                    bail!("Invalid JSON token at byte {}", self.pos)
                }
            }
            Some(b'f') => {
                if self.src[self.pos..].starts_with("false") {
                    self.pos += 5;
                    Ok(JcsValue::Bool(false))
                } else {
                    bail!("Invalid JSON token at byte {}", self.pos)
                }
            }
            Some(b'"') => Ok(JcsValue::Str(self.parse_string()?)),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(b) => bail!("Unexpected JSON byte '{}' at offset {}", b as char, self.pos),
            None => bail!("Unexpected end of JSON input"),
        }
    }

    fn parse_string(&mut self) -> Result<String> {
        debug_assert_eq!(self.peek(), Some(b'"'));
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                bail!("Unterminated JSON string");
            };
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                bail!("Unescaped control character U+{:04X} in JSON string", b);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    bail!("Unterminated escape in JSON string");
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // Must be immediately followed by \uDC00..\uDFFF low surrogate
                            if self.bytes.get(self.pos) != Some(&b'\\')
                                || self.bytes.get(self.pos + 1) != Some(&b'u')
                            {
                                bail!("Lone high UTF-16 surrogate \\u{code:04x}");
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                bail!("Invalid UTF-16 surrogate pair \\u{code:04x}\\u{low:04x}");
                            }
                            let cp = 0x10000
                                + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            let ch = char::from_u32(cp)
                                .context("Invalid Unicode scalar from surrogate pair")?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            bail!("Lone low UTF-16 surrogate \\u{code:04x}");
                        } else {
                            let ch = char::from_u32(code as u32)
                                .context("Invalid Unicode scalar")?;
                            out.push(ch);
                        }
                    }
                    other => bail!("Invalid JSON escape '\\{}'", other as char),
                }
            } else {
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .context("Invalid UTF-8 in JSON string")?;
                self.pos += ch.len_utf8();
                out.push(ch);
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16> {
        if self.pos + 4 > self.bytes.len() {
            bail!("Incomplete \\uXXXX escape in JSON string");
        }
        let hex_str = &self.src[self.pos..self.pos + 4];
        if !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("Invalid hex digits in \\u escape: {hex_str}");
        }
        self.pos += 4;
        u16::from_str_radix(hex_str, 16).context("Invalid \\uXXXX escape")
    }

    fn parse_number(&mut self) -> Result<JcsValue> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    bail!("Leading zero in JSON number at offset {start}");
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => bail!("Invalid JSON number at offset {start}"),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                bail!("Expected digits after decimal point in JSON number");
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                bail!("Expected exponent digits in JSON number");
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let token = &self.src[start..self.pos];
        if is_float {
            let f: f64 = token
                .parse()
                .with_context(|| format!("Invalid JSON float '{token}'"))?;
            if !f.is_finite() {
                bail!("Non-finite JSON float '{token}'");
            }
            Ok(JcsValue::Float(f))
        } else {
            let i: i128 = token
                .parse()
                .with_context(|| format!("JSON integer out of range '{token}'"))?;
            if !(MIN_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&i) {
                bail!(
                    "JSON integer {token} outside RFC 7493 safe integer bounds [{MIN_SAFE_INTEGER}, {MAX_SAFE_INTEGER}]"
                );
            }
            Ok(JcsValue::Int(i as i64))
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JcsValue> {
        debug_assert_eq!(self.peek(), Some(b'['));
        self.pos += 1;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JcsValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JcsValue::Array(items));
                }
                _ => bail!("Expected ',' or ']' in JSON array at offset {}", self.pos),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JcsValue> {
        debug_assert_eq!(self.peek(), Some(b'{'));
        self.pos += 1;
        self.skip_ws();
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JcsValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                bail!("Expected string key in JSON object at offset {}", self.pos);
            }
            let key = self.parse_string()?;
            if !seen.insert(key.clone()) {
                bail!("Duplicate JSON object key '{key}'");
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                bail!("Expected ':' after key in JSON object at offset {}", self.pos);
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JcsValue::Object(entries));
                }
                _ => bail!("Expected ',' or '}}' in JSON object at offset {}", self.pos),
            }
        }
    }

    /// Parse a top-level JSON object and extract the verbatim raw JSON slice of `target_key`.
    fn extract_top_level_member_slice(&mut self, target_key: &str) -> Result<Option<(usize, usize)>> {
        self.skip_ws();
        if self.peek() != Some(b'{') {
            bail!("Expected top-level JSON object");
        }
        self.pos += 1;
        self.skip_ws();
        let mut seen = HashSet::new();
        let mut found: Option<(usize, usize)> = None;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.skip_ws();
            if self.pos != self.bytes.len() {
                bail!("Trailing bytes after JSON object");
            }
            return Ok(None);
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                bail!("Expected string key in JSON object at offset {}", self.pos);
            }
            let key = self.parse_string()?;
            if !seen.insert(key.clone()) {
                bail!("Duplicate JSON object key '{key}'");
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                bail!("Expected ':' after key in JSON object at offset {}", self.pos);
            }
            self.pos += 1;
            self.skip_ws();
            let val_start = self.pos;
            let _ = self.parse_value(1)?;
            let val_end = self.pos;
            if key == target_key {
                found = Some((val_start, val_end));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => bail!("Expected ',' or '}}' in JSON object at offset {}", self.pos),
            }
        }
        self.skip_ws();
        if self.pos != self.bytes.len() {
            bail!("Trailing bytes after JSON object");
        }
        Ok(found)
    }
}

fn write_jcs_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Format a finite IEEE-754 `f64` using ECMAScript `Number.prototype.toString()` (RFC 8785 §3.2.2.3).
fn write_jcs_f64(f: f64, out: &mut String) {
    if f == 0.0 {
        out.push('0');
        return;
    }
    let abs_f = if f < 0.0 {
        out.push('-');
        -f
    } else {
        f
    };

    // `serde_json` uses `ryu` which produces shortest round-trip IEEE-754 decimal digits.
    let ryu_str = serde_json::to_string(&abs_f).expect("finite f64 serializes via ryu");

    let (digits, n): (String, i32) = if let Some((mantissa, exp_str)) = ryu_str.split_once(['e', 'E']) {
        let exp: i32 = exp_str.parse().expect("valid ryu exponent");
        let clean: String = mantissa.chars().filter(|&c| c != '.').collect();
        let trimmed = clean.trim_end_matches('0').to_owned();
        (trimmed, exp + 1)
    } else if let Some((int_part, frac_part)) = ryu_str.split_once('.') {
        if int_part != "0" {
            let n = int_part.len() as i32;
            let mut combined = String::with_capacity(int_part.len() + frac_part.len());
            combined.push_str(int_part);
            combined.push_str(frac_part);
            let trimmed = combined.trim_end_matches('0').to_owned();
            (trimmed, n)
        } else {
            let leading_zeros = frac_part.bytes().take_while(|&b| b == b'0').count();
            let trimmed = frac_part[leading_zeros..].trim_end_matches('0').to_owned();
            (trimmed, -(leading_zeros as i32))
        }
    } else {
        let n = ryu_str.len() as i32;
        (ryu_str.trim_end_matches('0').to_owned(), n)
    };

    let k = digits.len() as i32;
    if k <= n && n <= 21 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n < k {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        if k == 1 {
            out.push_str(&digits);
        } else {
            out.push_str(&digits[..1]);
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        let e = n - 1;
        if e > 0 {
            out.push('+');
        }
        out.push_str(&e.to_string());
    }
}

fn write_jcs_value(val: &JcsValue, out: &mut String) {
    match val {
        JcsValue::Null => out.push_str("null"),
        JcsValue::Bool(true) => out.push_str("true"),
        JcsValue::Bool(false) => out.push_str("false"),
        JcsValue::Int(i) => {
            if *i == 0 {
                out.push('0');
            } else {
                out.push_str(&i.to_string());
            }
        }
        JcsValue::Float(f) => write_jcs_f64(*f, out),
        JcsValue::Str(s) => write_jcs_string(s, out),
        JcsValue::Array(arr) => {
            out.push('[');
            for (idx, item) in arr.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs_value(item, out);
            }
            out.push(']');
        }
        JcsValue::Object(entries) => {
            let mut sorted: Vec<&(String, JcsValue)> = entries.iter().collect();
            // RFC 8785 §3.2.3: sort by UTF-16 code units.
            sorted.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push('{');
            for (idx, (k, v)) in sorted.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs_string(k, out);
                out.push(':');
                write_jcs_value(v, out);
            }
            out.push('}');
        }
    }
}

/// Canonicalize a raw JSON string according to RFC 8785 (JCS), rejecting duplicate keys,
/// lone UTF-16 surrogates, non-finite numbers, and integers outside RFC 7493 safe bounds.
pub fn canonical_bytes_from_json_str(raw_json: &str) -> Result<Vec<u8>> {
    let raw = raw_json.strip_prefix('\u{feff}').unwrap_or(raw_json);
    let mut scanner = JsonScanner::new(raw);
    let val = scanner.parse_value(0)?;
    scanner.skip_ws();
    if scanner.pos != scanner.bytes.len() {
        bail!("Trailing bytes after JSON value at offset {}", scanner.pos);
    }
    let mut out = String::with_capacity(raw.len());
    write_jcs_value(&val, &mut out);
    Ok(out.into_bytes())
}

/// SHA-256 hex digest of a raw JSON string's RFC 8785 canonical byte representation.
pub fn canonical_hash_from_json_str(raw_json: &str) -> Result<String> {
    Ok(sha256_hex(&canonical_bytes_from_json_str(raw_json)?))
}

/// Extract a top-level member's exact verbatim raw JSON substring while strictly validating
/// JSON syntax, UTF-16 surrogates, duplicate keys, and safe integer bounds.
pub fn extract_raw_json_member(raw_json: &str, member_key: &str) -> Result<Option<String>> {
    let raw = raw_json.strip_prefix('\u{feff}').unwrap_or(raw_json);
    let mut scanner = JsonScanner::new(raw);
    Ok(scanner
        .extract_top_level_member_slice(member_key)?
        .map(|(start, end)| raw[start..end].to_owned()))
}

/// Deterministic RFC 8785 (JCS) canonical JSON bytes for any serializable value.
pub fn canonical_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let json = serde_json::to_string(value)?;
    canonical_bytes_from_json_str(&json)
}

/// SHA-256 hex digest of a serializable value's RFC 8785 canonical JSON representation.
pub fn canonical_hash<T: Serialize>(value: &T) -> Result<String> {
    Ok(sha256_hex(&canonical_bytes(value)?))
}

// ---------------------------------------------------------------------------
// Exact §2.2 & §5.2 Hash Formulas
// ---------------------------------------------------------------------------

/// `PendingRequest.wire_content_hash` for edited revisions `r > 1` (§2.2).
pub fn wire_content_hash_edited(
    attachments: &[AttachmentManifest],
    raw_wire_payload: &Payload,
    revision: u64,
) -> Result<String> {
    #[derive(Serialize)]
    struct WireRev<'a> {
        attachments: &'a [AttachmentManifest],
        payload: &'a Payload,
        revision: u64,
    }
    canonical_hash(&WireRev {
        attachments,
        payload: raw_wire_payload,
        revision,
    })
}

/// `PendingRequest.authorized_content_hash` / `GateHold.authorized_content_hash` for all `r >= 1` (§2.2).
pub fn authorized_content_hash(
    attachments: &[AttachmentManifest],
    authorized_payload: &Payload,
    revision: u64,
) -> Result<String> {
    #[derive(Serialize)]
    struct AuthRev<'a> {
        attachments: &'a [AttachmentManifest],
        payload: &'a Payload,
        revision: u64,
    }
    canonical_hash(&AuthRev {
        attachments,
        payload: authorized_payload,
        revision,
    })
}

/// Hash of recipient list (`to` and `cc`) for hold-release binding (§2.2).
pub fn recipients_hash(to: &[Address], cc: &[Address]) -> Result<String> {
    #[derive(Serialize)]
    struct Recipients<'a> {
        cc: &'a [Address],
        to: &'a [Address],
    }
    canonical_hash(&Recipients { cc, to })
}

/// Hash of attachment manifest list for hold-release binding (§2.2).
pub fn attachments_hash(attachments: &[AttachmentManifest]) -> Result<String> {
    canonical_hash(&attachments)
}

/// Exact `IdempotencyKey.intent_hash` for `POST /fed/v1/messages` computed before `chobits-file://` rewriting (§2.2).
#[allow(clippy::too_many_arguments)]
pub fn intent_hash_for_message(
    attachments: &[AttachmentManifest],
    cc: &[Address],
    expires_at: Option<&DateTime<Utc>>,
    from: &Address,
    hold_outbound: bool,
    in_reply_to: Option<&str>,
    kind: MessageKind,
    payload: &Payload,
    references: &[String],
    to: &[Address],
) -> Result<String> {
    #[derive(Serialize)]
    struct Intent<'a> {
        attachments: &'a [AttachmentManifest],
        cc: &'a [Address],
        expires_at: Option<&'a DateTime<Utc>>,
        from: &'a Address,
        hold_outbound: bool,
        in_reply_to: Option<&'a str>,
        kind: MessageKind,
        payload: &'a Payload,
        references: &'a [String],
        to: &'a [Address],
    }
    canonical_hash(&Intent {
        attachments,
        cc,
        expires_at,
        from,
        hold_outbound,
        in_reply_to,
        kind,
        payload,
        references,
        to,
    })
}

fn update_lp_str(hasher: &mut Sha256, s: &str) {
    hasher.update(&(s.len() as u64).to_be_bytes());
    hasher.update(s.as_bytes());
}

fn update_lp_frames(hasher: &mut Sha256, frames: &[String]) {
    hasher.update(&(frames.len() as u64).to_be_bytes());
    for frame in frames {
        update_lp_str(hasher, frame);
    }
}

fn update_lp_status_events(hasher: &mut Sha256, status_events: &[WorkerStatusEvent]) {
    if status_events.is_empty() {
        return;
    }
    update_lp_str(hasher, "status_events_v1");
    hasher.update(&(status_events.len() as u64).to_be_bytes());
    for ev in status_events {
        update_lp_str(hasher, ev.id.as_deref().unwrap_or(""));
        update_lp_str(hasher, &ev.kind);
        update_lp_str(hasher, ev.status.as_deref().unwrap_or(""));
        update_lp_str(hasher, &ev.label);
        update_lp_str(hasher, &ev.detail);
        update_lp_str(hasher, &ev.time);
        match ev.duration_ms {
            Some(ms) => {
                hasher.update(&[1]);
                hasher.update(&ms.to_be_bytes());
            }
            None => hasher.update(&[0]),
        }
    }
}

fn update_lp_usage(hasher: &mut Sha256, usage: Option<&WorkerRunUsage>) {
    let Some(u) = usage.filter(|u| !u.is_empty()) else {
        return;
    };
    update_lp_str(hasher, "usage_v1");
    for field in [
        u.input_tokens,
        u.cached_input_tokens,
        u.output_tokens,
        u.reasoning_tokens,
        u.context_used_tokens,
        u.context_limit_tokens,
        u.cost_micros_usd,
    ] {
        match field {
            Some(v) => {
                hasher.update(&[1]);
                hasher.update(&v.to_be_bytes());
            }
            None => hasher.update(&[0]),
        }
    }
}

/// Canonical length-prefixed checkpoint digest (`checkpoint_hash(req)`) for idempotent replay (§5.2).
pub fn checkpoint_hash(req: &CheckpointRequest) -> String {
    let mut hasher = Sha256::new();
    match req {
        CheckpointRequest::Running {
            checkpoint_seq,
            session_id,
            raw_frames,
            status_events,
            usage,
            ..
        } => {
            update_lp_str(&mut hasher, "running");
            hasher.update(&checkpoint_seq.to_be_bytes());
            update_lp_str(&mut hasher, session_id);
            update_lp_frames(&mut hasher, raw_frames);
            update_lp_status_events(&mut hasher, status_events);
            update_lp_usage(&mut hasher, usage.as_ref());
        }
        CheckpointRequest::Completed {
            checkpoint_seq,
            harness_binding,
            raw_frames,
            status_events,
            usage,
            final_text,
            summary,
            ..
        }
        | CheckpointRequest::Failed {
            checkpoint_seq,
            harness_binding,
            raw_frames,
            status_events,
            usage,
            final_text,
            summary,
            ..
        }
        | CheckpointRequest::Cancelled {
            checkpoint_seq,
            harness_binding,
            raw_frames,
            status_events,
            usage,
            final_text,
            summary,
            ..
        } => {
            update_lp_str(&mut hasher, req.state_str());
            hasher.update(&checkpoint_seq.to_be_bytes());
            update_lp_str(&mut hasher, &harness_binding.session_id);
            update_lp_str(&mut hasher, &harness_binding.harness);
            update_lp_str(&mut hasher, &harness_binding.worker_id);
            update_lp_str(&mut hasher, &harness_binding.permission);
            update_lp_frames(&mut hasher, raw_frames);
            update_lp_str(&mut hasher, final_text);
            update_lp_str(&mut hasher, summary);
            update_lp_status_events(&mut hasher, status_events);
            update_lp_usage(&mut hasher, usage.as_ref());
        }
        CheckpointRequest::SessionLost {
            checkpoint_seq,
            lost_session_id,
            summary,
            ..
        } => {
            update_lp_str(&mut hasher, "session_lost");
            hasher.update(&checkpoint_seq.to_be_bytes());
            update_lp_str(&mut hasher, lost_session_id);
            update_lp_str(&mut hasher, summary);
        }
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::types::{HarnessBinding, MessageKind, Payload};
    use chrono::Utc;
    use uuid::Uuid;

    #[test]
    fn rfc8785_jcs_sorting_escaping_and_numbers() {
        // UTF-16 code unit ordering: U+E000 (\uE000) sorts AFTER U+10000 (\uD800\uDC00)
        // because 0xD800 < 0xE000! (UTF-8 byte order would put U+E000 before U+10000.)
        let raw = r#"{"\uE000":1,"\uD83D\uDE00":2,"b":1.0,"a":-0,"c":1e21,"d":1e-7,"e":0.000001,"s":"a/b<>&\u0007\n\"\\"}"#;
        let canon = String::from_utf8(canonical_bytes_from_json_str(raw).unwrap()).unwrap();
        assert_eq!(
            canon,
            r#"{"a":0,"b":1,"c":1e+21,"d":1e-7,"e":0.000001,"s":"a/b<>&\u0007\n\"\\","😀":2,"":1}"#
        );

        // Reject duplicate keys (including escaped duplicates)
        assert!(canonical_bytes_from_json_str(r#"{"a":1,"a":2}"#).is_err());
        assert!(canonical_bytes_from_json_str(r#"{"a":1,"\u0061":2}"#).is_err());

        // Reject lone surrogates
        assert!(canonical_bytes_from_json_str(r#"{"a":"\uD800"}"#).is_err());
        assert!(canonical_bytes_from_json_str(r#"{"a":"\uDC00"}"#).is_err());

        // Reject RFC 7493 out-of-range integers
        assert!(canonical_bytes_from_json_str("9007199254740991").is_ok());
        assert!(canonical_bytes_from_json_str("-9007199254740991").is_ok());
        assert!(canonical_bytes_from_json_str("9007199254740992").is_err());
        assert!(canonical_bytes_from_json_str("-9007199254740992").is_err());

        // Reject non-finite floats
        assert!(canonical_bytes_from_json_str("1e500").is_err());
        assert!(canonical_bytes_from_json_str("NaN").is_err());
    }

    #[test]
    fn sign_verify_and_verbatim_timestamp_preservation() {
        let id = SiteIdentity::generate("site-a");
        let u1 = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let u2 = Uuid::parse_str("22222222-3333-4444-8555-666666666666").unwrap();
        let u3 = Uuid::parse_str("33333333-4444-4555-8666-777777777777").unwrap();
        let env = Envelope {
            version: ENVELOPE_VERSION,
            origin_site: "site-a".into(),
            message_id: "msg-1".into(),
            from: Address::with_id("planner", &u1, "site-a").unwrap(),
            to: vec![Address::with_id("review", &u2, "site-b").unwrap()],
            cc: vec![Address::with_id("alice", &u3, "site-a").unwrap()],
            in_reply_to: None,
            references: vec![],
            issued_at: Utc::now(),
            expires_at: None,
            kind: MessageKind::JobRequest,
            payload: Payload {
                text: "Please review".into(),
                ..Payload::default()
            },
            attachments: vec![],
            sponsored_by: None,
            invoked_by: None,
        };
        let mut signed = id.sign_envelope(env).unwrap();
        assert!(verify_signed_envelope(&signed, &id.public_key_b64()).is_ok());
        assert_eq!(STANDARD.decode(id.public_key_b64()).unwrap().len(), 1312);
        assert_eq!(STANDARD.decode(&signed.signature_b64).unwrap().len(), 2420);

        // Verbatim JSON with non-canonical timestamp format `+00:00` must verify identically
        let mut wire_val = serde_json::to_value(&signed).unwrap();
        wire_val["envelope"]["issued_at"] = serde_json::json!("2026-12-15T10:00:00.123000+00:00");
        let raw_env_str = serde_json::to_string(&wire_val["envelope"]).unwrap();
        let canon = canonical_bytes_from_json_str(&raw_env_str).unwrap();
        let custom_hash = sha256_hex(&canon);
        let custom_sig = id.sign(&canon, ENVELOPE_CONTEXT).unwrap();
        let (parsed, verified_hash) = verify_signed_envelope_verbatim(
            &raw_env_str,
            &custom_hash,
            &custom_sig,
            &id.public_key_b64(),
        )
        .unwrap();
        assert_eq!(verified_hash, custom_hash);
        assert_eq!(parsed.message_id, "msg-1");

        // Wrong key or tampered text fails
        let other = SiteIdentity::generate("site-a");
        assert!(verify_signed_envelope(&signed, &other.public_key_b64()).is_err());
        signed.envelope.payload.text = "Tampered".into();
        signed.content_hash = canonical_hash(&signed.envelope).unwrap();
        assert!(verify_signed_envelope(&signed, &id.public_key_b64()).is_err());
    }

    #[test]
    fn control_pair_and_receipt_use_distinct_contexts() {
        let id_a = SiteIdentity::generate("site-a");
        let id_b = SiteIdentity::generate("site-b");
        let u1 = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let u2 = Uuid::parse_str("22222222-3333-4444-8555-666666666666").unwrap();

        let pair = id_a
            .sign_peer_pair(PeerPairRequestPayload {
                site_id: "site-a".into(),
                site_uuid: id_a.site_uuid(),
                endpoint: "https://site-a.internal:8788".into(),
                public_key_b64: id_a.public_key_b64(),
                description: "Site A".into(),
                features: Default::default(),
                spiffe_id: Some("spiffe://prod/site/site-a".into()),
                trust_domain: Some("prod".into()),
                pair_nonce: Uuid::new_v4(),
            })
            .unwrap();
        verify_signed_peer_pair(&pair).unwrap();

        let ack = id_b
            .sign_peer_pair_ack(PeerPairAckPayload {
                peer_site_id: "site-a".into(),
                site_id: "site-b".into(),
                site_uuid: id_b.site_uuid(),
                endpoint: "https://site-b.internal:8788".into(),
                public_key_b64: id_b.public_key_b64(),
                spiffe_id: Some("spiffe://prod/site/site-b".into()),
                trust_domain: Some("prod".into()),
                pair_nonce: pair.payload.pair_nonce,
                approved: true,
                responder_entry: None,
            })
            .unwrap();
        verify_signed_peer_pair_ack(&ack, &id_b.public_key_b64()).unwrap();

        let ctrl = id_a
            .sign_peer_control(
                PeerControlPayload {
                    version: ENVELOPE_VERSION,
                    action: crate::federation::types::PeerControlActionKind::Withdraw,
                    action_id: Uuid::new_v4(),
                    origin_site: "site-a".into(),
                    message_id: "msg-1".into(),
                    target_address: Address::with_id("review", &u2, "site-b").unwrap(),
                    actor: Address::with_id("alice", &u1, "site-a").unwrap(),
                    expected_revision: Some(1),
                    payload: None,
                    attachments: vec![],
                    issued_at: Utc::now(),
                },
                vec![],
            )
            .unwrap();
        verify_signed_peer_control(&ctrl, &id_a.public_key_b64()).unwrap();

        // Cross-context check fails
        let ctrl_canon = canonical_bytes(&ctrl.control).unwrap();
        assert!(verify_signature(&id_a.public_key_b64(), &ctrl.signature_b64, &ctrl_canon, ENVELOPE_CONTEXT).is_err());

        let receipt = id_b
            .sign_receipt(DeliveryReceipt {
                receipt_id: Uuid::new_v4(),
                receipt_seq: 1,
                origin_site: "site-a".into(),
                message_id: "msg-1".into(),
                local_recipient: Address::with_id("review", &u2, "site-b").unwrap(),
                delivery_role: "to".into(),
                content_hash: "hash".into(),
                status: "admitted".into(),
                pending_request_id: Some(Uuid::new_v4()),
                bound_child_address: None,
                replacement_address: None,
                admitted_turn_id: Some(Uuid::new_v4()),
                hold_id: None,
                received_at: Utc::now(),
            })
            .unwrap();
        verify_signed_receipt(&receipt, &id_b.public_key_b64()).unwrap();
    }

    #[test]
    fn checkpoint_hash_excludes_lease_and_steer_ack() {
        let r1 = CheckpointRequest::Running {
            checkpoint_seq: 1,
            lease_seconds: 30,
            acked_steer_seq: 0,
            session_id: "s1".into(),
            raw_frames: vec!["line1".into()],
            status_events: vec![],
            usage: None,
        };
        let r2 = CheckpointRequest::Running {
            checkpoint_seq: 1,
            lease_seconds: 60,
            acked_steer_seq: 5,
            session_id: "s1".into(),
            raw_frames: vec!["line1".into()],
            status_events: vec![],
            usage: Some(WorkerRunUsage::default()),
        };
        assert_eq!(checkpoint_hash(&r1), checkpoint_hash(&r2));

        let r3 = CheckpointRequest::Running {
            checkpoint_seq: 1,
            lease_seconds: 30,
            acked_steer_seq: 0,
            session_id: "s1".into(),
            raw_frames: vec!["line1".into()],
            status_events: vec![],
            usage: Some(WorkerRunUsage {
                input_tokens: Some(100),
                ..Default::default()
            }),
        };
        assert_ne!(checkpoint_hash(&r1), checkpoint_hash(&r3));

        let c1 = CheckpointRequest::Completed {
            checkpoint_seq: 2,
            acked_steer_seq: 0,
            harness_binding: HarnessBinding {
                session_id: "s1".into(),
                harness: "codex".into(),
                worker_id: "w1".into(),
                permission: "full-access".into(),
            },
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
            final_text: "hi".into(),
            summary: "ok".into(),
        };
        assert_ne!(checkpoint_hash(&r1), checkpoint_hash(&c1));
    }
}
