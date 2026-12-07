use anyhow::{anyhow, Context, Result};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use std::time::Duration;

use super::model::{Channel, GuildInfo, Message, User};

const API_BASE: &str = "https://discord.com/api/v10";
const USER_AGENT: &str = "DiscordTUI/0.1 (terminal client)";
const MAX_RATE_LIMIT_RETRIES: u32 = 3;
const MAX_SERVER_ERROR_RETRIES: u32 = 2;

#[derive(Clone)]
pub struct Rest {
    http: Client,
    token: String,
    is_bot: bool,
}

impl Rest {
    pub fn new(token: String, is_bot: bool) -> Result<Self> {
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .context("failed to build the HTTP client")?;
        Ok(Self {
            http,
            token,
            is_bot,
        })
    }

    fn auth_header(&self) -> String {
        if self.is_bot {
            format!("Bot {}", self.token)
        } else {
            self.token.clone()
        }
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{API_BASE}{path}"))
            .header("Authorization", self.auth_header())
    }

    /// Sends a request, honouring Discord rate limits and transient 5xx errors.
    async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
        let mut request = request;
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let backup = request.try_clone();
            let response = request
                .send()
                .await
                .context("HTTP request to Discord failed")?;
            let status = response.status();
            let body = response.text().await.unwrap_or_default();

            if status == StatusCode::TOO_MANY_REQUESTS && attempt <= MAX_RATE_LIMIT_RETRIES {
                if let Some(next) = backup {
                    let wait = retry_after_seconds(&body).unwrap_or(1.0).clamp(0.05, 10.0);
                    crate::debug::log(&format!("rest: rate limited, waiting {wait:.2}s"));
                    tokio::time::sleep(Duration::from_secs_f32(wait + 0.05)).await;
                    request = next;
                    continue;
                }
            }

            if status.is_server_error() && attempt <= MAX_SERVER_ERROR_RETRIES {
                if let Some(next) = backup {
                    crate::debug::log(&format!("rest: {status}, retrying"));
                    tokio::time::sleep(Duration::from_millis(750)).await;
                    request = next;
                    continue;
                }
            }

            if !status.is_success() {
                return Err(anyhow!(
                    "Discord API returned {status}: {}",
                    truncate(&body, 400)
                ));
            }

            return serde_json::from_str(&body).with_context(|| {
                format!(
                    "failed to decode Discord response into {}: {}",
                    std::any::type_name::<T>(),
                    truncate(&body, 200)
                )
            });
        }
    }

    pub async fn gateway_url(&self) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Gateway {
            url: String,
        }
        let gateway: Gateway = Self::json(self.request(Method::GET, "/gateway")).await?;
        Ok(gateway.url)
    }

    #[allow(dead_code)]
    pub async fn me(&self) -> Result<User> {
        Self::json(self.request(Method::GET, "/users/@me")).await
    }

    pub async fn my_guilds(&self) -> Result<Vec<GuildInfo>> {
        Self::json(self.request(Method::GET, "/users/@me/guilds?limit=200")).await
    }

    pub async fn guild_channels(&self, guild_id: &str) -> Result<Vec<Channel>> {
        Self::json(self.request(Method::GET, &format!("/guilds/{guild_id}/channels"))).await
    }

    pub async fn guild_members(&self, guild_id: &str, limit: u16) -> Result<Vec<super::model::Member>> {
        Self::json(
            self.request(
                Method::GET,
                &format!("/guilds/{guild_id}/members?limit={limit}"),
            ),
        )
        .await
    }

    /// Returns messages newest-first, exactly as the API does.
    pub async fn channel_messages(&self, channel_id: &str, limit: u16) -> Result<Vec<Message>> {
        Self::json(
            self.request(
                Method::GET,
                &format!("/channels/{channel_id}/messages?limit={limit}"),
            ),
        )
        .await
    }

    /// Older page: returns the `limit` messages immediately before `before`.
    pub async fn channel_messages_before(
        &self,
        channel_id: &str,
        before: &str,
        limit: u16,
    ) -> Result<Vec<Message>> {
        Self::json(
            self.request(
                Method::GET,
                &format!("/channels/{channel_id}/messages?before={before}&limit={limit}"),
            ),
        )
        .await
    }

    pub async fn send_message(
        &self,
        channel_id: &str,
        content: &str,
        reply_to: Option<&str>,
    ) -> Result<Message> {
        let mut body = serde_json::json!({ "content": content });
        if let Some(message_id) = reply_to {
            body["message_reference"] = serde_json::json!({
                "message_id": message_id,
                "channel_id": channel_id,
            });
            body["allowed_mentions"] = serde_json::json!({ "replied_user": false });
        }

        Self::json(
            self.request(Method::POST, &format!("/channels/{channel_id}/messages"))
                .json(&body),
        )
        .await
    }

    pub async fn delete_message(&self, channel_id: &str, message_id: &str) -> Result<()> {
        self.empty(
            Method::DELETE,
            &format!("/channels/{channel_id}/messages/{message_id}"),
        )
        .await
    }

    pub async fn add_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<()> {
        self.empty(
            Method::PUT,
            &format!(
                "/channels/{channel_id}/messages/{message_id}/reactions/{}/@me",
                encode_emoji(emoji)
            ),
        )
        .await
    }

    pub async fn remove_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<()> {
        self.empty(
            Method::DELETE,
            &format!(
                "/channels/{channel_id}/messages/{message_id}/reactions/{}/@me",
                encode_emoji(emoji)
            ),
        )
        .await
    }

    async fn empty(&self, method: Method, path: &str) -> Result<()> {
        let response = self
            .request(method, path)
            .send()
            .await
            .context("request to Discord failed")?;

        if response.status().is_success() {
            return Ok(());
        }

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        Err(anyhow!(
            "Discord API returned {status}: {}",
            truncate(&body, 300)
        ))
    }
}

/// Discord answers 429 with `{"retry_after": 0.75, "global": false}`.
fn retry_after_seconds(body: &str) -> Option<f32> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value["retry_after"]
        .as_f64()
        .map(|seconds| seconds as f32)
}

fn encode_emoji(emoji: &str) -> String {
    if emoji.contains(':') {
        return emoji.to_string();
    }

    let mut out = String::new();
    for byte in emoji.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn truncate(text: &str, max_chars: usize) -> String {    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::retry_after_seconds;

    #[test]
    fn parses_retry_after() {
        assert_eq!(retry_after_seconds(r#"{"retry_after": 0.75, "global": false}"#), Some(0.75));
        assert_eq!(retry_after_seconds("not json"), None);
    }

    #[test]
    fn encodes_emoji_for_urls() {
        assert_eq!(super::encode_emoji("👍"), "%F0%9F%91%8D");
        assert_eq!(super::encode_emoji("name:123"), "name:123");
        assert_eq!(super::encode_emoji("🔥x"), "%F0%9F%94%A5x");
    }
}
