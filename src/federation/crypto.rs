//! RFC 8785 (JCS) canonical JSON, checkpoint hashing, and ML-DSA-44 signing/verification
//! for Chobits v3 (`docs/server-spec.md` §2.2, §4.2, §6.3).

use crate::federation::types::{
    CheckpointRequest, PROTOCOL_VERSION, PeerPairAckPayload, PeerPairRequestPayload,
    PeerSlotSyncPayload, SignedPeerPair, SignedPeerPairAck, SignedPeerSlotSync, SignedThreadOp,
    SignedThreadReceipt, ThreadOpPayload, ThreadReceiptPayload, WorkerRunUsage, WorkerStatusEvent,
    derive_site_uuid,
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use ml_dsa::{EncodedVerifyingKey, Generate, MlDsa44, Seed, Signature, SigningKey, VerifyingKey};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{ErrorKind, Write};
use zeroize::Zeroizing;

/// Retained pairing context required by `docs/server-spec.md` §2.2.
pub const PAIR_CONTEXT: &[u8] = b"chobits/pair/v2";
/// v3 federation thread operation context (`docs/server-spec.md` §2.2).
pub const THREAD_OP_CONTEXT: &[u8] = b"chobits/thread/v3";
/// v3 federation thread receipt context (`docs/server-spec.md` §2.2).
pub const THREAD_RECEIPT_CONTEXT: &[u8] = b"chobits/thread-receipt/v3";
/// v3 worker account slot sync context.
pub const SLOT_SYNC_CONTEXT: &[u8] = b"chobits/slot-sync/v3";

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
    pub fn generate(site_id: impl Into<String>) -> Self {
        Self {
            site_id: site_id.into(),
            signing_key: SigningKey::generate_from_rng(&mut rand::rng()),
        }
    }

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

    /// Load the ML-DSA seed (`0600`), or atomically create a new private seed on first startup.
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

    fn sign(&self, canonical: &[u8], context: &[u8]) -> Result<String> {
        let signature = self
            .signing_key
            .expanded_key()
            .sign_randomized(canonical, context, &mut rand::rngs::SysRng)
            .context("ML-DSA-44 signing failed")?;
        Ok(STANDARD.encode(signature.encode()))
    }

    /// Sign a v3 `ThreadOpPayload` under `"chobits/thread/v3"`.
    pub fn sign_thread_op(&self, payload: ThreadOpPayload) -> Result<SignedThreadOp> {
        payload.validate()?;
        anyhow::ensure!(
            payload.origin_site == self.site_id,
            "Cannot sign thread op for origin {} with key for {}",
            payload.origin_site,
            self.site_id
        );
        let canonical = canonical_bytes(&payload)?;
        Ok(SignedThreadOp {
            payload,
            signature_b64: self.sign(&canonical, THREAD_OP_CONTEXT)?,
        })
    }

    /// Sign a v3 `ThreadReceiptPayload` under `"chobits/thread-receipt/v3"`.
    pub fn sign_thread_receipt(
        &self,
        payload: ThreadReceiptPayload,
    ) -> Result<SignedThreadReceipt> {
        anyhow::ensure!(
            payload.version == PROTOCOL_VERSION,
            "ThreadReceipt version must be {PROTOCOL_VERSION}"
        );
        anyhow::ensure!(
            payload.origin_site == self.site_id,
            "Cannot sign thread receipt for origin {} with key for {}",
            payload.origin_site,
            self.site_id
        );
        let canonical = canonical_bytes(&payload)?;
        Ok(SignedThreadReceipt {
            payload,
            signature_b64: self.sign(&canonical, THREAD_RECEIPT_CONTEXT)?,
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

    /// Sign a `PeerSlotSyncPayload` under `"chobits/slot-sync/v3"`.
    pub fn sign_peer_slot_sync(&self, payload: PeerSlotSyncPayload) -> Result<SignedPeerSlotSync> {
        anyhow::ensure!(
            payload.version == PROTOCOL_VERSION,
            "PeerSlotSync version must be {PROTOCOL_VERSION}"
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

/// Verify a `SignedThreadOp` against the origin site's ML-DSA-44 public key.
pub fn verify_signed_thread_op(signed: &SignedThreadOp, public_key_b64: &str) -> Result<String> {
    signed.payload.validate()?;
    let canonical = canonical_bytes(&signed.payload)?;
    verify_signature(
        public_key_b64,
        &signed.signature_b64,
        &canonical,
        THREAD_OP_CONTEXT,
    )
    .context("ThreadOp signature verification failed")?;
    Ok(sha256_hex(&canonical))
}

/// Verify a `SignedThreadOp` directly from its verbatim wire JSON payload substring.
pub fn verify_signed_thread_op_verbatim(
    raw_payload_json: &str,
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<(ThreadOpPayload, String)> {
    let canonical = canonical_bytes_from_json_str(raw_payload_json)?;
    verify_signature(public_key_b64, signature_b64, &canonical, THREAD_OP_CONTEXT)
        .context("ThreadOp signature verification failed")?;
    let payload: ThreadOpPayload =
        serde_json::from_str(raw_payload_json).context("Deserializing verified ThreadOpPayload")?;
    payload.validate()?;
    Ok((payload, sha256_hex(&canonical)))
}

/// Verify a `SignedThreadReceipt` against the responder site's ML-DSA-44 public key.
pub fn verify_signed_thread_receipt(
    signed: &SignedThreadReceipt,
    public_key_b64: &str,
) -> Result<()> {
    anyhow::ensure!(
        signed.payload.version == PROTOCOL_VERSION,
        "Unsupported ThreadReceipt version: {}",
        signed.payload.version
    );
    let canonical = canonical_bytes(&signed.payload)?;
    verify_signature(
        public_key_b64,
        &signed.signature_b64,
        &canonical,
        THREAD_RECEIPT_CONTEXT,
    )
    .context("ThreadReceipt signature verification failed")
}

/// Verify a `SignedThreadReceipt` directly from its verbatim wire JSON payload substring.
pub fn verify_signed_thread_receipt_verbatim(
    raw_payload_json: &str,
    signature_b64: &str,
    public_key_b64: &str,
) -> Result<ThreadReceiptPayload> {
    let canonical = canonical_bytes_from_json_str(raw_payload_json)?;
    verify_signature(
        public_key_b64,
        signature_b64,
        &canonical,
        THREAD_RECEIPT_CONTEXT,
    )
    .context("ThreadReceipt signature verification failed")?;
    let payload: ThreadReceiptPayload = serde_json::from_str(raw_payload_json)
        .context("Deserializing verified ThreadReceiptPayload")?;
    anyhow::ensure!(
        payload.version == PROTOCOL_VERSION,
        "Unsupported ThreadReceipt version: {}",
        payload.version
    );
    Ok(payload)
}

/// Verify a `SignedPeerPair` proof-of-possession signature and deterministic `site_uuid`.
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

pub fn verify_signed_peer_slot_sync(
    signed: &SignedPeerSlotSync,
    public_key_b64: &str,
) -> Result<()> {
    anyhow::ensure!(
        signed.payload.version == PROTOCOL_VERSION,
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
        payload.version == PROTOCOL_VERSION,
        "Unsupported PeerSlotSync version: {}",
        payload.version
    );
    Ok(payload)
}

pub use chobits_protocol::blobs::sha256_hex;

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

    let ryu_str = serde_json::to_string(&abs_f).expect("finite f64 serializes via ryu");

    let (digits, n): (String, i32) =
        if let Some((mantissa, exp_str)) = ryu_str.split_once(['e', 'E']) {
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

pub fn canonical_hash_from_json_str(raw_json: &str) -> Result<String> {
    Ok(sha256_hex(&canonical_bytes_from_json_str(raw_json)?))
}

pub fn extract_raw_json_member(raw_json: &str, member_key: &str) -> Result<Option<String>> {
    let raw = raw_json.strip_prefix('\u{feff}').unwrap_or(raw_json);
    let mut scanner = JsonScanner::new(raw);
    Ok(scanner
        .extract_top_level_member_slice(member_key)?
        .map(|(start, end)| raw[start..end].to_owned()))
}

pub fn canonical_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let json = serde_json::to_string(value)?;
    canonical_bytes_from_json_str(&json)
}

pub fn canonical_hash<T: Serialize>(value: &T) -> Result<String> {
    Ok(sha256_hex(&canonical_bytes(value)?))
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
    if let Some(tools) = u.tool_usage.as_ref().filter(|t| !t.is_empty()) {
        update_lp_str(hasher, "tool_usage_v1");
        hasher.update(&(tools.len() as u64).to_be_bytes());
        for t in tools {
            update_lp_str(hasher, &t.name);
            hasher.update(&t.calls.to_be_bytes());
            hasher.update(&t.call_bytes.to_be_bytes());
            hasher.update(&t.result_bytes.to_be_bytes());
        }
    }
}

/// Canonical length-prefixed checkpoint digest for idempotent replay (`worker-spec.md` §3.2).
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
    use crate::federation::types::{Address, HarnessBinding, ThreadRef, new_uuid_v4};
    use chrono::Utc;

    #[test]
    fn rfc8785_jcs_sorting_escaping_and_numbers() {
        let raw = r#"{"\uE000":1,"\uD83D\uDE00":2,"b":1.0,"a":-0,"c":1e21,"d":1e-7,"e":0.000001,"s":"a/b<>&\u0007\n\"\\"}"#;
        let canon = String::from_utf8(canonical_bytes_from_json_str(raw).unwrap()).unwrap();
        assert_eq!(
            canon,
            r#"{"a":0,"b":1,"c":1e+21,"d":1e-7,"e":0.000001,"s":"a/b<>&\u0007\n\"\\","😀":2,"":1}"#
        );
        assert!(canonical_bytes_from_json_str(r#"{"a":1,"a":2}"#).is_err());
        assert!(canonical_bytes_from_json_str(r#"{"a":"\uD800"}"#).is_err());
        assert!(canonical_bytes_from_json_str("9007199254740992").is_err());
        assert!(canonical_bytes_from_json_str("1e500").is_err());
    }

    #[test]
    fn thread_op_and_receipt_v3_contexts_are_distinct() {
        let id_a = SiteIdentity::generate("site-a");
        let id_b = SiteIdentity::generate("site-b");
        let u1 = new_uuid_v4();
        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: new_uuid_v4(),
            origin_site: "site-a".into(),
            destination_site: "site-b".into(),
            thread: ThreadRef::new("site-b", "th-1").unwrap(),
            actor: Some(Address::with_id("alice", &u1, "site-a").unwrap()),
            membership_id: Some(new_uuid_v4()),
            kind: "post".into(),
            issued_at: Utc::now(),
            body: serde_json::json!({"in_reply_to": null, "text": "hello", "attachments": []}),
        };
        let signed = id_a.sign_thread_op(op).unwrap();
        let req_hash = verify_signed_thread_op(&signed, &id_a.public_key_b64()).unwrap();

        let receipt = id_b
            .sign_thread_receipt(ThreadReceiptPayload {
                version: PROTOCOL_VERSION,
                operation_id: signed.payload.operation_id,
                origin_site: "site-b".into(),
                destination_site: "site-a".into(),
                request_hash: req_hash,
                status: "committed".into(),
                revision: Some(1),
                result: serde_json::json!({"seq": 1}),
            })
            .unwrap();
        verify_signed_thread_receipt(&receipt, &id_b.public_key_b64()).unwrap();

        // Cross-context rejection
        let canon = canonical_bytes(&signed.payload).unwrap();
        assert!(
            verify_signature(
                &id_a.public_key_b64(),
                &signed.signature_b64,
                &canon,
                THREAD_RECEIPT_CONTEXT
            )
            .is_err()
        );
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
            usage: None,
        };
        assert_eq!(checkpoint_hash(&r1), checkpoint_hash(&r2));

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
