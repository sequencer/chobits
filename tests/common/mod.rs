pub mod services;
use chobits::federation::FederationEngine;
use chobits::federation::types::ClaimTurnRequest;
use uuid::Uuid;

/// Make an idle worker visible via the same poll that a connected adapter sends.
pub async fn poll_idle_worker(engine: &FederationEngine, harness: &str) {
    let response = engine
        .claim_turn(ClaimTurnRequest {
            worker_id: format!("test-{harness}"),
            worker_instance_id: Uuid::new_v4(),
            harness: harness.into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap();
    assert!(response.is_none(), "unexpected work during fixture setup");
}
