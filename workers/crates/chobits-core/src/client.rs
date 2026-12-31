//! HTTP client speaking `/worker/v1/*` to a Chobits site server.

use crate::types::{
    AccountControlPollRequest, AccountControlPollResponse, BatchBalanceReportRequest,
    BatchBalanceReportResponse, CheckpointResponse, ClaimTurnRequest, ClaimedTurn,
    HTTP_TIMEOUT_SECS, HarnessModelsReportRequest, HarnessModelsReportResponse, LoginCompleteAck,
    LoginCompletePayload, LoginSnapshotAck, LoginSnapshotPayload, LogoutSlotAckPayload,
    LogoutSlotAckResponse, WorkerError, decode_utf8_lossy, encode_checkpoint_json,
};
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use std::time::Duration;

/// Transport interface for `/worker/v1/claim` and `/checkpoint`.
pub trait WorkerApi: Send + Sync {
    /// POST `/worker/v1/claim`. Returns `Ok(None)` on HTTP 204 No Content.
    fn claim(&self, req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError>;

    /// POST `/worker/v1/attempts/{attempt_id}/checkpoint` with exact serialized bytes.
    fn checkpoint(
        &self,
        attempt_id: &str,
        raw_body: &[u8],
    ) -> Result<CheckpointResponse, WorkerError>;

    /// POST `/worker/v1/accounts/poll`. Returns `Ok(None)` when the endpoint returns 404 (unsupported).
    fn poll_account_commands(
        &self,
        _req: &AccountControlPollRequest,
    ) -> Result<Option<AccountControlPollResponse>, WorkerError> {
        Ok(None)
    }

    /// POST `/worker/v1/accounts/login/{login_id}/snapshot`.
    fn post_login_snapshot(
        &self,
        _login_id: &str,
        _payload: &LoginSnapshotPayload,
    ) -> Result<LoginSnapshotAck, WorkerError> {
        Ok(LoginSnapshotAck::default())
    }

    /// POST `/worker/v1/accounts/login/{login_id}/complete`.
    fn post_login_complete(
        &self,
        _login_id: &str,
        payload: &LoginCompletePayload,
    ) -> Result<LoginCompleteAck, WorkerError> {
        Ok(LoginCompleteAck {
            ok: true,
            committed_slot_id: Some(payload.target_slot_id.clone()),
            discard_slot_dir: false,
        })
    }

    /// POST `/worker/v1/accounts/logout/{slot_id}/ack`.
    fn post_logout_ack(
        &self,
        _slot_id: &str,
        _payload: &LogoutSlotAckPayload,
    ) -> Result<LogoutSlotAckResponse, WorkerError> {
        Ok(LogoutSlotAckResponse { ok: true })
    }

    /// POST `/worker/v1/accounts/balance`.
    fn report_slot_balances(
        &self,
        _req: &BatchBalanceReportRequest,
    ) -> Result<BatchBalanceReportResponse, WorkerError> {
        Ok(BatchBalanceReportResponse::default())
    }

    fn report_resources(&self, _report: &crate::types::ResourceReport) -> Result<(), WorkerError> {
        Ok(())
    }

    /// POST `/worker/v1/models`.
    fn report_harness_models(
        &self,
        _req: &HarnessModelsReportRequest,
    ) -> Result<HarnessModelsReportResponse, WorkerError> {
        Ok(HarnessModelsReportResponse::default())
    }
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

    /// Optional worker endpoints can be missing on older servers (HTTP 404).
    fn post_optional_json(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<(u16, Option<Vec<u8>>), WorkerError> {
        let url = format!("{}{path}", self.base_url);
        let body_bytes = serde_json::to_vec(body)
            .map_err(|err| WorkerError::Protocol(format!("POST {path} serialization failed: {err}")))?;
        let mut req = self
            .client
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .body(body_bytes);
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

        if status == 404 || status == 204 {
            return Ok((status, None));
        }
        if (200..300).contains(&status) {
            return Ok((status, Some(bytes.to_vec())));
        }

        let body = decode_utf8_lossy(&bytes);
        match status {
            401 | 403 => Err(WorkerError::AuthFatal(format!(
                "POST {path} authentication failed ({status}): {body}"
            ))),
            400 | 413 | 422 => Err(WorkerError::Protocol(format!(
                "POST {path} protocol error ({status}): {body}"
            ))),
            _ => Err(WorkerError::Transient(format!(
                "POST {path} transient HTTP error ({status}): {body}"
            ))),
        }
    }

    pub fn poll_account_commands(
        &self,
        req: &AccountControlPollRequest,
    ) -> Result<Option<AccountControlPollResponse>, WorkerError> {
        <Self as WorkerApi>::poll_account_commands(self, req)
    }

    pub fn post_login_snapshot(
        &self,
        login_id: &str,
        payload: &LoginSnapshotPayload,
    ) -> Result<LoginSnapshotAck, WorkerError> {
        <Self as WorkerApi>::post_login_snapshot(self, login_id, payload)
    }

    pub fn post_login_complete(
        &self,
        login_id: &str,
        payload: &LoginCompletePayload,
    ) -> Result<LoginCompleteAck, WorkerError> {
        <Self as WorkerApi>::post_login_complete(self, login_id, payload)
    }

    pub fn post_logout_ack(
        &self,
        slot_id: &str,
        payload: &LogoutSlotAckPayload,
    ) -> Result<LogoutSlotAckResponse, WorkerError> {
        <Self as WorkerApi>::post_logout_ack(self, slot_id, payload)
    }

    pub fn report_slot_balances(
        &self,
        req: &BatchBalanceReportRequest,
    ) -> Result<BatchBalanceReportResponse, WorkerError> {
        <Self as WorkerApi>::report_slot_balances(self, req)
    }

    pub fn report_harness_models(
        &self,
        req: &HarnessModelsReportRequest,
    ) -> Result<HarnessModelsReportResponse, WorkerError> {
        <Self as WorkerApi>::report_harness_models(self, req)
    }
}

impl WorkerApi for WorkerClient {
    fn claim(&self, req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
        let path = "/worker/v1/claim";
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
        let claimed = serde_json::from_slice::<ClaimedTurn>(&bytes).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })?;
        claimed.thread.validate()?;
        Ok(Some(claimed))
    }

    fn checkpoint(
        &self,
        attempt_id: &str,
        raw_body: &[u8],
    ) -> Result<CheckpointResponse, WorkerError> {
        let path = format!("/worker/v1/attempts/{attempt_id}/checkpoint");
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

    fn poll_account_commands(
        &self,
        req: &AccountControlPollRequest,
    ) -> Result<Option<AccountControlPollResponse>, WorkerError> {
        let path = "/worker/v1/accounts/poll";
        let (status, maybe_body) = self.post_optional_json(path, req)?;
        if status == 404 {
            return Ok(None);
        }
        if status == 204 {
            return Ok(Some(AccountControlPollResponse::default()));
        }
        let Some(bytes) = maybe_body else {
            return Ok(Some(AccountControlPollResponse::default()));
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(Some(AccountControlPollResponse::default()));
        }
        serde_json::from_slice::<AccountControlPollResponse>(&bytes)
            .map(Some)
            .map_err(|err| {
                WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
            })
    }

    fn post_login_snapshot(
        &self,
        login_id: &str,
        payload: &LoginSnapshotPayload,
    ) -> Result<LoginSnapshotAck, WorkerError> {
        let path = format!("/worker/v1/accounts/login/{login_id}/snapshot");
        let (status, maybe_body) = self.post_optional_json(&path, payload)?;
        if status == 404 {
            return Ok(LoginSnapshotAck {
                cancel_requested: true,
            });
        }
        let Some(bytes) = maybe_body else {
            return Ok(LoginSnapshotAck::default());
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(LoginSnapshotAck::default());
        }
        serde_json::from_slice::<LoginSnapshotAck>(&bytes).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })
    }

    fn post_login_complete(
        &self,
        login_id: &str,
        payload: &LoginCompletePayload,
    ) -> Result<LoginCompleteAck, WorkerError> {
        let path = format!("/worker/v1/accounts/login/{login_id}/complete");
        let (status, maybe_body) = self.post_optional_json(&path, payload)?;
        if status == 404 || status == 204 {
            return Ok(LoginCompleteAck::default());
        }
        let Some(bytes) = maybe_body else {
            return Ok(LoginCompleteAck::default());
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(LoginCompleteAck::default());
        }
        serde_json::from_slice::<LoginCompleteAck>(&bytes).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })
    }

    fn post_logout_ack(
        &self,
        slot_id: &str,
        payload: &LogoutSlotAckPayload,
    ) -> Result<LogoutSlotAckResponse, WorkerError> {
        let path = format!("/worker/v1/accounts/logout/{slot_id}/ack");
        let (status, maybe_body) = self.post_optional_json(&path, payload)?;
        if status == 404 || status == 204 {
            return Ok(LogoutSlotAckResponse::default());
        }
        let Some(bytes) = maybe_body else {
            return Ok(LogoutSlotAckResponse::default());
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(LogoutSlotAckResponse::default());
        }
        serde_json::from_slice::<LogoutSlotAckResponse>(&bytes).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })
    }

    fn report_slot_balances(
        &self,
        req: &BatchBalanceReportRequest,
    ) -> Result<BatchBalanceReportResponse, WorkerError> {
        let path = "/worker/v1/accounts/balance";
        let (status, maybe_body) = self.post_optional_json(path, req)?;
        if status == 404 || status == 204 {
            return Ok(BatchBalanceReportResponse::default());
        }
        let Some(bytes) = maybe_body else {
            return Ok(BatchBalanceReportResponse::default());
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(BatchBalanceReportResponse::default());
        }
        serde_json::from_slice::<BatchBalanceReportResponse>(&bytes).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })
    }

    fn report_resources(&self, report: &crate::types::ResourceReport) -> Result<(), WorkerError> {
        self.post_optional_json("/worker/v1/resources", report)?;
        Ok(())
    }

    fn report_harness_models(
        &self,
        req: &HarnessModelsReportRequest,
    ) -> Result<HarnessModelsReportResponse, WorkerError> {
        let path = "/worker/v1/models";
        let (status, maybe_body) = self.post_optional_json(path, req)?;
        if status == 404 || status == 204 {
            return Ok(HarnessModelsReportResponse::default());
        }
        let Some(bytes) = maybe_body else {
            return Ok(HarnessModelsReportResponse::default());
        };
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(HarnessModelsReportResponse::default());
        }
        serde_json::from_slice::<HarnessModelsReportResponse>(&bytes).map_err(|err| {
            WorkerError::Transient(format!("POST {path} invalid JSON response: {err}"))
        })
    }
}
