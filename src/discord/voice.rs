use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc::UnboundedSender;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::app::AppEvent;
use crate::debug;

type WsSink = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, WsMessage>;
type WsStream = SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>;

const DISCOVERY_LEN: usize = 74;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";

pub async fn run(
    endpoint: String,
    server_id: String,
    user_id: String,
    session_id: String,
    token: String,
    ui_tx: UnboundedSender<AppEvent>,
) {
    if let Err(err) = session(&endpoint, &server_id, &user_id, &session_id, &token, &ui_tx).await
    {
        debug::log(&format!("voice: {err:#}"));
        let _ = ui_tx.send(AppEvent::VoiceStatus(format!("голос: {err:#}")));
    }
}

async fn session(
    endpoint: &str,
    server_id: &str,
    user_id: &str,
    session_id: &str,
    token: &str,
    ui_tx: &UnboundedSender<AppEvent>,
) -> Result<()> {
    let host = endpoint
        .trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_end_matches('/');
    let url = format!("wss://{host}/?v=8");

    let mut request = url
        .as_str()
        .into_client_request()
        .context("invalid voice gateway request")?;
    request
        .headers_mut()
        .insert("Origin", "https://discord.com".parse().expect("static header"));
    request
        .headers_mut()
        .insert("User-Agent", USER_AGENT.parse().expect("static header"));

    let (socket, _) = connect_async(request)
        .await
        .context("could not connect to the voice gateway")?;
    let (mut sink, mut stream) = socket.split();

    let hello = read_json(&mut stream)
        .await?
        .ok_or_else(|| anyhow!("voice gateway closed before HELLO"))?;
    if hello["op"].as_u64() != Some(8) {
        return Err(anyhow!("unexpected voice payload: {hello}"));
    }
    let heartbeat_ms = hello["d"]["heartbeat_interval"]
        .as_f64()
        .unwrap_or(41_250.0)
        .max(1_000.0) as u64;

    send_json(
        &mut sink,
        json!({
            "op": 0,
            "d": {
                "server_id": server_id,
                "user_id": user_id,
                "session_id": session_id,
                "token": token,
                "video": false,
                "streams": [],
                "max_dave_protocol_version": 0,
            }
        }),
    )
    .await?;

    let (ssrc, ip, port, modes) = wait_for_ready(&mut stream).await?;
    debug::log(&format!(
        "voice: ready ssrc={ssrc} udp={ip}:{port} modes={modes:?}"
    ));

    let udp = UdpSocket::bind(if ip.contains(':') {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })
    .await
    .context("could not bind the voice UDP socket")?;
    udp.connect(format!("{ip}:{port}"))
        .await
        .context("could not connect the voice UDP socket")?;

    let mut discovery = [0u8; DISCOVERY_LEN];
    discovery[0..2].copy_from_slice(&1u16.to_be_bytes());
    discovery[2..4].copy_from_slice(&70u16.to_be_bytes());
    discovery[4..8].copy_from_slice(&ssrc.to_be_bytes());

    let mut external = None;
    for _ in 0..3 {
        udp.send(&discovery)
            .await
            .context("voice IP discovery send failed")?;

        let mut buffer = [0u8; 128];
        if let Ok(Ok(read)) =
            tokio::time::timeout(Duration::from_secs(1), udp.recv(&mut buffer)).await
        {
            if read >= DISCOVERY_LEN && u16::from_be_bytes([buffer[0], buffer[1]]) == 2 {
                let end = buffer[8..72]
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(64);
                let address = String::from_utf8_lossy(&buffer[8..8 + end]).to_string();
                let external_port = u16::from_be_bytes([buffer[72], buffer[73]]);
                external = Some((address, external_port));
                break;
            }
        }
    }

    let (address, external_port) =
        external.ok_or_else(|| anyhow!("voice IP discovery timed out"))?;

    let mode = modes
        .iter()
        .filter_map(|mode| mode.as_str())
        .find(|mode| {
            *mode == "aead_xchacha20_poly1305_rtpsize" || *mode == "xsalsa20_poly1305"
        })
        .or_else(|| modes.iter().filter_map(|mode| mode.as_str()).next())
        .unwrap_or("xsalsa20_poly1305");

    send_json(
        &mut sink,
        json!({
            "op": 1,
            "d": {
                "protocol": "udp",
                "data": {
                    "address": address,
                    "port": external_port,
                    "mode": mode,
                }
            }
        }),
    )
    .await?;

    wait_for_session_description(&mut stream).await?;
    let _ = ui_tx.send(AppEvent::VoiceStatus("голос: подключено".into()));

    let mut heartbeat = tokio::time::interval(Duration::from_millis(heartbeat_ms));
    heartbeat.tick().await;
    let mut nonce: u64 = 0;

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                nonce += 1;
                send_json(&mut sink, json!({
                    "op": 3,
                    "d": { "t": nonce, "seq_ack": -1 }
                })).await?;
            }
            incoming = stream.next() => {
                let Some(message) = incoming else {
                    let _ = ui_tx.send(AppEvent::VoiceStatus("голос: соединение закрыто".into()));
                    return Ok(());
                };
                let message = message.context("voice websocket error")?;
                match message {
                    WsMessage::Text(text) => {
                        let value: Value = serde_json::from_str(text.as_str())
                            .context("could not parse a voice payload")?;
                        if value["op"].as_u64() == Some(4) {
                            // A new session description (e.g. after a reconnect).
                            continue;
                        }
                    }
                    WsMessage::Close(frame) => {
                        let reason = frame
                            .as_ref()
                            .map(|frame| String::from_utf8_lossy(frame.reason.as_bytes()).into_owned())
                            .unwrap_or_default();
                        let _ = ui_tx.send(AppEvent::VoiceStatus(format!(
                            "голос: отключено {reason}"
                        )));
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn wait_for_ready(stream: &mut WsStream) -> Result<(u32, String, u16, Vec<Value>)> {
    loop {
        let payload = read_json(stream)
            .await?
            .ok_or_else(|| anyhow!("voice gateway closed before READY"))?;
        match payload["op"].as_u64().unwrap_or(0) {
            2 => {
                let data = &payload["d"];
                let ssrc = data["ssrc"].as_u64().unwrap_or(0) as u32;
                let ip = data["ip"].as_str().unwrap_or_default().to_string();
                let port = data["port"].as_u64().unwrap_or(0) as u16;
                let modes = data["modes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if ip.is_empty() || port == 0 {
                    return Err(anyhow!("voice READY has no UDP endpoint"));
                }
                return Ok((ssrc, ip, port, modes));
            }
            4 => continue,
            _ => {}
        }
    }
}

async fn wait_for_session_description(stream: &mut WsStream) -> Result<()> {
    loop {
        let payload = read_json(stream)
            .await?
            .ok_or_else(|| anyhow!("voice gateway closed before SESSION_DESCRIPTION"))?;
        match payload["op"].as_u64().unwrap_or(0) {
            4 => return Ok(()),
            2 => continue,
            _ => {}
        }
    }
}

async fn read_json(stream: &mut WsStream) -> Result<Option<Value>> {
    while let Some(message) = stream.next().await {
        let message = message.context("voice websocket error")?;
        if let WsMessage::Text(text) = message {
            return Ok(Some(
                serde_json::from_str(text.as_str()).context("invalid voice payload")?,
            ));
        }
    }
    Ok(None)
}

async fn send_json(sink: &mut WsSink, value: Value) -> Result<()> {
    sink.send(WsMessage::Text(value.to_string().into()))
        .await
        .context("could not send a voice payload")
}
