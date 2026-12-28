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

impl PreviewManager {
    pub fn gateway(&self, engine: FederationEngine) -> Router {
        let supervisor = engine.clone();
        tokio::spawn(async move {
            let m = supervisor.previews.as_ref().unwrap();
            while !supervisor.is_shutting_down() {
                tokio::time::sleep(Duration::from_secs(5)).await;
                for (id, actor, thread) in m.sweep() {
                    if check_access(&supervisor, &actor, &thread).await.is_err() {
                        m.runtime.lock().unwrap().instances.remove(&id);
                    }
                }
            }
            m.runtime.lock().unwrap().instances.clear();
        });
        Router::new()
            .route(
                "/__chobits/session",
                post(redeem).layer(DefaultBodyLimit::max(256)),
            )
            .fallback(forward)
            .with_state(engine)
    }

    fn host_id<'a>(&self, headers: &'a HeaderMap) -> FedResult<&'a str> {
        headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .and_then(|host| host.strip_suffix(&self.domain)?.strip_suffix('.'))
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(missing)
    }
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

async fn redeem(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Form(body): Form<Ticket>,
) -> FedResult<Response> {
    let m = manager(&engine)?;
    let id = m.host_id(&headers)?;
    if !headers
        .get(header::ORIGIN)
        .is_some_and(|h| h == m.studio_origin.as_str())
    {
        return Err(missing());
    }
    let mut state = m.runtime.lock().unwrap();
    let i = state.instances.get_mut(id).ok_or_else(missing)?;
    if !i
        .tickets
        .remove(&body.ticket)
        .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
    {
        return Err(missing());
    }
    let location = if i.fragment.is_empty() {
        "/".to_owned()
    } else {
        format!("/#{}", i.fragment)
    };
    let mut response = Redirect::to(&location).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{COOKIE}={}; Path=/; HttpOnly; Secure; SameSite=Strict",
            i.cookie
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

async fn forward(State(engine): State<FederationEngine>, mut req: Request) -> FedResult<Response> {
    let m = manager(&engine)?;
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
    let (actor, thread, socket, mut cancel) = {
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
            i.process.socket.clone(),
            i.cancel.subscribe(),
        )
    };
    check_access(&engine, &actor, &thread).await?;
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
                _=cancel.changed()=>{},
                _=async {
                    if let Ok((a,b))=tokio::try_join!(client,upstream) {
                        let _=tokio::io::copy_bidirectional(&mut TokioIo::new(a),&mut TokioIo::new(b)).await;
                    }
                }=>{}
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
