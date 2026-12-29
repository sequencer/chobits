//! Test-only injection of local services for single-process engine fixtures.
use aigis::workspace_service::LocalWorkspaceService;
use babylon::{
    blobs::{BlobStorageConfig, BlobStore},
    share_service::LocalShareService,
};
use chobits::federation::{
    FederationEngine, SiteConfig,
    service_boundaries::{ShareService, WorkspaceService},
};
use std::sync::Arc;

pub async fn open(config: SiteConfig) -> anyhow::Result<FederationEngine> {
    let memory = matches!(config.database_url.as_str(), ":memory:" | "sqlite::memory:");
    let storage = if memory {
        BlobStorageConfig::Memory
    } else {
        BlobStorageConfig::Fs {
            root: config.effective_state_dir().join("blobs"),
        }
    };
    let workspace = LocalWorkspaceService::new_with_auto_create(
        config.effective_workspaces_dir(),
        config.workspaces_dir.is_some() || !memory,
    )?;
    let mut share = LocalShareService::new(BlobStore::from_config(&storage)?);
    if let Some(svid) = config.spiffe_svid.clone() {
        let domains = config.spiffe_trust_domains.clone();
        share = share.with_peer_client(move |req| {
            Ok(chobits::spiffe::build_reqwest_client(
                &svid,
                domains.clone(),
                Some(format!("/site/{}", req.source_site)),
                std::time::Duration::from_secs(30),
            )?)
        });
    }
    workspace.cleanup_abandoned_staging().await;
    share.cleanup_abandoned_staging().await;
    let engine =
        FederationEngine::open_with_services(config, Arc::new(workspace), Arc::new(share)).await?;
    engine.run_coalesced_readiness_probe().await;
    Ok(engine)
}
