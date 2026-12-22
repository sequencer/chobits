//! HTTP client speaking `/fed/v1/worker/*` to a Chobits site server.

use crate::types::{
    CheckpointResponse, ClaimTurnRequest, ClaimedTurn, HTTP_TIMEOUT_SECS, WorkerError,
    decode_utf8_lossy, encode_checkpoint_json,
};
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use std::time::Duration;

/// Transport interface for `/fed/v1/worker/claim` and `/checkpoint`.
pub trait WorkerApi: Send + Sync {
    /// POST `/fed/v1/worker/claim`. Returns `Ok(None)` on HTTP 204 No Content.
    fn claim(&self, req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError>;

    /// POST `/fed/v1/worker/attempts/{attempt_id}/checkpoint` with exact serialized bytes.
    fn checkpoint(
        &self,
        attempt_id: &str,
        raw_body: &[u8],
    ) -> Result<CheckpointResponse, WorkerError>;
}

/// Blocking HTTP client wrapping `reqwest::blocking::Client`.
#[derive(Debug, Clone)]
pub struct WorkerClient {
    client: Client,
    base_url: String,
    token: Option<String>,
}

impl WorkerClient {
    /// Construct a new `WorkerClient` with an explicit request timeout in seconds.
    pub fn new(
        base_url: impl Into<String>,
        token: Option<String>,
        timeout_secs: u64,
    ) -> Result<Self, WorkerError> {
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .build()
            .map_err(|err| WorkerError::Config(format!("Failed to build HTTP client: {err}")))?;
        Ok(Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token,
        })
    }

    /// Construct a new `WorkerClient` with the default `HTTP_TIMEOUT_SECS` (40s) timeout.
    pub fn default_timeout(
        base_url: impl Into<String>,
        token: Option<String>,
    ) -> Result<Self, WorkerError> {
        Self::new(base_url, token, HTTP_TIMEOUT_SECS)
    }

    /// Return the normalized base server URL (without trailing `/`).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn post_raw(
        &self,
        path: &str,
        body_bytes: &[u8],
        is_claim: bool,
    ) -> Result<(u16, Option<Vec<u8>>), WorkerError> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self
            .client
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .body(body_bytes.to_vec());
        if let Some(tok) = &self.token {
            req = req.header(AUTHORIZATION, format!("Bearer {tok}"));
        }

        let resp = req
            .send()
            .map_err(|err| WorkerError::Transient(format!("POST {path} network error: {err}")))?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().map_err(|err| {
            WorkerError::Transient(format!("POST {path} response read error: {err}"))
        })?;

        if (200..300).contains(&status) {
            if status == 204 {
                return Ok((204, None));
            }
            return Ok((status, Some(bytes.to_vec())));
        }

        let body = decode_utf8_lossy(&bytes);
        match status {
            401 | 403 => Err(WorkerError::AuthFatal(format!(
                "POST {path} authentication failed ({status}): {body}"
            ))),
            409 if is_claim => Err(WorkerError::ClaimConflict(format!(
                "POST {path} conflict ({status}): {body}"
            ))),
            404 | 409 if !is_claim => Err(WorkerError::LeaseTerminated(format!(
                "POST {path} lease terminated ({status}): {body}"
            ))),
            400 | 413 | 422 => Err(WorkerError::Protocol(format!(
                "POST {path} protocol error ({status}): {body}"
            ))),
            _ => Err(WorkerError::Transient(format!(
                "POST {path} transient HTTP error ({status}): {body}"
            ))),
        }
    }
}

impl WorkerApi for WorkerClient {
    fn claim(&self, req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
        let path = "/fed/v1/worker/claim";
        let body_bytes = encode_checkpoint_json(req);
        let (status, maybe_body) = self.post_raw(path, &body_bytes, true)?;
        if status == 204 {
            return Ok(None);
        }
        let Some(bytes) = maybe_body else {
            return Ok(None);
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(None);
        }
        serde_json::from_slice::<ClaimedTurn>(&bytes).map(Some).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })
    }

    fn checkpoint(
        &self,
        attempt_id: &str,
        raw_body: &[u8],
    ) -> Result<CheckpointResponse, WorkerError> {
        let path = format!("/fed/v1/worker/attempts/{attempt_id}/checkpoint");
        let (status, maybe_body) = self.post_raw(&path, raw_body, false)?;
        if status == 204 {
            return Err(WorkerError::Transient(format!(
                "POST {path} empty response body"
            )));
        }
        let Some(bytes) = maybe_body else {
            return Err(WorkerError::Transient(format!(
                "POST {path} empty response body"
            )));
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Err(WorkerError::Transient(format!(
                "POST {path} empty response body"
            )));
        }
        serde_json::from_slice::<CheckpointResponse>(&bytes).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })
    }
}
