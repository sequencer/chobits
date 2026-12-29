//! SPIFFE Workload Identity (X.509-SVID) parsing, native Workload API streaming, and rustls mTLS wiring.
//!
//! Connects directly to the SPIFFE Workload API Unix domain socket (`CHOBITS_SPIFFE_SOCKET` or
//! `SPIFFE_ENDPOINT_SOCKET`) over gRPC using the `spiffe` crate (keeping private keys strictly in
//! memory and inheriting the calling process's systemd/UNIX kernel attestation identity), or loads
//! PEM files in static/test configurations.

use crate::config::{Settings, TextSetting};
use anyhow::{Context, Result, anyhow, bail};
use axum::Router;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HttpConnBuilder;
use hyper_util::service::TowerToHyperService;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::crypto::ring::{default_provider, sign::any_supported_type};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::CertifiedKey;
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, RootCertStore, ServerConfig,
    SignatureScheme,
};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use zeroize::Zeroizing;

pub struct SpiffeSettings {
    pub source: Option<SvidSourceSettings>,
    pub trust_domains: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SvidSourceSettings {
    WorkloadApi(String),
    PemFiles {
        cert: PathBuf,
        key: PathBuf,
        bundle: PathBuf,
    },
}

impl From<&Settings> for SpiffeSettings {
    fn from(settings: &Settings) -> Self {
        let options = &settings.spiffe;
        let tls = &options.tls;
        let source = if let Some(socket) = options.socket.trimmed() {
            Some(SvidSourceSettings::WorkloadApi(socket.to_owned()))
        } else if let (Some(cert), Some(key), Some(bundle)) = (&tls.cert, &tls.key, &tls.bundle)
            && [cert, key, bundle]
                .iter()
                .all(|path| !path.trim().is_empty())
        {
            Some(SvidSourceSettings::PemFiles {
                cert: cert.into(),
                key: key.into(),
                bundle: bundle.into(),
            })
        } else {
            None
        };
        Self {
            source,
            trust_domains: options.trust_domains.clone().unwrap_or_default(),
        }
    }
}

/// Live workload identity and the trust domains used by federation services.
#[derive(Default)]
pub struct SpiffeTransport {
    pub svid: Option<Arc<SpiffeSvidSource>>,
    pub domains: Vec<String>,
}

impl SpiffeTransport {
    pub async fn initialize(config: &Settings) -> Result<Self> {
        let settings = SpiffeSettings::from(config);
        let svid = match settings.source {
            Some(SvidSourceSettings::WorkloadApi(socket)) => {
                SpiffeSvidSource::from_workload_api(&socket).await?
            }
            Some(SvidSourceSettings::PemFiles { cert, key, bundle }) => {
                SpiffeSvidSource::from_pem_files(cert, key, bundle)?
            }
            None => return Ok(Self::default()),
        };
        let mut domains = settings.trust_domains;
        if domains.is_empty() {
            domains.push(svid.current_spiffe_id().trust_domain().to_owned());
        }
        Ok(Self {
            svid: Some(svid),
            domains,
        })
    }
}

/// Parsed SPIFFE URI (`spiffe://<trust-domain><path>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SpiffeId {
    raw: String,
    trust_domain: String,
    path: String,
}

impl SpiffeId {
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        let rest = trimmed
            .strip_prefix("spiffe://")
            .ok_or_else(|| anyhow!("SPIFFE ID must start with spiffe://: {trimmed}"))?;
        anyhow::ensure!(!rest.is_empty(), "SPIFFE ID missing trust domain");
        let (td, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        anyhow::ensure!(
            !td.is_empty()
                && td.len() <= 255
                && td
                    .bytes()
                    .all(|b| { matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_') }),
            "Invalid SPIFFE trust domain: {td}"
        );
        if !path.is_empty() {
            anyhow::ensure!(path.starts_with('/'), "Invalid SPIFFE path: {path}");
            anyhow::ensure!(
                !path.ends_with('/') && !path.contains("//"),
                "SPIFFE path must not contain empty or trailing segments: {path}"
            );
            for seg in path.trim_start_matches('/').split('/') {
                anyhow::ensure!(
                    !seg.is_empty() && seg != "." && seg != "..",
                    "Invalid SPIFFE path segment: {path}"
                );
            }
        }
        Ok(Self {
            raw: format!("spiffe://{td}{path}"),
            trust_domain: td.to_owned(),
            path: path.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn trust_domain(&self) -> &str {
        &self.trust_domain
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns `<site_id>` if this SPIFFE ID belongs to one of `allowed_trust_domains`
    /// and has the exact site role path `/site/<site_id>`.
    /// Explicitly rejects `/site/<site_id>/share` and `/site/<site_id>/workspace`.
    pub fn site_id_in(&self, allowed_trust_domains: &[String]) -> Option<&str> {
        if !trust_domain_allowed(&self.trust_domain, allowed_trust_domains) {
            return None;
        }
        let site_id = self.path.strip_prefix("/site/")?;
        if site_id.is_empty() || site_id.contains('/') {
            return None;
        }
        Some(site_id)
    }

    /// Returns `<site_id>` if this SPIFFE ID belongs to one of `allowed_trust_domains`
    /// and has the exact Share Server transfer identity `/site/<site_id>/share`.
    pub fn share_site_id_in(&self, allowed_trust_domains: &[String]) -> Option<&str> {
        if !trust_domain_allowed(&self.trust_domain, allowed_trust_domains) {
            return None;
        }
        let rest = self.path.strip_prefix("/site/")?;
        let site_id = rest.strip_suffix("/share")?;
        if site_id.is_empty() || site_id.contains('/') {
            return None;
        }
        Some(site_id)
    }

    /// Returns `<site_id>` if this SPIFFE ID belongs to one of `allowed_trust_domains`
    /// and has the exact Workspace identity `/site/<site_id>/workspace`.
    pub fn workspace_site_id_in(&self, allowed_trust_domains: &[String]) -> Option<&str> {
        if !trust_domain_allowed(&self.trust_domain, allowed_trust_domains) {
            return None;
        }
        let rest = self.path.strip_prefix("/site/")?;
        let site_id = rest.strip_suffix("/workspace")?;
        if site_id.is_empty() || site_id.contains('/') {
            return None;
        }
        Some(site_id)
    }

    /// Returns `<service>` (`"core"`, `"workspace"`, or `"share"`) if this SPIFFE ID
    /// has the exact internal loopback path `/internal/<site_id>/<service>` and
    /// `<service>` is in `allowed_services`.
    pub fn internal_service_in(&self, site_id: &str, allowed_services: &[&str]) -> Option<&str> {
        let rest = self.path.strip_prefix("/internal/")?;
        let (cert_site, service) = rest.split_once('/')?;
        if cert_site != site_id || service.is_empty() || service.contains('/') {
            return None;
        }
        if allowed_services.contains(&service) {
            Some(service)
        } else {
            None
        }
    }

    /// Match either a local internal PKI identity (`/internal/<site_id>/<service>`)
    /// or a SPIRE workload identity (`/site/<site_id>` for `"core"`,
    /// `/site/<site_id>/share` for `"share"`, `/site/<site_id>/workspace` for `"workspace"`)
    /// within `allowed_trust_domains`.
    pub fn internal_service_or_spiffe_in(
        &self,
        allowed_trust_domains: &[String],
        site_id: &str,
        allowed_services: &[&str],
    ) -> Option<&str> {
        if !allowed_trust_domains.is_empty()
            && !trust_domain_allowed(&self.trust_domain, allowed_trust_domains)
        {
            return None;
        }
        if let Some(svc) = self.internal_service_in(site_id, allowed_services) {
            return Some(svc);
        }
        if allowed_services.contains(&"core") && self.path.strip_prefix("/site/") == Some(site_id) {
            return Some("core");
        }
        if allowed_services.contains(&"share")
            && self
                .path
                .strip_prefix("/site/")
                .and_then(|r| r.strip_suffix("/share"))
                == Some(site_id)
        {
            return Some("share");
        }
        if allowed_services.contains(&"workspace")
            && self
                .path
                .strip_prefix("/site/")
                .and_then(|r| r.strip_suffix("/workspace"))
                == Some(site_id)
        {
            return Some("workspace");
        }
        None
    }

    /// Returns `<worker_name>` if this SPIFFE ID belongs to `allowed_trust_domains`
    /// and has the exact worker role path `/worker/<site_id>/<worker_name>`.
    pub fn worker_in(&self, allowed_trust_domains: &[String], site_id: &str) -> Option<&str> {
        if !trust_domain_allowed(&self.trust_domain, allowed_trust_domains) {
            return None;
        }
        let rest = self.path.strip_prefix("/worker/")?;
        let (cert_site, worker_name) = rest.split_once('/')?;
        if cert_site != site_id || worker_name.is_empty() || worker_name.contains('/') {
            return None;
        }
        Some(worker_name)
    }
}

impl fmt::Display for SpiffeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Verified peer SPIFFE identity attached as an HTTP request extension by the mTLS server.
#[derive(Debug, Clone)]
pub struct PeerSpiffeId(pub SpiffeId);

/// Read a single ASN.1 DER TLV `(tag, value, remaining_bytes)`.
fn read_der_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8])> {
    let (&tag, mut rest) = input
        .split_first()
        .ok_or_else(|| anyhow!("Unexpected EOF reading DER tag"))?;
    if tag & 0x1f == 0x1f {
        // Skip high-tag-number octets if ever encountered in custom extensions.
        loop {
            let (&b, next) = rest
                .split_first()
                .ok_or_else(|| anyhow!("Unexpected EOF reading multi-byte DER tag"))?;
            rest = next;
            if b & 0x80 == 0 {
                break;
            }
        }
    }
    let (&len_byte, after_len) = rest
        .split_first()
        .ok_or_else(|| anyhow!("Unexpected EOF reading DER length"))?;
    let (len, content_start) = if len_byte < 0x80 {
        (len_byte as usize, after_len)
    } else if len_byte == 0x80 {
        bail!("Indefinite DER length is invalid");
    } else {
        let num_octets = (len_byte & 0x7f) as usize;
        anyhow::ensure!(
            (1..=4).contains(&num_octets) && after_len.len() >= num_octets,
            "Invalid long DER length"
        );
        let mut len = 0usize;
        for &b in &after_len[..num_octets] {
            len = (len << 8) | usize::from(b);
        }
        (len, &after_len[num_octets..])
    };
    anyhow::ensure!(
        content_start.len() >= len,
        "Truncated DER value (need {len}, have {})",
        content_start.len()
    );
    let (val, tail) = content_start.split_at(len);
    Ok((tag, val, tail))
}

/// Extract the single SPIFFE URI SAN (`2.5.29.17`) from an end-entity X.509 DER certificate.
///
/// Per the SPIFFE X.509-SVID specification, an SVID MUST contain exactly one URI SAN and it
/// must be a valid `spiffe://` URI.
pub fn extract_spiffe_id_from_der(cert_der: &[u8]) -> Result<SpiffeId> {
    let (cert_tag, cert_val, tail) = read_der_tlv(cert_der)?;
    anyhow::ensure!(
        cert_tag == 0x30 && tail.is_empty(),
        "Invalid X.509 DER envelope"
    );
    let (tbs_tag, tbs_val, _) = read_der_tlv(cert_val)?;
    anyhow::ensure!(tbs_tag == 0x30, "Invalid TBSCertificate SEQUENCE");

    // OID 2.5.29.17 (id-ce-subjectAltName)
    const SAN_OID: &[u8] = &[0x55, 0x1d, 0x11];

    let mut uri_sans = Vec::new();
    let mut tbs_cursor = tbs_val;
    while !tbs_cursor.is_empty() {
        let (tag, val, rest) = read_der_tlv(tbs_cursor)?;
        tbs_cursor = rest;
        if tag != 0xa3 {
            continue;
        }
        // [3] EXPLICIT Extensions -> SEQUENCE OF Extension
        let (exts_tag, mut exts_cursor, exts_tail) = read_der_tlv(val)?;
        anyhow::ensure!(
            exts_tag == 0x30 && exts_tail.is_empty(),
            "Invalid X.509 Extensions"
        );
        while !exts_cursor.is_empty() {
            let (ext_tag, ext_val, ext_rest) = read_der_tlv(exts_cursor)?;
            exts_cursor = ext_rest;
            anyhow::ensure!(ext_tag == 0x30, "Invalid Extension SEQUENCE");

            let (oid_tag, oid_val, after_oid) = read_der_tlv(ext_val)?;
            if oid_tag != 0x06 || oid_val != SAN_OID {
                continue;
            }
            let (next_tag, next_val, after_next) = read_der_tlv(after_oid)?;
            let octets = if next_tag == 0x01 {
                // Skip optional BOOLEAN `critical` flag
                let (val_tag, oct_val, _) = read_der_tlv(after_next)?;
                anyhow::ensure!(
                    val_tag == 0x04,
                    "Expected OCTET STRING after SAN critical flag"
                );
                oct_val
            } else {
                anyhow::ensure!(next_tag == 0x04, "Expected OCTET STRING for SAN extension");
                next_val
            };

            let (gns_tag, mut gns_cursor, gns_tail) = read_der_tlv(octets)?;
            anyhow::ensure!(
                gns_tag == 0x30 && gns_tail.is_empty(),
                "Invalid GeneralNames"
            );
            while !gns_cursor.is_empty() {
                let (gn_tag, gn_val, gn_rest) = read_der_tlv(gns_cursor)?;
                gns_cursor = gn_rest;
                // [6] IMPLICIT IA5String uniformResourceIdentifier
                if gn_tag == 0x86 {
                    let uri = std::str::from_utf8(gn_val)
                        .context("URI SAN is not valid UTF-8/IA5String")?;
                    uri_sans.push(uri.to_owned());
                }
            }
        }
        break;
    }

    anyhow::ensure!(
        uri_sans.len() == 1,
        "X.509-SVID must contain exactly 1 URI SAN, found {}",
        uri_sans.len()
    );
    SpiffeId::parse(&uri_sans[0])
}

pub fn trust_domain_allowed(td: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|candidate| candidate == td)
}

#[derive(Clone)]
pub struct SvidSnapshot {
    pub spiffe_id: SpiffeId,
    pub certified_key: Arc<CertifiedKey>,
    pub roots: Arc<RootCertStore>,
}

/// Hot-reloading SPIFFE X.509-SVID and trust bundle holder.
pub struct SpiffeSvidSource {
    snapshot: Arc<RwLock<Arc<SvidSnapshot>>>,
    _refresh_task: Option<tokio::task::JoinHandle<()>>,
}

impl fmt::Debug for SpiffeSvidSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.current_spiffe_id();
        f.debug_struct("SpiffeSvidSource")
            .field("spiffe_id", &id.as_str())
            .finish()
    }
}

impl Drop for SpiffeSvidSource {
    fn drop(&mut self) {
        if let Some(handle) = self._refresh_task.take() {
            handle.abort();
        }
    }
}

/// Normalize a raw socket path or URI (`CHOBITS_SPIFFE_SOCKET` / `SPIFFE_ENDPOINT_SOCKET`)
/// into a valid SPIFFE Workload API endpoint URI (`unix:///abs/path` or `tcp://ip:port`).
pub fn normalize_workload_endpoint(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    anyhow::ensure!(!trimmed.is_empty(), "Empty SPIFFE endpoint socket");
    if trimmed.starts_with("unix:") || trimmed.starts_with("tcp:") {
        Ok(trimmed.to_owned())
    } else if trimmed.starts_with('/') {
        Ok(format!("unix://{trimmed}"))
    } else {
        bail!(
            "SPIFFE endpoint '{}' must be an absolute socket path or unix:///... / tcp://... URI",
            trimmed
        )
    }
}

fn snapshot_from_spiffe_materials(
    svid: &spiffe::X509Svid,
    bundle_set: &spiffe::X509BundleSet,
) -> Result<SvidSnapshot> {
    let spiffe_id = SpiffeId::parse(&svid.spiffe_id().to_string())?;
    let certs: Vec<CertificateDer<'static>> = svid
        .cert_chain()
        .iter()
        .map(|c| CertificateDer::from(c.as_bytes().to_vec()))
        .collect();
    anyhow::ensure!(!certs.is_empty(), "Empty certificate chain in X.509-SVID");
    let cert_id = extract_spiffe_id_from_der(certs[0].as_ref())?;
    anyhow::ensure!(
        cert_id == spiffe_id,
        "SVID SAN {cert_id} does not match Workload API spiffe_id {spiffe_id}"
    );

    let key_der = Zeroizing::new(svid.private_key().as_bytes().to_vec());
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.to_vec()));
    let signing_key = any_supported_type(&priv_key)
        .map_err(|e| anyhow!("Loading X.509-SVID private key: {e:?}"))?;
    let certified_key = Arc::new(CertifiedKey::new(certs, signing_key));

    let mut roots = RootCertStore::empty();
    for (_td, bundle) in bundle_set.iter() {
        for authority in bundle.authorities() {
            roots
                .add(CertificateDer::from(authority.as_bytes().to_vec()))
                .map_err(|e| anyhow!("Adding trust bundle CA cert: {e:?}"))?;
        }
    }
    anyhow::ensure!(
        !roots.is_empty(),
        "SPIFFE Workload API returned an empty X.509 trust bundle set"
    );

    Ok(SvidSnapshot {
        spiffe_id,
        certified_key,
        roots: Arc::new(roots),
    })
}

fn snapshot_from_x509_source(source: &spiffe::X509Source) -> Result<SvidSnapshot> {
    let svid = source
        .svid()
        .context("Fetching default X.509-SVID from SPIFFE Workload API")?;
    let bundle_set = source
        .bundle_set()
        .context("Fetching X.509 bundle set from SPIFFE Workload API")?;
    snapshot_from_spiffe_materials(&svid, &bundle_set)
}

fn load_pem_snapshot(
    cert_path: &Path,
    key_path: &Path,
    bundle_path: &Path,
) -> Result<SvidSnapshot> {
    let cert_pem = std::fs::read(cert_path)
        .with_context(|| format!("Reading X.509-SVID cert {}", cert_path.display()))?;
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&cert_pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("Parsing PEM certificates in {}", cert_path.display()))?;
    anyhow::ensure!(
        !certs.is_empty(),
        "No certificates found in {}",
        cert_path.display()
    );
    let spiffe_id = extract_spiffe_id_from_der(certs[0].as_ref())?;

    let key_pem = Zeroizing::new(
        std::fs::read(key_path)
            .with_context(|| format!("Reading X.509-SVID key {}", key_path.display()))?,
    );
    let priv_key = PrivateKeyDer::from_pem_slice(&key_pem)
        .with_context(|| format!("Parsing PEM private key in {}", key_path.display()))?;
    let signing_key =
        any_supported_type(&priv_key).map_err(|e| anyhow!("Loading PEM private key: {e:?}"))?;

    let bundle_pem = std::fs::read(bundle_path)
        .with_context(|| format!("Reading trust bundle {}", bundle_path.display()))?;
    let mut roots = RootCertStore::empty();
    for ca in CertificateDer::pem_slice_iter(&bundle_pem) {
        let ca = ca.with_context(|| format!("Parsing bundle cert in {}", bundle_path.display()))?;
        roots
            .add(ca)
            .map_err(|e| anyhow!("Adding CA cert from {}: {e:?}", bundle_path.display()))?;
    }
    anyhow::ensure!(
        !roots.is_empty(),
        "Trust bundle {} contained no valid certificates",
        bundle_path.display()
    );

    Ok(SvidSnapshot {
        spiffe_id,
        certified_key: Arc::new(CertifiedKey::new(certs, signing_key)),
        roots: Arc::new(roots),
    })
}

impl SpiffeSvidSource {
    /// Connect to the SPIFFE Workload API via gRPC streaming (`spiffe::X509Source`)
    /// and update SVID & trust bundles in RAM on push rotation notifications.
    pub async fn from_workload_api(endpoint_or_path: &str) -> Result<Arc<Self>> {
        let endpoint_uri = normalize_workload_endpoint(endpoint_or_path)?;
        let x509_source = Arc::new(
            spiffe::X509Source::builder()
                .endpoint(&endpoint_uri)
                .reconnect_backoff(Duration::from_millis(200), Duration::from_secs(5))
                .initial_sync_timeout(Duration::from_secs(30))
                .build()
                .await
                .with_context(|| format!("Connecting to SPIFFE Workload API at {endpoint_uri}"))?,
        );
        let initial = snapshot_from_x509_source(&x509_source)?;
        let snapshot = Arc::new(RwLock::new(Arc::new(initial)));
        let watch_snapshot = snapshot.clone();
        let watch_source = x509_source.clone();
        let watch_task = tokio::spawn(async move {
            let mut updates = watch_source.updated();
            while updates.changed().await.is_ok() {
                match snapshot_from_x509_source(&watch_source) {
                    Ok(fresh) => {
                        let mut guard = watch_snapshot.write().unwrap();
                        *guard = Arc::new(fresh);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Rejected SPIFFE SVID update");
                    }
                }
            }
        });

        Ok(Arc::new(Self {
            snapshot,
            _refresh_task: Some(watch_task),
        }))
    }

    /// Load an X.509-SVID and trust bundle from PEM files on disk (useful for tests/static mTLS).
    pub fn from_pem_files(
        cert_path: impl AsRef<Path>,
        key_path: impl AsRef<Path>,
        bundle_path: impl AsRef<Path>,
    ) -> Result<Arc<Self>> {
        let snap = load_pem_snapshot(cert_path.as_ref(), key_path.as_ref(), bundle_path.as_ref())?;
        Ok(Arc::new(Self {
            snapshot: Arc::new(RwLock::new(Arc::new(snap))),
            _refresh_task: None,
        }))
    }

    /// Build from in-memory snapshot (used in tests).
    pub fn from_snapshot(snapshot: SvidSnapshot) -> Arc<Self> {
        Arc::new(Self {
            snapshot: Arc::new(RwLock::new(Arc::new(snapshot))),
            _refresh_task: None,
        })
    }

    pub fn snapshot(&self) -> Arc<SvidSnapshot> {
        self.snapshot.read().unwrap().clone()
    }

    pub fn current_spiffe_id(&self) -> SpiffeId {
        self.snapshot.read().unwrap().spiffe_id.clone()
    }
}

#[derive(Debug)]
struct SpiffeCertResolver {
    source: Arc<SpiffeSvidSource>,
}

impl rustls::server::ResolvesServerCert for SpiffeCertResolver {
    fn resolve(&self, _client_hello: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.source.snapshot().certified_key.clone())
    }
}

impl rustls::client::ResolvesClientCert for SpiffeCertResolver {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        Some(self.source.snapshot().certified_key.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// Verifies client X.509-SVIDs against the hot-reloading SPIFFE trust bundle and allowed trust domains.
#[derive(Debug)]
pub struct SpiffeClientCertVerifier {
    source: Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    mandatory: bool,
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for SpiffeClientCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        self.mandatory
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        let snap = self.source.snapshot();
        let ee = webpki::EndEntityCert::try_from(end_entity).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        ee.verify_for_usage(
            self.provider.signature_verification_algorithms.all,
            &snap.roots.roots,
            intermediates,
            now,
            webpki::KeyUsage::client_auth(),
            None,
            None,
        )
        .map_err(|_| rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer))?;

        let spiffe_id = extract_spiffe_id_from_der(end_entity.as_ref()).map_err(|e| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::Other(rustls::OtherError(
                Arc::from(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    e.to_string(),
                )),
            )))
        })?;
        if !trust_domain_allowed(spiffe_id.trust_domain(), &self.allowed_trust_domains) {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName,
            ));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Verifies server X.509-SVIDs against the SPIFFE trust bundle, allowed trust domains, and
/// an optional set of accepted pinned SPIFFE paths (e.g., `/site/site-b` or `/internal/s1/share`).
#[derive(Debug)]
pub struct SpiffeServerCertVerifier {
    source: Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    expected_spiffe_paths: Vec<String>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for SpiffeServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let snap = self.source.snapshot();
        let parsed = rustls::server::ParsedCertificate::try_from(end_entity)?;
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &parsed,
            &snap.roots,
            intermediates,
            now,
            self.provider.signature_verification_algorithms.all,
        )?;

        let spiffe_id = extract_spiffe_id_from_der(end_entity.as_ref()).map_err(|e| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::Other(rustls::OtherError(
                Arc::from(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    e.to_string(),
                )),
            )))
        })?;
        if !trust_domain_allowed(spiffe_id.trust_domain(), &self.allowed_trust_domains) {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName,
            ));
        }
        if !self.expected_spiffe_paths.is_empty()
            && !self
                .expected_spiffe_paths
                .iter()
                .any(|expected| expected == spiffe_id.path())
        {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Build a `rustls::ClientConfig` presenting our X.509-SVID and validating the remote
/// server's X.509-SVID against the trust bundle, allowed trust domains, and accepted SPIFFE paths.
pub fn build_client_tls_config(
    source: &Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    expected_server_paths: Vec<String>,
) -> Result<ClientConfig> {
    let provider = Arc::new(default_provider());
    let verifier = Arc::new(SpiffeServerCertVerifier {
        source: source.clone(),
        allowed_trust_domains,
        expected_spiffe_paths: expected_server_paths,
        provider: provider.clone(),
    });
    let resolver = Arc::new(SpiffeCertResolver {
        source: source.clone(),
    });
    let mut tls = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_cert_resolver(resolver);
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(tls)
}

/// Build a `reqwest::Client` presenting our hot-reloading X.509-SVID and validating the remote
/// server's X.509-SVID against the SPIFFE trust bundle and optional pinned SPIFFE path.
pub fn build_reqwest_client(
    source: &Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    expected_server_path: Option<String>,
    timeout: Duration,
) -> Result<reqwest::Client> {
    let expected_paths = expected_server_path.into_iter().collect();
    let tls = build_client_tls_config(source, allowed_trust_domains, expected_paths)?;
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .use_preconfigured_tls(tls)
        .build()
        .context("Building SPIFFE mTLS reqwest client")
}

/// Build an internal loopback mTLS `reqwest::Client` (no proxy, no redirects) pinning exact
/// internal/SPIFFE server paths.
pub fn build_internal_reqwest_client(
    source: &Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    expected_server_paths: Vec<String>,
    timeout: Duration,
) -> Result<reqwest::Client> {
    let tls = build_client_tls_config(source, allowed_trust_domains, expected_server_paths)?;
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .use_preconfigured_tls(tls)
        .build()
        .context("Building internal loopback mTLS reqwest client")
}

/// Build a `reqwest::Client` presenting our SPIFFE X.509-SVID while validating a standard HTTPS
/// server certificate against an explicit PEM CA bundle.
pub fn build_reqwest_client_with_ca_pem(
    source: &Arc<SpiffeSvidSource>,
    ca_pem: &[u8],
    timeout: Duration,
) -> Result<reqwest::Client> {
    let provider = Arc::new(default_provider());
    let mut roots = RootCertStore::empty();
    for ca in CertificateDer::pem_slice_iter(ca_pem) {
        let ca = ca.context("Parsing PEM CA certificate")?;
        roots
            .add(ca)
            .map_err(|e| anyhow!("Adding CA certificate to store: {e:?}"))?;
    }
    anyhow::ensure!(!roots.is_empty(), "No CA certificates found in PEM input");

    let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .map_err(|e| anyhow!("Building WebPKI server verifier: {e:?}"))?;
    let resolver = Arc::new(SpiffeCertResolver {
        source: source.clone(),
    });
    let tls = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_webpki_verifier(verifier)
        .with_client_cert_resolver(resolver);

    reqwest::Client::builder()
        .timeout(timeout)
        .use_preconfigured_tls(tls)
        .build()
        .context("Building SPIFFE-client HTTPS reqwest client")
}

/// Build a `rustls::ServerConfig` presenting our X.509-SVID and optionally requiring peer
/// X.509-SVID client certificates.
pub fn build_server_tls_config(
    source: &Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    require_client_cert: bool,
) -> Result<Arc<ServerConfig>> {
    let provider = Arc::new(default_provider());
    let verifier = Arc::new(SpiffeClientCertVerifier {
        source: source.clone(),
        allowed_trust_domains,
        mandatory: require_client_cert,
        provider: provider.clone(),
    });
    let resolver = Arc::new(SpiffeCertResolver {
        source: source.clone(),
    });
    let mut tls = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_cert_resolver(resolver);
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(tls))
}

/// Spawn an accept loop serving an Axum `Router` over SPIFFE mTLS, attaching `PeerSpiffeId`
/// to every HTTP request whenever the client presented a verified X.509-SVID.
pub fn spawn_axum_with_spiffe_mtls(
    listener: TcpListener,
    router: Router,
    source: Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    require_client_cert: bool,
) -> Result<tokio::task::JoinHandle<()>> {
    let tls_cfg = build_server_tls_config(&source, allowed_trust_domains, require_client_cert)?;
    let acceptor = TlsAcceptor::from(tls_cfg);

    let handle = tokio::spawn(async move {
        loop {
            let (tcp_stream, _remote) = match listener.accept().await {
                Ok(conn) => conn,
                Err(err) => {
                    tracing::warn!(error = %err, "SPIFFE TLS TCP accept failed");
                    continue;
                }
            };
            let acceptor = acceptor.clone();
            let router = router.clone();
            tokio::spawn(async move {
                let tls_stream = match acceptor.accept(tcp_stream).await {
                    Ok(s) => s,
                    Err(_) => return,
                };
                let peer_spiffe = tls_stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .and_then(|leaf| extract_spiffe_id_from_der(leaf.as_ref()).ok())
                    .map(PeerSpiffeId);

                let service = TowerToHyperService::new(tower::service_fn(
                    move |mut req: hyper::Request<Incoming>| {
                        let router = router.clone();
                        let peer_id = peer_spiffe.clone();
                        async move {
                            if let Some(id) = peer_id {
                                req.extensions_mut().insert(id);
                            }
                            tower::ServiceExt::oneshot(router, req).await
                        }
                    },
                ));

                let io = TokioIo::new(tls_stream);
                if let Err(err) = HttpConnBuilder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(io, service)
                    .await
                {
                    let msg = err.to_string();
                    if !msg.contains("connection closed") && !msg.contains("broken pipe") {
                        tracing::warn!(error = %msg, "SPIFFE HTTP connection failed");
                    }
                }
            });
        }
    });

    Ok(handle)
}

/// Serve an Axum `Router` over SPIFFE mTLS until the accept task exits.
pub async fn serve_axum_with_spiffe_mtls(
    listener: TcpListener,
    router: Router,
    source: Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    require_client_cert: bool,
) -> Result<()> {
    let handle = spawn_axum_with_spiffe_mtls(
        listener,
        router,
        source,
        allowed_trust_domains,
        require_client_cert,
    )?;
    handle.await?;
    Ok(())
}

/// Spawn an accept loop serving an Axum `Router` over internal loopback mTLS.
/// Rejects non-loopback bind addresses and closes any non-loopback peer sockets before TLS handshake.
pub fn spawn_axum_with_internal_loopback_mtls(
    listener: TcpListener,
    router: Router,
    source: Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
) -> Result<tokio::task::JoinHandle<()>> {
    let local_addr = listener.local_addr()?;
    anyhow::ensure!(
        local_addr.ip().is_loopback(),
        "Internal mTLS listener MUST bind strictly to loopback (got {local_addr})"
    );
    let tls_cfg = build_server_tls_config(&source, allowed_trust_domains, true)?;
    let acceptor = TlsAcceptor::from(tls_cfg);

    let handle = tokio::spawn(async move {
        loop {
            let (tcp_stream, remote) = match listener.accept().await {
                Ok(conn) => conn,
                Err(err) => {
                    tracing::warn!(error = %err, "Internal loopback mTLS accept failed");
                    continue;
                }
            };
            if !remote.ip().to_canonical().is_loopback() {
                tracing::warn!(peer = %remote, "Rejected non-loopback connection to internal mTLS listener");
                continue;
            }
            let acceptor = acceptor.clone();
            let router = router.clone();
            tokio::spawn(async move {
                let tls_stream = match acceptor.accept(tcp_stream).await {
                    Ok(s) => s,
                    Err(_) => return,
                };
                let peer_spiffe = tls_stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .and_then(|leaf| extract_spiffe_id_from_der(leaf.as_ref()).ok())
                    .map(PeerSpiffeId);

                let service = TowerToHyperService::new(tower::service_fn(
                    move |mut req: hyper::Request<Incoming>| {
                        let router = router.clone();
                        let peer_id = peer_spiffe.clone();
                        async move {
                            if let Some(id) = peer_id {
                                req.extensions_mut().insert(id);
                            }
                            tower::ServiceExt::oneshot(router, req).await
                        }
                    },
                ));

                let io = TokioIo::new(tls_stream);
                if let Err(err) = HttpConnBuilder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(io, service)
                    .await
                {
                    let msg = err.to_string();
                    if !msg.contains("connection closed") && !msg.contains("broken pipe") {
                        tracing::warn!(error = %msg, "Internal loopback mTLS HTTP connection failed");
                    }
                }
            });
        }
    });

    Ok(handle)
}

/// Serve an Axum `Router` over internal loopback mTLS until shutdown is signaled.
pub async fn serve_axum_with_internal_loopback_mtls_until(
    listener: TcpListener,
    router: Router,
    source: Arc<SpiffeSvidSource>,
    allowed_trust_domains: Vec<String>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let handle =
        spawn_axum_with_internal_loopback_mtls(listener, router, source, allowed_trust_domains)?;
    if *shutdown_rx.borrow() {
        handle.abort();
        return Ok(());
    }
    tokio::select! {
        res = handle => { res?; }
        _ = async {
            while shutdown_rx.changed().await.is_ok() {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        } => {}
    }
    Ok(())
}

/// Loaded/provisioned internal loopback mTLS identity for `core`, `share`, or `workspace`.
#[derive(Clone)]
pub struct InternalMtlsMaterial {
    pub svid: Arc<SpiffeSvidSource>,
    pub trust_domain: String,
}

impl InternalMtlsMaterial {
    pub fn expected_paths_for(site_id: &str, service: &str) -> Vec<String> {
        let mut paths = vec![format!("/internal/{site_id}/{service}")];
        match service {
            "core" => paths.push(format!("/site/{site_id}")),
            "share" => paths.push(format!("/site/{site_id}/share")),
            "workspace" => paths.push(format!("/site/{site_id}/workspace")),
            _ => {}
        }
        paths
    }

    pub fn build_client_for_service(
        &self,
        site_id: &str,
        target_service: &str,
        timeout: Duration,
    ) -> Result<reqwest::Client> {
        build_internal_reqwest_client(
            &self.svid,
            vec![self.trust_domain.clone()],
            Self::expected_paths_for(site_id, target_service),
            timeout,
        )
    }

    pub fn build_tls_client_config_for_service(
        &self,
        site_id: &str,
        target_service: &str,
    ) -> Result<Arc<ClientConfig>> {
        Ok(Arc::new(build_client_tls_config(
            &self.svid,
            vec![self.trust_domain.clone()],
            Self::expected_paths_for(site_id, target_service),
        )?))
    }
}

pub mod internal_pki {
    use super::*;
    use base64::Engine;
    use ed25519_dalek::{Signer, SigningKey};

    fn der_len(len: usize) -> Vec<u8> {
        if len < 0x80 {
            vec![len as u8]
        } else if len <= 0xff {
            vec![0x81, len as u8]
        } else {
            vec![0x82, (len >> 8) as u8, (len & 0xff) as u8]
        }
    }

    fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 3 + body.len());
        out.push(tag);
        out.extend_from_slice(&der_len(body.len()));
        out.extend_from_slice(body);
        out
    }

    fn seq(parts: &[&[u8]]) -> Vec<u8> {
        let body: Vec<u8> = parts.iter().flat_map(|p| p.iter().copied()).collect();
        tlv(0x30, &body)
    }

    fn rdn_cn(cn: &str) -> Vec<u8> {
        let oid_cn = tlv(0x06, &[0x55, 0x04, 0x03]);
        let val = tlv(0x0c, cn.as_bytes());
        let atv = seq(&[&oid_cn, &val]);
        let set = tlv(0x31, &atv);
        seq(&[&set])
    }

    pub fn der_to_pem(label: &str, der: &[u8]) -> String {
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        let mut pem = format!("-----BEGIN {label}-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(chunk).unwrap());
            pem.push('\n');
        }
        pem.push_str(&format!("-----END {label}-----\n"));
        pem
    }

    /// Raw DER materials plus parsed `SvidSnapshot`.
    pub struct GeneratedSvidMaterials {
        pub snapshot: SvidSnapshot,
        pub leaf_der: Vec<u8>,
        pub ca_der: Vec<u8>,
        pub pkcs8_key_der: Vec<u8>,
    }

    /// Generate a self-contained Ed25519 CA + signed X.509-SVID in memory.
    pub fn make_ca_and_svid_materials(
        ca_key: &SigningKey,
        ca_cn: &str,
        leaf_key: &SigningKey,
        spiffe_uri: &str,
        serial: u8,
    ) -> GeneratedSvidMaterials {
        let alg_ed25519 = seq(&[&tlv(0x06, &[0x2b, 0x65, 0x70])]);
        let ca_name = rdn_cn(ca_cn);
        let validity = seq(&[&tlv(0x17, b"250101000000Z"), &tlv(0x17, b"350101000000Z")]);

        // CA cert (self-signed)
        let mut ca_spki_bits = vec![0u8];
        ca_spki_bits.extend_from_slice(ca_key.verifying_key().as_bytes());
        let ca_spki = seq(&[&alg_ed25519, &tlv(0x03, &ca_spki_bits)]);
        let bc_val = seq(&[&tlv(0x01, &[0xff])]); // CA=TRUE
        let bc_ext = seq(&[
            &tlv(0x06, &[0x55, 0x1d, 0x13]),
            &tlv(0x01, &[0xff]),
            &tlv(0x04, &bc_val),
        ]);
        let ku_ext = seq(&[
            &tlv(0x06, &[0x55, 0x1d, 0x0f]),
            &tlv(0x01, &[0xff]),
            &tlv(0x04, &tlv(0x03, &[0x02, 0x04])), // keyCertSign
        ]);
        let ca_exts = tlv(0xa3, &seq(&[&bc_ext, &ku_ext]));
        let ca_tbs = seq(&[
            &tlv(0xa0, &tlv(0x02, &[0x02])), // v3
            &tlv(0x02, &[0x01]),
            &alg_ed25519,
            &ca_name,
            &validity,
            &ca_name,
            &ca_spki,
            &ca_exts,
        ]);
        let ca_sig = ca_key.sign(&ca_tbs);
        let mut ca_sig_bits = vec![0u8];
        ca_sig_bits.extend_from_slice(&ca_sig.to_bytes());
        let ca_der_bytes = seq(&[&ca_tbs, &alg_ed25519, &tlv(0x03, &ca_sig_bits)]);
        let ca_der = CertificateDer::from(ca_der_bytes.clone());

        // Leaf X.509-SVID cert signed by CA
        let mut leaf_spki_bits = vec![0u8];
        leaf_spki_bits.extend_from_slice(leaf_key.verifying_key().as_bytes());
        let leaf_spki = seq(&[&alg_ed25519, &tlv(0x03, &leaf_spki_bits)]);
        let san_val = seq(&[&tlv(0x86, spiffe_uri.as_bytes())]);
        let san_ext = seq(&[&tlv(0x06, &[0x55, 0x1d, 0x11]), &tlv(0x04, &san_val)]);
        let eku_val = seq(&[
            &tlv(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]), // serverAuth
            &tlv(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02]), // clientAuth
        ]);
        let eku_ext = seq(&[&tlv(0x06, &[0x55, 0x1d, 0x25]), &tlv(0x04, &eku_val)]);
        let leaf_bc_val = seq(&[]); // CA=FALSE (DEFAULT FALSE)
        let leaf_bc_ext = seq(&[
            &tlv(0x06, &[0x55, 0x1d, 0x13]),
            &tlv(0x01, &[0xff]),
            &tlv(0x04, &leaf_bc_val),
        ]);
        let leaf_ku = seq(&[
            &tlv(0x06, &[0x55, 0x1d, 0x0f]),
            &tlv(0x01, &[0xff]),
            &tlv(0x04, &tlv(0x03, &[0x07, 0x80])), // digitalSignature
        ]);
        let leaf_exts = tlv(0xa3, &seq(&[&leaf_bc_ext, &leaf_ku, &eku_ext, &san_ext]));
        let leaf_name = rdn_cn("svid");
        let leaf_tbs = seq(&[
            &tlv(0xa0, &tlv(0x02, &[0x02])),
            &tlv(0x02, &[serial]),
            &alg_ed25519,
            &ca_name,
            &validity,
            &leaf_name,
            &leaf_spki,
            &leaf_exts,
        ]);
        let leaf_sig = ca_key.sign(&leaf_tbs);
        let mut leaf_sig_bits = vec![0u8];
        leaf_sig_bits.extend_from_slice(&leaf_sig.to_bytes());
        let leaf_der_bytes = seq(&[&leaf_tbs, &alg_ed25519, &tlv(0x03, &leaf_sig_bits)]);
        let leaf_der = CertificateDer::from(leaf_der_bytes.clone());

        // RFC 8410 Ed25519 PKCS#8 v1 wrapper
        let mut pkcs8 = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        pkcs8.extend_from_slice(&leaf_key.to_bytes());
        let signing_key = any_supported_type(&PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            pkcs8.clone(),
        )))
        .unwrap();

        let mut roots = RootCertStore::empty();
        roots.add(ca_der).unwrap();

        GeneratedSvidMaterials {
            snapshot: SvidSnapshot {
                spiffe_id: SpiffeId::parse(spiffe_uri).unwrap(),
                certified_key: Arc::new(CertifiedKey::new(vec![leaf_der], signing_key)),
                roots: Arc::new(roots),
            },
            leaf_der: leaf_der_bytes,
            ca_der: ca_der_bytes,
            pkcs8_key_der: pkcs8,
        }
    }

    fn write_file_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp_path, bytes)
            .with_context(|| format!("Writing {}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(mode))
                .with_context(|| format!("Setting permissions on {}", tmp_path.display()))?;
        }
        std::fs::rename(&tmp_path, path)
            .with_context(|| format!("Renaming {} to {}", tmp_path.display(), path.display()))?;
        Ok(())
    }

    /// Provision (or reuse) a dev/test Ed25519 internal loopback mTLS PKI bundle under `pki_dir`
    /// (`ca.crt`, `core.{crt,key}`, `share.{crt,key}`, `workspace.{crt,key}`).
    pub fn ensure_dev_internal_pki(
        pki_dir: &Path,
        site_id: &str,
        trust_domain: &str,
    ) -> Result<()> {
        let ca_crt_path = pki_dir.join("ca.crt");
        let core_crt = pki_dir.join("core.crt");
        let share_crt = pki_dir.join("share.crt");
        let workspace_crt = pki_dir.join("workspace.crt");
        if ca_crt_path.is_file()
            && core_crt.is_file()
            && share_crt.is_file()
            && workspace_crt.is_file()
        {
            // Verify existing core leaf matches site_id & trust_domain; regenerate if different site.
            if let Ok(snap) = load_pem_snapshot(&core_crt, &pki_dir.join("core.key"), &ca_crt_path)
                && snap.spiffe_id.trust_domain() == trust_domain
                && snap
                    .spiffe_id
                    .internal_service_in(site_id, &["core"])
                    .is_some()
            {
                return Ok(());
            }
        }
        std::fs::create_dir_all(pki_dir)
            .with_context(|| format!("Creating internal PKI directory {}", pki_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(pki_dir, std::fs::Permissions::from_mode(0o700));
        }
        let mut ca_seed = [0u8; 32];
        rand::fill(&mut ca_seed);
        let ca_key = SigningKey::from_bytes(&ca_seed);
        let ca_cn = format!("chobits-internal-{site_id}");

        let services = [("core", 2u8), ("share", 3u8), ("workspace", 4u8)];
        let mut ca_pem_written = false;
        for (svc, serial) in services {
            let mut leaf_seed = [0u8; 32];
            rand::fill(&mut leaf_seed);
            let leaf_key = SigningKey::from_bytes(&leaf_seed);
            let uri = format!("spiffe://{trust_domain}/internal/{site_id}/{svc}");
            let mat = make_ca_and_svid_materials(&ca_key, &ca_cn, &leaf_key, &uri, serial);
            if !ca_pem_written {
                let ca_pem = der_to_pem("CERTIFICATE", &mat.ca_der);
                write_file_mode(&ca_crt_path, ca_pem.as_bytes(), 0o644)?;
                ca_pem_written = true;
            }
            let cert_pem = der_to_pem("CERTIFICATE", &mat.leaf_der);
            let key_pem = Zeroizing::new(der_to_pem("PRIVATE KEY", &mat.pkcs8_key_der));
            write_file_mode(
                &pki_dir.join(format!("{svc}.crt")),
                cert_pem.as_bytes(),
                0o644,
            )?;
            write_file_mode(
                &pki_dir.join(format!("{svc}.key")),
                key_pem.as_bytes(),
                0o600,
            )?;
        }
        Ok(())
    }

    /// Generate an in-memory internal PKI bundle `(core, share, workspace)` for split-process tests.
    pub fn generate_in_memory_internal_bundle(
        site_id: &str,
        trust_domain: &str,
    ) -> (
        InternalMtlsMaterial,
        InternalMtlsMaterial,
        InternalMtlsMaterial,
    ) {
        let mut ca_seed = [0u8; 32];
        rand::fill(&mut ca_seed);
        let ca_key = SigningKey::from_bytes(&ca_seed);
        let ca_cn = format!("chobits-internal-{site_id}");
        let mk = |svc: &str, serial: u8| {
            let mut leaf_seed = [0u8; 32];
            rand::fill(&mut leaf_seed);
            let leaf_key = SigningKey::from_bytes(&leaf_seed);
            let uri = format!("spiffe://{trust_domain}/internal/{site_id}/{svc}");
            let mat = make_ca_and_svid_materials(&ca_key, &ca_cn, &leaf_key, &uri, serial);
            InternalMtlsMaterial {
                svid: SpiffeSvidSource::from_snapshot(mat.snapshot),
                trust_domain: trust_domain.to_owned(),
            }
        };
        (mk("core", 2), mk("share", 3), mk("workspace", 4))
    }

    /// Resolve the selected role's credentials without creating a development PKI.
    fn configured_identity(
        ca: Option<&Path>,
        cert: Option<&Path>,
        key: Option<&Path>,
    ) -> Result<Option<Arc<SpiffeSvidSource>>> {
        if let Some(dir) = std::env::var_os("CREDENTIALS_DIRECTORY") {
            let dir = PathBuf::from(dir);
            let files = [
                "internal-mtls-ca",
                "internal-mtls-cert",
                "internal-mtls-key",
            ]
            .map(|name| dir.join(name));
            if files.iter().any(|file| file.is_file()) {
                let [ca, cert, key] = files;
                return SpiffeSvidSource::from_pem_files(cert, key, ca).map(Some);
            }
        }
        match (ca, cert, key) {
            (None, None, None) => Ok(None),
            (Some(ca), Some(cert), Some(key)) => {
                SpiffeSvidSource::from_pem_files(cert, key, ca).map(Some)
            }
            _ => bail!("Missing CA, certificate or key for the selected service in site.internal"),
        }
    }

    /// Check credentials without creating files. Prefer the systemd identity,
    /// then explicit files, then the role's SPIFFE workload identity.
    pub fn configured_internal_mtls(
        settings: &crate::config::ResolvedInternalSettings,
        site_id: &str,
        service: &str,
        transport: &SpiffeTransport,
    ) -> Result<Option<InternalMtlsMaterial>> {
        let (cert, key) = settings.cert_and_key_for(service);
        let Some(svid) = configured_identity(settings.ca_cert_file.as_deref(), cert, key)?
            .or_else(|| transport.svid.clone())
        else {
            return Ok(None);
        };
        let identity = svid.current_spiffe_id();
        let trust_domain = settings
            .trust_domain
            .clone()
            .unwrap_or_else(|| identity.trust_domain().to_owned());
        anyhow::ensure!(
            identity.internal_service_or_spiffe_in(
                std::slice::from_ref(&trust_domain),
                site_id,
                &[service]
            ) == Some(service),
            "Internal TLS identity {} does not match site {site_id} role {service}",
            identity.as_str()
        );
        Ok(Some(InternalMtlsMaterial { svid, trust_domain }))
    }

    /// Provision shared development credentials only when running a service
    /// without a configured identity.
    pub fn load_or_provision_internal_mtls(
        settings: &crate::config::ResolvedInternalSettings,
        site_id: &str,
        service: &str,
        transport: &SpiffeTransport,
        state_dir: &Path,
    ) -> Result<InternalMtlsMaterial> {
        if let Some(identity) = configured_internal_mtls(settings, site_id, service, transport)? {
            return Ok(identity);
        }
        let td = settings.trust_domain.as_deref().unwrap_or("chobits.local");
        let pki_dir = state_dir.join("internal-pki");
        ensure_dev_internal_pki(&pki_dir, site_id, td)?;
        let svid = SpiffeSvidSource::from_pem_files(
            pki_dir.join(format!("{service}.crt")),
            pki_dir.join(format!("{service}.key")),
            pki_dir.join("ca.crt"),
        )?;
        Ok(InternalMtlsMaterial {
            svid,
            trust_domain: td.to_owned(),
        })
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::internal_pki::{GeneratedSvidMaterials, make_ca_and_svid_materials};
    use super::*;
    use ed25519_dalek::SigningKey;

    pub type TestCaAndSvid = GeneratedSvidMaterials;

    pub fn make_test_ca_and_svid_materials(
        ca_key: &SigningKey,
        ca_cn: &str,
        leaf_key: &SigningKey,
        spiffe_uri: &str,
        serial: u8,
    ) -> TestCaAndSvid {
        make_ca_and_svid_materials(ca_key, ca_cn, leaf_key, spiffe_uri, serial)
    }

    pub fn make_test_ca_and_svid(
        ca_key: &SigningKey,
        ca_cn: &str,
        leaf_key: &SigningKey,
        spiffe_uri: &str,
        serial: u8,
    ) -> SvidSnapshot {
        make_ca_and_svid_materials(ca_key, ca_cn, leaf_key, spiffe_uri, serial).snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{make_test_ca_and_svid, make_test_ca_and_svid_materials};
    use super::*;
    use axum::{Extension, Json, routing::get};
    use ed25519_dalek::SigningKey;
    use serde_json::json;

    #[test]
    fn spiffe_id_parses_sites_and_workers_strictly() {
        let site = SpiffeId::parse("spiffe://chobits.internal/site/site-a").unwrap();
        assert_eq!(site.trust_domain(), "chobits.internal");
        assert_eq!(site.path(), "/site/site-a");
        assert_eq!(
            site.site_id_in(&["chobits.internal".into()]),
            Some("site-a")
        );
        assert_eq!(site.site_id_in(&["other.internal".into()]), None);
        assert_eq!(site.site_id_in(&[]), None);

        let worker =
            SpiffeId::parse("spiffe://chobits.internal/worker/site-a/codex-deploy").unwrap();
        assert_eq!(
            worker.worker_in(&["chobits.internal".into()], "site-a"),
            Some("codex-deploy")
        );
        assert_eq!(
            worker.worker_in(&["chobits.internal".into()], "site-b"),
            None
        );
        assert!(SpiffeId::parse("https://chobits.internal/site/site-a").is_err());
        assert!(SpiffeId::parse("spiffe://chobits.internal/site/site-a/extra").is_ok());
        assert_eq!(
            SpiffeId::parse("spiffe://chobits.internal/site/site-a/extra")
                .unwrap()
                .site_id_in(&["chobits.internal".into()]),
            None
        );
    }

    #[test]
    fn der_extractor_reads_spiffe_uri_san_from_generated_svid() {
        let ca = SigningKey::from_bytes(&[1u8; 32]);
        let leaf = SigningKey::from_bytes(&[2u8; 32]);
        let snap = make_test_ca_and_svid(
            &ca,
            "TestCA",
            &leaf,
            "spiffe://chobits.internal/site/site-a",
            2,
        );
        let parsed = extract_spiffe_id_from_der(snap.certified_key.cert[0].as_ref()).unwrap();
        assert_eq!(parsed.as_str(), "spiffe://chobits.internal/site/site-a");
    }

    #[tokio::test]
    async fn spiffe_mtls_pins_server_path_and_extracts_peer_id() {
        let ca = SigningKey::from_bytes(&[11u8; 32]);
        let srv_snap = make_test_ca_and_svid(
            &ca,
            "TestCA",
            &SigningKey::from_bytes(&[12u8; 32]),
            "spiffe://chobits.internal/site/site-b",
            2,
        );
        let cli_snap = make_test_ca_and_svid(
            &ca,
            "TestCA",
            &SigningKey::from_bytes(&[13u8; 32]),
            "spiffe://chobits.internal/site/site-a",
            3,
        );
        let srv_source = SpiffeSvidSource::from_snapshot(srv_snap);
        let cli_source = SpiffeSvidSource::from_snapshot(cli_snap);

        let router = Router::new().route(
            "/whoami",
            get(|Extension(peer): Extension<PeerSpiffeId>| async move {
                Json(json!({ "peer": peer.0.as_str() }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = spawn_axum_with_spiffe_mtls(
            listener,
            router,
            srv_source,
            vec!["chobits.internal".into()],
            true,
        )
        .unwrap();

        // Pinned server path matches: succeeds and server sees client SPIFFE ID.
        let good_client = build_reqwest_client(
            &cli_source,
            vec!["chobits.internal".into()],
            Some("/site/site-b".into()),
            Duration::from_secs(5),
        )
        .unwrap();
        let resp: serde_json::Value = good_client
            .get(format!("https://127.0.0.1:{}/whoami", addr.port()))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["peer"], "spiffe://chobits.internal/site/site-a");

        // Wrong pinned server path: TLS handshake MUST fail!
        let wrong_path_client = build_reqwest_client(
            &cli_source,
            vec!["chobits.internal".into()],
            Some("/site/site-c".into()),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(
            wrong_path_client
                .get(format!("https://127.0.0.1:{}/whoami", addr.port()))
                .send()
                .await
                .is_err()
        );

        server_task.abort();
    }

    #[test]
    fn workload_endpoint_normalization_and_spiffe_crate_material_conversion() {
        assert_eq!(
            normalize_workload_endpoint("/run/spire/agent/public/api.sock").unwrap(),
            "unix:///run/spire/agent/public/api.sock"
        );
        assert_eq!(
            normalize_workload_endpoint("unix:///run/spire/agent/public/api.sock").unwrap(),
            "unix:///run/spire/agent/public/api.sock"
        );
        assert_eq!(
            normalize_workload_endpoint("tcp://127.0.0.1:8081").unwrap(),
            "tcp://127.0.0.1:8081"
        );
        assert!(normalize_workload_endpoint("").is_err());
        assert!(normalize_workload_endpoint("relative/api.sock").is_err());

        let ca = SigningKey::from_bytes(&[21u8; 32]);
        let leaf = SigningKey::from_bytes(&[22u8; 32]);
        let mat = make_test_ca_and_svid_materials(
            &ca,
            "TestCA",
            &leaf,
            "spiffe://chobits.internal/site/site-a",
            2,
        );

        let svid = spiffe::X509Svid::parse_from_der(&mat.leaf_der, &mat.pkcs8_key_der).unwrap();
        let td = spiffe::TrustDomain::try_from("chobits.internal").unwrap();
        let bundle = spiffe::X509Bundle::parse_from_der(td, &mat.ca_der).unwrap();
        let mut bundle_set = spiffe::X509BundleSet::new();
        bundle_set.add_bundle(bundle);

        let converted = snapshot_from_spiffe_materials(&svid, &bundle_set).unwrap();
        assert_eq!(
            converted.spiffe_id.as_str(),
            "spiffe://chobits.internal/site/site-a"
        );
        assert!(!converted.roots.is_empty());
    }
}
