use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use rsa::pkcs8::EncodePublicKey;
use rsa::{Oaep, RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::debug;

const GATEWAY_URL: &str = "wss://remote-auth-gateway.discord.gg/?v=2";
const LOGIN_URL: &str = "https://discord.com/api/v9/users/@me/remote-auth/login";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) discord/1.0.9205 Chrome/128.0.6613.186 Electron/32.2.7 Safari/537.36";

/// Events of the "log in with QR code" flow.
pub enum RemoteAuthEvent {
    /// Payload for the QR code (`https://discord.com/ra/<fingerprint>`).
    Qr(String),
    /// The phone scanned the code.
    Scanned { username: String },
    /// The phone confirmed the login; a user token is ready.
    Token(String),
    /// The flow stopped; the string explains why.
    Cancelled(String),
}

struct Keys {
    private: RsaPrivateKey,
    spki_b64: String,
}

impl Keys {
    fn generate() -> Result<Self> {
        Self::generate_bits(2048)
    }

    fn generate_bits(bits: usize) -> Result<Self> {
        let mut rng = rsa::rand_core::OsRng;
        let private =
            RsaPrivateKey::new(&mut rng, bits).map_err(|err| anyhow!("rsa keygen: {err}"))?;
        let der = RsaPublicKey::from(&private)
            .to_public_key_der()
            .map_err(|err| anyhow!("spki encoding: {err}"))?;
        Ok(Self {
            private,
            spki_b64: STANDARD.encode(der.as_bytes()),
        })
    }

    fn public_key_b64(&self) -> &str {
        &self.spki_b64
    }

    fn decrypt(&self, encoded: &str) -> Result<Vec<u8>> {
        let data = STANDARD
            .decode(encoded)
            .map_err(|err| anyhow!("base64: {err}"))?;
        self.private
            .decrypt(Oaep::new::<Sha256>(), &data)
            .map_err(|err| anyhow!("rsa decrypt: {err}"))
    }

    fn fingerprint(&self) -> String {
        let der = STANDARD.decode(&self.spki_b64).unwrap_or_default();
        URL_SAFE_NO_PAD.encode(Sha256::digest(der))
    }
}

fn proof_of(nonce: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(nonce))
}

fn qr_url(fingerprint: &str) -> String {
    format!("https://discord.com/ra/{fingerprint}")
}

fn parse_user_payload(payload: &str) -> Option<String> {
    let mut parts = payload.splitn(4, ':');
    let _id = parts.next()?;
    let _discriminator = parts.next()?;
    let _avatar = parts.next()?;
    Some(parts.next()?.to_string())
}

enum Step {
    Send(Value),
    Emit(RemoteAuthEvent),
    Ticket(String),
    Heartbeat(Duration),
    Ignore,
}

fn handle(keys: &Keys, message: &Value) -> Result<Step> {
    let op = message.get("op").and_then(Value::as_str).unwrap_or("");
    let field = |name: &str| {
        message
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    Ok(match op {
        "hello" => {
            let interval = message
                .get("heartbeat_interval")
                .and_then(Value::as_u64)
                .unwrap_or(41_250);
            Step::Heartbeat(Duration::from_millis(interval))
        }
        "nonce_proof" => {
            let nonce = keys.decrypt(&field("encrypted_nonce"))?;
            Step::Send(json!({ "op": "nonce_proof", "proof": proof_of(&nonce) }))
        }
        "pending_remote_init" => {
            let fingerprint = field("fingerprint");
            if fingerprint != keys.fingerprint() {
                return Err(anyhow!("remote auth fingerprint mismatch"));
            }
            Step::Emit(RemoteAuthEvent::Qr(qr_url(&fingerprint)))
        }
        "pending_ticket" => {
            let raw = keys.decrypt(&field("encrypted_user_payload"))?;
            match parse_user_payload(&String::from_utf8_lossy(&raw)) {
                Some(username) => Step::Emit(RemoteAuthEvent::Scanned { username }),
                None => Step::Ignore,
            }
        }
        "pending_login" => Step::Ticket(field("ticket")),
        "cancel" => Step::Emit(RemoteAuthEvent::Cancelled("вход отменён".into())),
        _ => Step::Ignore,
    })
}

pub async fn run(tx: UnboundedSender<RemoteAuthEvent>) {
    if let Err(err) = session(&tx).await {
        debug::log(&format!("remote auth: {err:#}"));
        let _ = tx.send(RemoteAuthEvent::Cancelled(format!("{err:#}")));
    }
}

async fn session(tx: &UnboundedSender<RemoteAuthEvent>) -> Result<()> {
    let keys = tokio::task::spawn_blocking(Keys::generate)
        .await
        .context("key generation task failed")??;

    let mut request = GATEWAY_URL
        .into_client_request()
        .context("invalid remote auth gateway request")?;
    request
        .headers_mut()
        .insert("Origin", "https://discord.com".parse().expect("static header"));
    request
        .headers_mut()
        .insert("User-Agent", USER_AGENT.parse().expect("static header"));

    let (socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .context("could not connect to the remote auth gateway")?;
    let (mut sink, mut stream) = socket.split();

    let mut heartbeat = tokio::time::interval(Duration::from_secs(3600));
    heartbeat.tick().await;

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                sink.send(WsMessage::text(json!({ "op": "heartbeat" }).to_string())).await
                    .context("remote auth heartbeat failed")?;
            }
            _ = tx.closed() => {
                let _ = sink.close().await;
                return Ok(());
            }
            incoming = stream.next() => {
                let Some(incoming) = incoming else {
                    return Ok(());
                };
                let message = incoming.context("remote auth websocket error")?;
                let text = match message {
                    WsMessage::Text(text) => text.to_string(),
                    WsMessage::Close(_) => return Ok(()),
                    _ => continue,
                };

                let value: Value = serde_json::from_str(&text)
                    .context("could not parse a remote auth payload")?;

                match handle(&keys, &value)? {
                    Step::Heartbeat(interval) => {
                        heartbeat = tokio::time::interval(interval);
                        heartbeat.tick().await;
                        let init = json!({
                            "op": "init",
                            "encoded_public_key": keys.public_key_b64(),
                        });
                        sink.send(WsMessage::text(init.to_string())).await
                            .context("remote auth init failed")?;
                    }
                    Step::Send(payload) => {
                        sink.send(WsMessage::text(payload.to_string())).await
                            .context("remote auth payload failed")?;
                    }
                    Step::Emit(event) => {
                        let cancelled = matches!(event, RemoteAuthEvent::Cancelled(_));
                        let _ = tx.send(event);
                        if cancelled {
                            return Ok(());
                        }
                    }
                    Step::Ticket(ticket) => {
                        let encrypted = login_ticket(&ticket).await?;
                        let token = String::from_utf8(keys.decrypt(&encrypted)?)
                            .context("the token is not valid UTF-8")?;
                        let _ = tx.send(RemoteAuthEvent::Token(token));
                        let _ = sink.close().await;
                        return Ok(());
                    }
                    Step::Ignore => {}
                }
            }
        }
    }
}

async fn login_ticket(ticket: &str) -> Result<String> {
    let response = reqwest::Client::new()
        .post(LOGIN_URL)
        .header("User-Agent", USER_AGENT)
        .header("Origin", "https://discord.com")
        .json(&json!({ "ticket": ticket }))
        .send()
        .await
        .context("remote auth login request failed")?;

    let status = response.status();
    let body = response.text().await.unwrap_or_default();

    if !status.is_success() {
        let hint = if body.contains("captcha") {
            "Discord requires a captcha for this login; use a token instead"
        } else {
            "Discord rejected the QR login"
        };
        return Err(anyhow!("{hint} ({status}): {}", truncate(&body, 300)));
    }

    let value: Value =
        serde_json::from_str(&body).context("could not parse the login response")?;
    value["encrypted_token"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow!("no encrypted_token in the login response"))
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypt(keys: &Keys, data: &[u8]) -> String {
        let mut rng = rsa::rand_core::OsRng;
        let public = RsaPublicKey::from(&keys.private);
        STANDARD.encode(
            public
                .encrypt(&mut rng, Oaep::new::<Sha256>(), data)
                .unwrap(),
        )
    }

    #[test]
    fn proof_is_unpadded_base64url() {
        let proof = proof_of(b"x");
        assert!(!proof.contains('=') && !proof.contains('+') && !proof.contains('/'));
    }

    #[test]
    fn parses_user_payload_with_colons_in_name() {
        assert_eq!(parse_user_payload("1:0:0:a:b").as_deref(), Some("a:b"));
        assert!(parse_user_payload("bad").is_none());
    }

    #[test]
    fn full_handshake() {
        let keys = Keys::generate_bits(1024).unwrap();
        assert!(matches!(
            handle(&keys, &json!({ "op": "hello", "heartbeat_interval": 1000 })).unwrap(),
            Step::Heartbeat(duration) if duration == Duration::from_secs(1)
        ));

        let nonce = b"hello-nonce";
        let step = handle(
            &keys,
            &json!({ "op": "nonce_proof", "encrypted_nonce": encrypt(&keys, nonce) }),
        )
        .unwrap();
        assert!(matches!(
            step,
            Step::Send(value) if value["proof"] == proof_of(nonce)
        ));

        let fingerprint = keys.fingerprint();
        let step = handle(
            &keys,
            &json!({ "op": "pending_remote_init", "fingerprint": fingerprint }),
        )
        .unwrap();
        assert!(matches!(
            step,
            Step::Emit(RemoteAuthEvent::Qr(url)) if url == qr_url(&fingerprint)
        ));
        assert!(handle(
            &keys,
            &json!({ "op": "pending_remote_init", "fingerprint": "bad" })
        )
        .is_err());

        let payload = encrypt(&keys, b"123:0:abcdef:someone");
        let step = handle(
            &keys,
            &json!({ "op": "pending_ticket", "encrypted_user_payload": payload }),
        )
        .unwrap();
        assert!(matches!(
            step,
            Step::Emit(RemoteAuthEvent::Scanned { username }) if username == "someone"
        ));

        assert!(matches!(
            handle(&keys, &json!({ "op": "pending_login", "ticket": "t" })).unwrap(),
            Step::Ticket(ticket) if ticket == "t"
        ));
        assert!(matches!(
            handle(&keys, &json!({ "op": "cancel" })).unwrap(),
            Step::Emit(RemoteAuthEvent::Cancelled(_))
        ));
        assert_eq!(keys.decrypt(&encrypt(&keys, b"tok")).unwrap(), b"tok");
    }

    #[tokio::test]
    #[ignore = "hits the real Discord remote auth gateway (network required)"]
    async fn live_gateway_issues_a_qr() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run(tx));

        let event = tokio::time::timeout(Duration::from_secs(25), rx.recv())
            .await
            .expect("timed out waiting for a QR code")
            .expect("remote auth channel closed");

        match event {
            RemoteAuthEvent::Qr(url) => {
                assert!(
                    url.starts_with("https://discord.com/ra/"),
                    "unexpected QR url: {url}"
                );
            }
            RemoteAuthEvent::Cancelled(reason) => panic!("remote auth cancelled: {reason}"),
            _ => panic!("unexpected first remote auth event"),
        }

        drop(rx);
        let _ = task.await;
    }
}
