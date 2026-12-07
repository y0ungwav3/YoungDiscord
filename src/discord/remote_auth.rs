use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use rsa::pkcs8::EncodePublicKey;
use rsa::{Oaep, RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tiny_http::{Header, Method, Response, Server};
use tokio::sync::mpsc::UnboundedSender;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::debug;

const GATEWAY_URL: &str = "wss://remote-auth-gateway.discord.gg/?v=2";
const LOGIN_URL: &str = "https://discord.com/api/v9/users/@me/remote-auth/login";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) discord/1.0.9205 Chrome/128.0.6613.186 Electron/32.2.7 Safari/537.36";
const CAPTCHA_TIMEOUT: Duration = Duration::from_secs(600);

/// Events of the "log in with QR code" flow.
pub enum RemoteAuthEvent {
    /// Payload for the QR code (`https://discord.com/ra/<fingerprint>`).
    Qr(String),
    /// The phone scanned the code.
    Scanned { username: String },
    /// Discord asked for a captcha; the browser page is open.
    Captcha,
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
                        let encrypted = login_with_captcha(&ticket, tx).await?;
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

async fn login_with_captcha(ticket: &str, tx: &UnboundedSender<RemoteAuthEvent>) -> Result<String> {
    let mut solution: Option<CaptchaSolution> = None;
    let mut last_errors: Vec<String> = Vec::new();

    for _ in 0..3 {
        match login_ticket(ticket, solution.as_ref()).await? {
            LoginOutcome::Token(encrypted) => return Ok(encrypted),
            LoginOutcome::Captcha(challenge) => {
                last_errors = challenge.errors.clone();
                debug::log(&format!(
                    "remote auth: captcha required ({})",
                    if last_errors.is_empty() {
                        "no error codes".to_string()
                    } else {
                        last_errors.join(", ")
                    }
                ));
                let _ = tx.send(RemoteAuthEvent::Captcha);

                let rqtoken = challenge.rqtoken.clone();
                let session_id = challenge.session_id.clone();
                let solved = tokio::task::spawn_blocking(move || solve_captcha(&challenge))
                    .await
                    .context("captcha task failed")?;

                let Some(key) = solved else {
                    return Err(anyhow!("капча не решена или браузер был закрыт"));
                };
                solution = Some(CaptchaSolution {
                    key,
                    rqtoken,
                    session_id,
                });
            }
        }
    }

    if last_errors.is_empty() {
        Err(anyhow!("Discord продолжает требовать капчу"))
    } else {
        Err(anyhow!(
            "Discord продолжает требовать капчу ({})",
            last_errors.join(", ")
        ))
    }
}

enum LoginOutcome {
    Token(String),
    Captcha(CaptchaChallenge),
}

struct CaptchaChallenge {
    sitekey: String,
    rqdata: Option<String>,
    rqtoken: Option<String>,
    session_id: Option<String>,
    invisible: bool,
    errors: Vec<String>,
}

struct CaptchaSolution {
    key: String,
    rqtoken: Option<String>,
    session_id: Option<String>,
}

async fn login_ticket(
    ticket: &str,
    solution: Option<&CaptchaSolution>,
) -> Result<LoginOutcome> {
    let mut request = reqwest::Client::new()
        .post(LOGIN_URL)
        .header("User-Agent", USER_AGENT)
        .header("Origin", "https://discord.com")
        .header("X-Super-Properties", super_properties())
        .header("X-Discord-Locale", "en-US")
        .json(&json!({ "ticket": ticket }));

    if let Some(solution) = solution {
        request = request.header("x-captcha-key", solution.key.clone());
        if let Some(rqtoken) = &solution.rqtoken {
            request = request.header("x-captcha-rqtoken", rqtoken.clone());
        }
        if let Some(session_id) = &solution.session_id {
            request = request.header("x-captcha-session-id", session_id.clone());
        }
    }

    let response = request
        .send()
        .await
        .context("remote auth login request failed")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();

    if status == reqwest::StatusCode::BAD_REQUEST {
        if let Some(challenge) = challenge_from_body(&body) {
            return Ok(LoginOutcome::Captcha(challenge));
        }
    }

    if !status.is_success() {
        return Err(anyhow!(
            "Discord rejected the QR login ({status}): {}",
            truncate(&body, 300)
        ));
    }

    let value: Value =
        serde_json::from_str(&body).context("could not parse the login response")?;
    value["encrypted_token"]
        .as_str()
        .map(|token| LoginOutcome::Token(token.to_string()))
        .ok_or_else(|| anyhow!("no encrypted_token in the login response"))
}

fn challenge_from_body(body: &str) -> Option<CaptchaChallenge> {
    let value: Value = serde_json::from_str(body).ok()?;
    if value.get("captcha_key").is_none() {
        return None;
    }
    let sitekey = value["captcha_sitekey"].as_str()?.to_string();
    if sitekey.is_empty() {
        return None;
    }

    let errors = value["captcha_key"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    Some(CaptchaChallenge {
        sitekey,
        rqdata: value["captcha_rqdata"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        rqtoken: value["captcha_rqtoken"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        session_id: value["captcha_session_id"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        invisible: value["should_serve_invisible"].as_bool().unwrap_or(false),
        errors,
    })
}

/// Serves a local page with the Discord hCaptcha widget and waits for the token.
/// The browser posts the token back to `/token`; the server is bound to loopback.
fn solve_captcha(challenge: &CaptchaChallenge) -> Option<String> {
    captcha_server(challenge, 0, true)
}

fn captcha_server(challenge: &CaptchaChallenge, port: u16, open_browser: bool) -> Option<String> {
    let server = Server::http(("127.0.0.1", port)).ok()?;
    let port = server.server_addr().to_ip()?.port();
    let url = format!("http://127.0.0.1:{port}/");
    debug::log(&format!("remote auth: opening the captcha page at {url}"));

    if open_browser && open::that(&url).is_err() {
        debug::log("remote auth: could not open the default browser");
    }

    let deadline = Instant::now() + CAPTCHA_TIMEOUT;
    while Instant::now() < deadline {
        let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(500)) else {
            continue;
        };

        match (request.method(), request.url()) {
            (&Method::Get, "/") => {
                let html = captcha_page(challenge);
                let response = Response::from_string(html).with_header(
                    Header::from_bytes("Content-Type", "text/html; charset=utf-8")
                        .expect("static header"),
                );
                let _ = request.respond(response);
            }
            (&Method::Post, "/token") => {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let _ = request.respond(Response::from_string("ok"));

                return serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|value| value["token"].as_str().map(str::to_string))
                    .filter(|token| !token.is_empty());
            }
            _ => {
                let _ = request.respond(Response::empty(404));
            }
        }
    }

    None
}

fn captcha_page(challenge: &CaptchaChallenge) -> String {
    let sitekey = serde_json::to_string(&challenge.sitekey).unwrap_or_else(|_| "\"\"".into());
    let rqdata = challenge
        .rqdata
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_else(|_| "null".into()))
        .unwrap_or_else(|| "null".into());
    let size = if challenge.invisible {
        "'invisible'"
    } else {
        "'normal'"
    };
    let invisible = challenge.invisible;
    let has_rqdata = challenge.rqdata.is_some();

    format!(
        r#"<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8">
<title>YoungDiscord — проверка Discord</title>
<script src="https://js.hcaptcha.com/1/api.js?render=explicit&onload=ycLoad" async defer></script>
<style>
  html, body {{ margin: 0; height: 100%; background: #1e1f22; color: #dbdee1;
    font-family: "Segoe UI", Arial, sans-serif; }}
  main {{ max-width: 520px; margin: 0 auto; padding: 48px 24px; text-align: center; }}
  h1 {{ font-size: 22px; margin: 0 0 8px; }}
  p {{ color: #949ba4; font-size: 14px; line-height: 1.5; }}
  #box {{ display: flex; justify-content: center; margin: 28px 0; }}
  #status {{ color: #57f287; font-weight: 600; }}
  small {{ color: #6d6f78; }}
</style>
</head>
<body>
<main>
  <h1>Discord требует подтверждение</h1>
  <p>Решите капчу ниже — токен автоматически вернётся в YoungDiscord.</p>
  <div id="box"></div>
  <p id="status"></p>
  <small>Можно закрыть эту страницу после успешной проверки.</small>
</main>
<script>
  function ycLoad() {{
    var widget = hcaptcha.render('box', {{
      sitekey: {sitekey},
      theme: 'dark',
      size: {size},
      callback: function (token) {{
        document.getElementById('status').textContent = 'Готово! Вернитесь в YoungDiscord.';
        fetch('/token', {{
          method: 'POST',
          headers: {{ 'Content-Type': 'application/json' }},
          body: JSON.stringify({{ token: token }})
        }});
      }}
    }});
    if ({has_rqdata}) {{
      hcaptcha.setData(widget, {{ rqdata: {rqdata} }});
    }}
    if ({invisible}) {{
      hcaptcha.execute(widget);
    }}
  }}
</script>
</body>
</html>"#
    )
}

fn super_properties() -> &'static str {
    static PROPERTIES: OnceLock<String> = OnceLock::new();
    PROPERTIES.get_or_init(|| {
        STANDARD.encode(
            json!({
                "os": "Windows",
                "browser": "Discord Client",
                "device": "",
                "system_locale": "en-US",
                "client_version": "1.0.9205",
                "release_channel": "stable",
                "client_build_number": 352000,
                "native_build_number": null,
                "client_event_source": null
            })
            .to_string(),
        )
    })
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

    #[test]
    fn parses_a_captcha_challenge() {
        let body = r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"abc","captcha_service":"hcaptcha","captcha_session_id":"sess","captcha_rqdata":"rq"}"#;
        let challenge = challenge_from_body(body).expect("challenge");
        assert_eq!(challenge.sitekey, "abc");
        assert_eq!(challenge.rqdata.as_deref(), Some("rq"));
        assert_eq!(challenge.session_id.as_deref(), Some("sess"));
        assert!(!challenge.invisible);
        assert_eq!(challenge.errors, vec!["captcha-required".to_string()]);
        assert!(challenge.rqtoken.is_none());

        assert!(challenge_from_body(r#"{"message":"nope"}"#).is_none());
    }

    #[test]
    fn captcha_page_contains_the_widget_and_callback() {
        let challenge = CaptchaChallenge {
            sitekey: "sk-123".into(),
            rqdata: Some("rq-data".into()),
            rqtoken: None,
            session_id: None,
            invisible: false,
            errors: Vec::new(),
        };
        let html = captcha_page(&challenge);
        assert!(html.contains("sk-123"));
        assert!(html.contains("hcaptcha.render"));
        assert!(html.contains("hcaptcha.setData"));
        assert!(html.contains("rq-data"));
        assert!(html.contains("size: 'normal'"));
        assert!(html.contains("/token"));
    }

    #[test]
    fn invisible_challenge_uses_invisible_widget() {
        let challenge = CaptchaChallenge {
            sitekey: "sk".into(),
            rqdata: None,
            rqtoken: None,
            session_id: None,
            invisible: true,
            errors: Vec::new(),
        };
        let html = captcha_page(&challenge);
        assert!(html.contains("size: 'invisible'"));
        assert!(html.contains("hcaptcha.execute"));
    }

    #[test]
    fn super_properties_is_base64_json() {
        let decoded = STANDARD.decode(super_properties()).expect("base64");
        let value: serde_json::Value = serde_json::from_slice(&decoded).expect("json");
        assert_eq!(value["os"], "Windows");
    }

    #[test]
    fn loopback_captcha_server_accepts_a_token() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::time::Duration;

        let challenge = CaptchaChallenge {
            sitekey: "sk-test".into(),
            rqdata: None,
            rqtoken: None,
            session_id: None,
            invisible: false,
            errors: Vec::new(),
        };

        let port = {
            let probe = TcpListener::bind("127.0.0.1:0").expect("probe listener");
            probe.local_addr().expect("probe addr").port()
        };
        let handle = std::thread::spawn(move || captcha_server(&challenge, port, false));

        let get = |path: &str| {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            let request = format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).expect("write");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read");
            response
        };

        let mut page = String::new();
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                page = get("/");
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(page.contains("hcaptcha.render"), "page was not served: {page}");

        let body = r#"{"token":"tok-123"}"#;
        let request = format!(
            "POST /token HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream.write_all(request.as_bytes()).expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read");
        assert!(response.contains("ok"));

        assert_eq!(handle.join().unwrap().as_deref(), Some("tok-123"));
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
