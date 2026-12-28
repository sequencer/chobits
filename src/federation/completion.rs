//! Optional Studio phrase completion. Only a site admin can provision the shared
//! credential. No client-provided URL, request headers, or sampling parameters.
use super::types::{Actor, FedError, FedResult};
use super::{EventAudience, FederationEngine};
use axum::{Extension, Json, extract::State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

const ENDPOINT: &str = "https://api.deepseek.com/beta/completions";
const MODELS: &[&str] = &["deepseek-flash", "deepseek-v4-pro"];

pub(super) struct CompletionClient {
    http: reqwest::Client,
    slots: Semaphore,
    recent: Mutex<HashMap<String, Instant>>,
}

impl CompletionClient {
    pub(super) fn new() -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()?,
            slots: Semaphore::new(8),
            recent: Mutex::new(HashMap::new()),
        })
    }

    fn admit(&self, actor: String) -> bool {
        let mut recent = self.recent.lock().unwrap();
        recent.retain(|_, time| time.elapsed() < Duration::from_millis(500));
        if recent.contains_key(&actor) {
            return false;
        }
        recent.insert(actor, Instant::now());
        true
    }

    async fn request(&self, url: &str, model: &str, key: &str, prompt: &str) -> Option<String> {
        let response = self
            .http
            .post(url)
            .bearer_auth(key)
            .json(&json!({
                "model": model, "prompt": prompt, "max_tokens": 16,
                "temperature": 0.2, "stop": ["\n", "\r"]
            }))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body: Value = response.json().await.ok()?;
        let choice = &body["choices"][0];
        if !matches!(choice["finish_reason"].as_str(), Some("stop" | "length")) {
            return None;
        }
        // Preserve leading whitespace for word boundaries. Never insert a new
        // line, an attention request or a slash command from a prediction.
        let text = choice["text"].as_str()?.lines().next()?.trim_end();
        if text.is_empty()
            || text.len() > 256
            || text.contains(['@', '/'])
            || text.chars().any(char::is_control)
            || text.starts_with(prompt)
        {
            return None;
        }
        Some(text.to_owned())
    }
}

impl FederationEngine {
    pub(super) async fn completion_model(&self) -> FedResult<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT model FROM studio_completion_provider WHERE site_id = $1")
                .bind(self.site_id())
                .fetch_optional(self.db.pool())
                .await?,
        )
    }

    fn completion_aad(&self, model: &str) -> String {
        format!("studio-completion:{}:{model}", self.site_id())
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum ProviderChange {
    Enable {
        model: String,
        #[serde(rename = "apiKey")]
        api_key: String,
    },
    Disable,
}

pub(super) async fn configure(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(change): Json<ProviderChange>,
) -> FedResult<Json<Value>> {
    let mut tx = engine.db.begin_write().await?;
    if !engine.is_site_admin_tx(&mut tx, &actor).await? {
        return Err(FedError::Forbidden("Site admin authority required".into()));
    }
    let model = match change {
        ProviderChange::Enable { model, api_key } => {
            let key = Zeroizing::new(api_key);
            let key = key.trim();
            if !MODELS.contains(&model.as_str())
                || key.is_empty()
                || key.len() > 512
                || !key.bytes().all(|b| b.is_ascii_graphic())
            {
                return Err(FedError::BadRequest(
                    "Invalid DeepSeek model or API key".into(),
                ));
            }
            let (ciphertext, nonce) = engine
                .secrets_key
                .encrypt(key.as_bytes(), engine.completion_aad(&model).as_bytes())?;
            sqlx::query("INSERT INTO studio_completion_provider (site_id, model, key_ciphertext, key_nonce)
                VALUES ($1, $2, $3, $4) ON CONFLICT(site_id) DO UPDATE SET
                model=excluded.model, key_ciphertext=excluded.key_ciphertext, key_nonce=excluded.key_nonce")
                .bind(engine.site_id()).bind(&model).bind(ciphertext).bind(nonce)
                .execute(&mut *tx).await?;
            Some(model)
        }
        ProviderChange::Disable => {
            sqlx::query("DELETE FROM studio_completion_provider WHERE site_id = $1")
                .bind(engine.site_id())
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    let status = json!({ "completionModel": model });
    engine.publish_studio_event_with_audience(
        "completion_provider_updated",
        None,
        None,
        &status,
        EventAudience::PublicSite,
    );
    Ok(Json(status))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Continuation {
    prompt: String,
}

pub(super) async fn suggest(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(Continuation { prompt }): Json<Continuation>,
) -> FedResult<Json<Value>> {
    if !actor.is_human || actor.address.site != engine.site_id() {
        return Err(FedError::Forbidden("Local human account required".into()));
    }
    let empty = Json(json!({"suffix": null}));
    if prompt.len() > 2048
        || prompt.chars().count() > 512
        || prompt.trim().chars().count() < 3
        || prompt.chars().any(char::is_control)
        || prompt.contains(['@', '/', '\\', '`', '<', '>', '{', '}', '$', '=', '🔒'])
        || prompt.to_ascii_lowercase().contains("sk-")
    {
        return Ok(empty);
    }
    let client = &engine.completion;
    let Ok(_slot) = client.slots.try_acquire() else {
        return Ok(empty);
    };
    let Some((model, ciphertext, nonce)) = sqlx::query_as::<_, (String, String, String)>(
        "SELECT model, key_ciphertext, key_nonce FROM studio_completion_provider WHERE site_id = $1",
    ).bind(engine.site_id()).fetch_optional(engine.db.pool()).await? else { return Ok(empty) };
    if !client.admit(actor.address.as_canonical()) {
        return Ok(empty);
    }
    let Ok(key) = engine.secrets_key.decrypt(
        &ciphertext,
        &nonce,
        engine.completion_aad(&model).as_bytes(),
    ) else {
        return Ok(empty);
    };
    let Ok(key) = std::str::from_utf8(&key) else {
        return Ok(empty);
    };
    let suffix = client.request(ENDPOINT, &model, key, &prompt).await;
    Ok(Json(json!({ "suffix": suffix })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::SiteConfig;
    use axum::{Router, http::HeaderMap, routing::post};

    #[tokio::test]
    async fn admin_configuration_is_encrypted_and_removable() {
        let engine = FederationEngine::open(
            SiteConfig::builder()
                .site_id("local")
                .endpoint("https://127.0.0.1:8788")
                .database_url(":memory:")
                .worker_token(Some("test-worker-token".into()))
                .build(),
        )
        .await
        .unwrap();
        let admin = engine
            .ensure_human_user("idp", "one", "alice", "Alice")
            .await
            .unwrap();
        let user = engine
            .ensure_human_user("idp", "two", "bob", "Bob")
            .await
            .unwrap();
        sqlx::query("UPDATE users SET is_admin=1 WHERE subject='one'")
            .execute(engine.db.pool())
            .await
            .unwrap();
        let change = |who: &Actor, model: &str| {
            configure(
                State(engine.clone()),
                Extension(who.clone()),
                Json(ProviderChange::Enable {
                    model: model.into(),
                    api_key: "test-credential".into(),
                }),
            )
        };
        let request = |prompt: &str| {
            suggest(
                State(engine.clone()),
                Extension(user.clone()),
                Json(Continuation {
                    prompt: prompt.into(),
                }),
            )
        };
        assert_eq!(request("请检查").await.unwrap().0, json!({"suffix":null}));
        assert!(matches!(
            change(&user, MODELS[0]).await,
            Err(FedError::Forbidden(_))
        ));
        assert!(matches!(
            change(&admin, "unknown").await,
            Err(FedError::BadRequest(_))
        ));
        assert!(engine.completion_model().await.unwrap().is_none());
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;
        let router = crate::federation::http::routes(engine.clone());
        let enable = |subject| {
            Request::patch("/fed/v1/studio/predict/provider")
                .header("content-type", "application/json")
                .header("x-auth-issuer", "idp")
                .header("x-auth-subject", subject)
                .body(Body::from(
                    json!({
                        "action":"enable","model":MODELS[0],"apiKey":"test-credential"
                    })
                    .to_string(),
                ))
                .unwrap()
        };
        assert_eq!(
            router
                .clone()
                .oneshot(enable("two"))
                .await
                .unwrap()
                .status(),
            403
        );
        let response = router.oneshot(enable("one")).await.unwrap();
        assert_eq!(response.status(), 200);
        let status: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(status, json!({"completionModel":"deepseek-flash"}));
        let boot = engine.get_studio_bootstrap(&user).await.unwrap();
        assert_eq!(boot["completionModel"], MODELS[0]);
        assert!(!boot.to_string().contains("test-credential"));
        let (ct, nonce) = sqlx::query_as::<_, (String, String)>(
            "SELECT key_ciphertext,key_nonce FROM studio_completion_provider",
        )
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
        assert_ne!(ct, "test-credential");
        assert_eq!(
            &**engine
                .secrets_key
                .decrypt(&ct, &nonce, engine.completion_aad(MODELS[0]).as_bytes())
                .unwrap(),
            b"test-credential"
        );
        assert_eq!(
            request("/secret hello").await.unwrap().0,
            json!({"suffix":null})
        );
        let disable = |who: &Actor| {
            configure(
                State(engine.clone()),
                Extension(who.clone()),
                Json(ProviderChange::Disable),
            )
        };
        assert!(matches!(disable(&user).await, Err(FedError::Forbidden(_))));
        assert_eq!(
            disable(&admin).await.unwrap().0,
            json!({"completionModel":null})
        );
        assert!(engine.completion_model().await.unwrap().is_none());
        assert_eq!(request("请检查").await.unwrap().0, json!({"suffix":null}));
    }

    #[tokio::test]
    async fn fim_uses_bounded_plain_text_and_ignores_provider_failures() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/completions", listener.local_addr().unwrap());
        let router = Router::new().route(
            "/completions",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer test-key");
                assert_eq!(body["max_tokens"], 16);
                assert_eq!(body["model"], "deepseek-flash");
                assert!(body.get("messages").is_none());
                let text = if body["prompt"] == "请检查数据库" {
                    "连接\nignored"
                } else {
                    "@someone"
                };
                Json(json!({"choices":[{"finish_reason":"stop","text":text}]}))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = CompletionClient::new().unwrap();
        assert!(client.admit("user".into()));
        assert!(!client.admit("user".into()));
        assert!(client.admit("other".into()));
        assert_eq!(
            client
                .request(&url, MODELS[0], "test-key", "请检查数据库")
                .await
                .as_deref(),
            Some("连接")
        );
        assert!(
            client
                .request(&url, MODELS[0], "test-key", "another prompt")
                .await
                .is_none()
        );
        assert!(
            client
                .request(
                    &format!("{url}/missing"),
                    MODELS[0],
                    "test-key",
                    "another prompt"
                )
                .await
                .is_none()
        );
        task.abort();
    }
}
