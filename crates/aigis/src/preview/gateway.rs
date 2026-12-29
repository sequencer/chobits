use super::*;
use axum::{
    Form,
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;

const COOKIE: &str = "__Host-chobits_preview";

/// Live core authorization callback interface used by the preview gateway.
pub trait PreviewAccessChecker: Send + Sync {
    fn check_access<'a>(
        &'a self,
        actor: &'a Actor,
        thread: &'a ThreadRef,
        plugin_id: Option<&'a str>,
    ) -> BoxFuture<'a, FedResult<()>>;

    fn consume_ticket<'a>(
        &'a self,
        instance_id: &'a str,
        ticket: &'a str,
        actor: &'a Actor,
        thread: &'a ThreadRef,
        plugin_id: &'a str,
    ) -> BoxFuture<'a, FedResult<()>>;

    fn is_shutting_down(&self) -> bool;
}

#[derive(Clone)]
struct GatewayState {
    manager: Arc<PreviewManager>,
    checker: Arc<dyn PreviewAccessChecker>,
}

impl PreviewManager {
    /// Runs a 5-second periodic access sweep that removes revoked instances and immediately
    /// closes upgraded WebSockets via `instance.cancel` drop.
    pub fn gateway_router_with_checker(
        manager: Arc<Self>,
        checker: Arc<dyn PreviewAccessChecker>,
    ) -> Router {
        let supervisor = checker.clone();
        let supervisor_manager = manager.clone();
        tokio::spawn(async move {
            while !supervisor.is_shutting_down() {
                tokio::time::sleep(Duration::from_secs(5)).await;
                for (id, actor, thread, plugin_id) in supervisor_manager.sweep() {
                    if supervisor
                        .check_access(&actor, &thread, Some(&plugin_id))
                        .await
                        .is_err()
                    {
                        supervisor_manager
                            .runtime
                            .lock()
                            .unwrap()
                            .instances
                            .remove(&id);
                    }
                }
            }
            supervisor_manager.runtime.lock().unwrap().instances.clear();
        });
        Router::new()
            .route(
                "/__chobits/session",
                post(redeem).layer(DefaultBodyLimit::max(256)),
            )
            .fallback(forward)
            .with_state(GatewayState { manager, checker })
    }

    /// Extract the 32-hex instance ID from a validated `Host` header (`<32-hex>.<domain>[:port]`).
    pub(crate) fn extract_instance_id<'a>(&self, host_without_port: &'a str) -> Option<&'a str> {
        let lower = host_without_port.trim();
        lower
            .strip_suffix(&self.domain)?
            .strip_suffix('.')
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    fn host_id<'a>(&self, headers: &'a HeaderMap) -> FedResult<&'a str> {
        let raw = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .ok_or_else(missing)?;
        let host = raw.split(':').next().unwrap_or(raw);
        self.extract_instance_id(host).ok_or_else(missing)
    }
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

async fn redeem(
    State(gw): State<GatewayState>,
    headers: HeaderMap,
    Form(body): Form<Ticket>,
) -> FedResult<Response> {
    let m = gw.manager.as_ref();
    let id = m.host_id(&headers)?;
    if !headers
        .get(header::ORIGIN)
        .is_some_and(|h| h == m.studio_origin.as_str())
    {
        return Err(missing());
    }
    let (actor, thread, plugin_id, fragment, cookie) = {
        let mut state = m.runtime.lock().unwrap();
        let i = state.instances.get_mut(id).ok_or_else(missing)?;
        if !i
            .tickets
            .remove(&body.ticket)
            .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
        {
            return Err(missing());
        }
        (
            i.actor.clone(),
            i.thread.clone(),
            i.plugin.clone(),
            i.fragment.clone(),
            i.cookie.clone(),
        )
    };
    // Live core check on ticket redemption (`docs/server-spec.md` §8.1).
    if gw
        .checker
        .consume_ticket(id, &body.ticket, &actor, &thread, &plugin_id)
        .await
        .is_err()
    {
        m.runtime.lock().unwrap().instances.remove(id);
        return Err(missing());
    }
    let location = if fragment.is_empty() {
        "/".to_owned()
    } else {
        format!("/#{fragment}")
    };
    let mut response = Redirect::to(&location).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{COOKIE}={cookie}; Path=/; HttpOnly; Secure; SameSite=Strict"
        ))
        .unwrap(),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn sanitize(headers: &mut HeaderMap, upgrade: bool) {
    let names = headers
        .keys()
        .filter(|k| {
            let name = k.as_str();
            matches!(
                name,
                "cookie"
                    | "set-cookie"
                    | "proxy-authorization"
                    | "proxy-authenticate"
                    | "forwarded"
                    | "via"
                    | "keep-alive"
                    | "proxy-connection"
                    | "transfer-encoding"
                    | "te"
                    | "trailer"
                    | "connection"
                    | "upgrade"
                    | "clear-site-data"
                    | "alt-svc"
            ) || name.starts_with("x-auth-")
                || name.starts_with("x-forwarded-")
                || name.starts_with("x-chobits-")
                || name.starts_with("x-accel-")
                || name.starts_with("x-oauth-")
        })
        .cloned()
        .collect::<Vec<_>>();
    for name in names {
        headers.remove(name);
    }
    if upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    }
}

async fn forward(State(gw): State<GatewayState>, mut req: Request) -> FedResult<Response> {
    let m = gw.manager.as_ref();
    let h = req.headers();
    let id = m.host_id(h)?;
    let upgrade = h
        .get(header::UPGRADE)
        .is_some_and(|s| s.as_bytes().eq_ignore_ascii_case(b"websocket"));
    let origin = h.get(header::ORIGIN);
    if (upgrade && origin.is_none())
        || origin.is_some_and(|o| o != m.origin(id).as_str())
        || h.contains_key("service-worker")
        || req.method() == axum::http::Method::CONNECT
        || req.uri().authority().is_some()
    {
        return Err(missing());
    }
    let (actor, thread, plugin_id, socket, mut cancel) = {
        let mut state = m.runtime.lock().unwrap();
        let i = state.instances.get_mut(id).ok_or_else(missing)?;
        let expected = format!("{COOKIE}={}", i.cookie);
        if !h
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|s| s.to_str().ok())
            .flat_map(|s| s.split(';'))
            .any(|part| part.trim() == expected)
        {
            return Err(missing());
        }
        i.accessed = Instant::now();
        (
            i.actor.clone(),
            i.thread.clone(),
            i.plugin.clone(),
            i.process.socket.clone(),
            i.cancel.subscribe(),
        )
    };
    // Live core RPC check on WebSocket upgrade; static HTTP sub-resources rely on immediate
    // core revocation push + 5-second periodic access sweep (`docs/server-spec.md` §8.1).
    if upgrade
        && gw
            .checker
            .check_access(&actor, &thread, Some(&plugin_id))
            .await
            .is_err()
    {
        m.runtime.lock().unwrap().instances.remove(id);
        return Err(missing());
    }
    sanitize(req.headers_mut(), upgrade);
    let client = upgrade.then(|| hyper::upgrade::on(&mut req));
    let proxy = async {
        let stream = UnixStream::connect(socket).await?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            let _ = conn.with_upgrades().await;
        });
        *req.version_mut() = axum::http::Version::HTTP_11;
        let res = sender.send_request(req).await?;
        Ok::<_, anyhow::Error>(res)
    };
    let mut res = tokio::time::timeout(Duration::from_secs(60), proxy)
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| FedError::Unavailable("Preview server unreachable".into()))?;
    let switching = res.status() == StatusCode::SWITCHING_PROTOCOLS;
    if switching {
        let client = client.ok_or_else(missing)?;
        let upstream = hyper::upgrade::on(&mut res);
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.changed() => {},
                _ = async {
                    if let Ok((a, b)) = tokio::try_join!(client, upstream) {
                        let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b)).await;
                    }
                } => {}
            }
        });
    }
    sanitize(res.headers_mut(), switching);
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.headers_mut().append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&format!("frame-ancestors {}", m.studio_origin)).unwrap(),
    );
    Ok(res.map(Body::new))
}
