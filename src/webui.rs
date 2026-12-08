//! Embedded browser console routes (`/`, `/index.html`) and local worker status API (`/fed/v1/local/workers`).

use crate::supervisor::WorkerSupervisorView;
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header::CONTENT_TYPE},
    response::IntoResponse,
    routing::get,
};

pub const EMBEDDED_INDEX_HTML: &str = include_str!("../webui/index.html");

pub fn local_console_routes(workers: WorkerSupervisorView, serve_embedded_ui: bool) -> Router {
    let mut router = Router::new()
        .route("/fed/v1/local/workers", get(list_local_workers))
        .with_state(workers);
    if serve_embedded_ui {
        router = router
            .route("/", get(serve_index))
            .route("/index.html", get(serve_index));
    }
    router
}

async fn list_local_workers(State(workers): State<WorkerSupervisorView>) -> impl IntoResponse {
    Json(workers.snapshot().await)
}

async fn serve_index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(CONTENT_TYPE, "text/html; charset=utf-8")],
        EMBEDDED_INDEX_HTML,
    )
}
