//! Asks Twitch whether the channel is live, so the home page can show the stream only then.
//! Needs a free Twitch developer app (client id + secret); without one the page falls back to
//! the player's own online/offline events.

use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const TOKEN_URL: &str = "https://id.twitch.tv/oauth2/token";
const API_URL: &str = "https://api.twitch.tv/helix/streams";
/// How long one answer is reused, so many visitors cost Twitch one request a minute.
const ANSWER_FOR: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Cache {
    token: Option<(String, Instant)>,
    answer: Option<(Instant, bool)>,
}

pub struct TwitchClient {
    http: reqwest::Client,
    token_url: String,
    api_url: String,
    client_id: String,
    secret: String,
    pub channel: String,
    cache: Mutex<Cache>,
}

/// True when the Helix "streams" answer lists the channel as live.
pub fn live_from_streams(body: &Value) -> bool {
    body["data"]
        .as_array()
        .map(|streams| streams.iter().any(|s| s["type"] == "live"))
        .unwrap_or(false)
}

impl TwitchClient {
    pub fn new(client_id: String, secret: String, channel: String) -> Self {
        Self::with_urls(
            client_id,
            secret,
            channel,
            TOKEN_URL.to_string(),
            API_URL.to_string(),
        )
    }

    pub fn with_urls(
        client_id: String,
        secret: String,
        channel: String,
        token_url: String,
        api_url: String,
    ) -> Self {
        Self {
            http: reqwest::Client::new(),
            token_url,
            api_url,
            client_id,
            secret,
            channel,
            cache: Mutex::new(Cache::default()),
        }
    }

    async fn new_token(&self) -> Result<(String, Instant), String> {
        let url = reqwest::Url::parse_with_params(
            &self.token_url,
            &[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.secret.as_str()),
                ("grant_type", "client_credentials"),
            ],
        )
        .map_err(|e| format!("bad Twitch token url: {}", e))?;
        let response = self
            .http
            .post(url)
            .send()
            .await
            .map_err(|e| format!("Twitch token request failed: {}", e))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| format!("Twitch token answer unreadable: {}", e))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| format!("Twitch token answer unreadable: {}", e))?;
        if !status.is_success() {
            return Err(format!(
                "Twitch refused the client id/secret ({}): {}",
                status.as_u16(),
                body["message"]
            ));
        }
        let token = body["access_token"]
            .as_str()
            .ok_or("Twitch token answer had no access_token")?;
        let lifetime = body["expires_in"].as_u64().unwrap_or(3600);
        // renew a little early
        let until = Instant::now() + Duration::from_secs(lifetime.saturating_sub(300).max(60));
        Ok((token.to_string(), until))
    }

    async fn ask(&self, token: &str) -> Result<(u16, Value), String> {
        let url = reqwest::Url::parse_with_params(
            &self.api_url,
            &[("user_login", self.channel.as_str())],
        )
        .map_err(|e| format!("bad Twitch url: {}", e))?;
        let response = self
            .http
            .get(url)
            .header("Client-Id", &self.client_id)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("Twitch request failed: {}", e))?;
        let status = response.status().as_u16();
        let body: Value = response
            .text()
            .await
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        Ok((status, body))
    }

    /// Whether the channel is live now. Answers are reused for a minute.
    pub async fn is_live(&self) -> Result<bool, String> {
        let mut cache = self.cache.lock().await;
        if let Some((at, live)) = cache.answer {
            if at.elapsed() < ANSWER_FOR {
                return Ok(live);
            }
        }
        let token = match &cache.token {
            Some((t, until)) if Instant::now() < *until => t.clone(),
            _ => {
                let fresh = self.new_token().await?;
                let t = fresh.0.clone();
                cache.token = Some(fresh);
                t
            }
        };
        let (mut status, mut body) = self.ask(&token).await?;
        if status == 401 {
            // the token was revoked or expired early: get a new one once
            let fresh = self.new_token().await?;
            let t = fresh.0.clone();
            cache.token = Some(fresh);
            (status, body) = self.ask(&t).await?;
        }
        if status != 200 {
            return Err(format!("Twitch answered {}: {}", status, body["message"]));
        }
        let live = live_from_streams(&body);
        cache.answer = Some((Instant::now(), live));
        Ok(live)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn a_live_stream_is_live_and_an_empty_list_is_not() {
        assert!(live_from_streams(
            &json!({"data": [{"type": "live", "user_login": "x"}]})
        ));
        assert!(!live_from_streams(&json!({"data": []})));
        assert!(!live_from_streams(&json!({"data": [{"type": ""}]})));
        assert!(!live_from_streams(&json!({})));
    }

    #[derive(Clone)]
    struct Fake {
        tokens: Arc<AtomicUsize>,
        asks: Arc<AtomicUsize>,
        live: bool,
        reject_first: bool,
    }

    async fn serve(fake: Fake) -> (String, String) {
        async fn token(State(f): State<Fake>) -> Json<Value> {
            let n = f.tokens.fetch_add(1, Ordering::SeqCst);
            Json(json!({"access_token": format!("tok{}", n), "expires_in": 3600}))
        }
        async fn streams(State(f): State<Fake>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
            let n = f.asks.fetch_add(1, Ordering::SeqCst);
            let ok = headers.get("client-id").map(|v| v == "id").unwrap_or(false)
                && headers
                    .get("authorization")
                    .map(|v| v.to_str().unwrap().starts_with("Bearer tok"))
                    .unwrap_or(false);
            if !ok || (f.reject_first && n == 0) {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"message": "bad token"})),
                );
            }
            let data = if f.live {
                json!([{"type": "live"}])
            } else {
                json!([])
            };
            (StatusCode::OK, Json(json!({"data": data})))
        }
        let app = Router::new()
            .route("/token", post(token))
            .route("/streams", get(streams))
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            format!("http://{}/token", addr),
            format!("http://{}/streams", addr),
        )
    }

    fn fake(live: bool, reject_first: bool) -> Fake {
        Fake {
            tokens: Arc::new(AtomicUsize::new(0)),
            asks: Arc::new(AtomicUsize::new(0)),
            live,
            reject_first,
        }
    }

    #[tokio::test]
    async fn asks_twitch_once_a_minute_however_many_visit() {
        let f = fake(true, false);
        let (t, a) = serve(f.clone()).await;
        let client = TwitchClient::with_urls("id".into(), "secret".into(), "chan".into(), t, a);
        for _ in 0..5 {
            assert!(client.is_live().await.unwrap());
        }
        assert_eq!(f.asks.load(Ordering::SeqCst), 1);
        assert_eq!(f.tokens.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_offline_channel_is_reported_offline() {
        let (t, a) = serve(fake(false, false)).await;
        let client = TwitchClient::with_urls("id".into(), "secret".into(), "chan".into(), t, a);
        assert!(!client.is_live().await.unwrap());
    }

    #[tokio::test]
    async fn a_rejected_token_is_replaced_once() {
        let f = fake(true, true);
        let (t, a) = serve(f.clone()).await;
        let client = TwitchClient::with_urls("id".into(), "secret".into(), "chan".into(), t, a);
        assert!(client.is_live().await.unwrap());
        assert_eq!(f.tokens.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_wrong_secret_is_an_error_not_offline() {
        // nothing is listening here
        let client = TwitchClient::with_urls(
            "id".into(),
            "bad".into(),
            "chan".into(),
            "http://127.0.0.1:1/token".into(),
            "http://127.0.0.1:1/s".into(),
        );
        assert!(client.is_live().await.is_err());
    }
}
