use super::{Settings, TextSetting};
use crate::openbao::{BaoExecConfig, OpenBaoClientConfig};
use anyhow::{Context, Result, ensure};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use zeroize::Zeroizing;

pub struct McpSettings {
    pub listen_addr: SocketAddr,
    pub(crate) client: OpenBaoClientConfig,
    pub(crate) allowed_prefixes: Vec<String>,
    pub(crate) exec_cfg: BaoExecConfig,
    pub(crate) auth_token: Option<Zeroizing<String>>,
    pub(crate) caller_id: Option<String>,
}

pub struct GateSettings {
    pub listen_addr: SocketAddr,
    pub audit_addr: Option<SocketAddr>,
    pub plaintext: bool,
    pub(crate) public_url: Option<String>,
    pub(crate) im_webhook_url: Option<String>,
    pub(crate) decision_token: Option<Zeroizing<String>>,
    pub(crate) audit_token: Option<Zeroizing<String>>,
    pub(crate) client: OpenBaoClientConfig,
}

impl Settings {
    fn bao_client(&self, url: &str, token: Option<Zeroizing<String>>) -> OpenBaoClientConfig {
        OpenBaoClientConfig {
            url: url.trim().trim_end_matches('/').to_owned(),
            cert_role: self.openbao.cert_role.trimmed_string(),
            static_token: token,
            ca_cert_path: self.openbao.ca_cert.trimmed().map(PathBuf::from),
            bao_spiffe_path: self.openbao.spiffe_path.trimmed_string(),
            gate_context_url: None,
            gate_spiffe_path: None,
            gate_decision_token: None,
            approval_timeout: Duration::from_secs(180),
            poll_interval: Duration::from_millis(250),
        }
    }

    pub fn bao_mcp(&self) -> Result<McpSettings> {
        let listen_addr = self
            .openbao
            .mcp
            .listen_addr
            .addr("127.0.0.1:8792", "CHOBITS_BAO_MCP_LISTEN_ADDR")?;
        let auth_token = self.openbao.mcp.token.secret();
        ensure!(
            listen_addr.ip().is_loopback()
                || (self.openbao.mcp.allow_non_loopback.unwrap_or(false) && auth_token.is_some()),
            "Non-loopback CHOBITS_BAO_MCP_LISTEN_ADDR ({listen_addr}) requires both CHOBITS_BAO_MCP_ALLOW_NON_LOOPBACK=1 and CHOBITS_BAO_MCP_TOKEN"
        );
        let url = self
            .openbao
            .url
            .trimmed()
            .filter(|s| !s.trim_end_matches('/').is_empty())
            .context("CHOBITS_BAO_URL must be set for chobits-bao-mcp")?;
        let base = self.bao_client(url, self.openbao.token.secret());
        let client = OpenBaoClientConfig {
            gate_context_url: self
                .openbao
                .gate
                .url
                .trimmed()
                .map(|s| s.trim_end_matches('/'))
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            gate_spiffe_path: Some(
                self.openbao
                    .gate
                    .spiffe_path
                    .trimmed()
                    .unwrap_or("/bao-gate")
                    .to_owned(),
            ),
            gate_decision_token: self.openbao.gate.client_token.secret(),
            approval_timeout: self
                .openbao
                .approval_timeout_secs
                .map(Duration::from_secs)
                .unwrap_or(base.approval_timeout),
            ..base
        };
        let sandbox = self.sandbox();
        let defaults = BaoExecConfig::default();
        let exec_cfg = BaoExecConfig {
            bwrap_bin: sandbox.bwrap_bin,
            sandbox_mask_paths: sandbox.mask_paths,
            command_timeout: self
                .openbao
                .mcp
                .command_timeout_secs
                .filter(|&secs| secs > 0)
                .map(Duration::from_secs)
                .unwrap_or(defaults.command_timeout),
            ..defaults
        };
        Ok(McpSettings {
            listen_addr,
            client,
            allowed_prefixes: self
                .openbao
                .allowed_prefixes
                .clone()
                .unwrap_or_else(|| vec!["secret/data/".into()]),
            exec_cfg,
            auth_token,
            caller_id: self.openbao.mcp.caller_id.trimmed_string(),
        })
    }

    pub fn bao_gate(&self) -> Result<GateSettings> {
        let listen_addr = self
            .openbao
            .gate
            .listen_addr
            .addr("127.0.0.1:8790", "CHOBITS_BAO_GATE_LISTEN_ADDR")?;
        let audit_addr = self
            .openbao
            .gate
            .audit_listen_addr
            .trimmed()
            .map(str::parse::<SocketAddr>)
            .transpose()
            .context("Invalid CHOBITS_BAO_GATE_AUDIT_LISTEN_ADDR")?;
        ensure!(
            audit_addr.is_none_or(|a| a.ip().is_loopback()),
            "CHOBITS_BAO_GATE_AUDIT_LISTEN_ADDR must be loopback"
        );
        Ok(GateSettings {
            listen_addr,
            audit_addr,
            plaintext: self.openbao.gate.plaintext.unwrap_or(false),
            public_url: self.openbao.gate.public_url.clone(),
            im_webhook_url: self.openbao.gate.im_webhook_url.trimmed_string(),
            decision_token: self.openbao.gate.decision_token.secret(),
            audit_token: self.openbao.gate.audit_token.secret(),
            client: self.bao_client(
                self.openbao
                    .url
                    .as_deref()
                    .unwrap_or("https://127.0.0.1:8200"),
                self.openbao.gate.approver_token.secret(),
            ),
        })
    }
}
