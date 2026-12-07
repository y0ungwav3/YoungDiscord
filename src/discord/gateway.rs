use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use super::model::*;
use super::rest::Rest;
use super::voice;
use crate::app::AppEvent;
use crate::config::Config;
use crate::debug;
use crate::state::{self, SavedSession};

/// Gateway intents: GUILDS | GUILD_MEMBERS | GUILD_PRESENCES | GUILD_MESSAGES |
/// DIRECT_MESSAGES | MESSAGE_CONTENT
const INTENTS: u64 = 1 | (1 << 1) | (1 << 8) | (1 << 9) | (1 << 12) | (1 << 15);
const GUILD_MEMBERS_INTENT: u64 = 1 << 1;
const PRESENCE_INTENT: u64 = 1 << 8;
const MESSAGE_CONTENT_INTENT: u64 = 1 << 15;

type WsSink = SplitSink<WebSocketStream<MaybeTlsStream<TcpStream>>, WsMessage>;
type WsStream = SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>;

#[derive(Debug, Clone)]
pub enum ClientCommand {
    FetchGuilds,
    FetchChannels { guild_id: String },
    FetchMembers { guild_id: String },
    FetchMessages { channel_id: String },
    FetchOlder { channel_id: String, before: String },
    SendMessage {
        channel_id: String,
        content: String,
        reply_to: Option<String>,
    },
    DeleteMessage {
        channel_id: String,
        message_id: String,
    },
    ToggleReaction {
        channel_id: String,
        message_id: String,
        emoji: String,
        add: bool,
    },
    JoinVoice {
        guild_id: String,
        channel_id: String,
        self_mute: bool,
        self_deaf: bool,
    },
    UpdateVoice {
        guild_id: String,
        channel_id: String,
        self_mute: bool,
        self_deaf: bool,
    },
    LeaveVoice {
        guild_id: String,
    },
}

#[derive(Debug, Clone)]
pub struct ResumeState {
    pub url: String,
    pub session_id: String,
    pub seq: u64,
}

#[derive(Debug)]
pub enum SessionOutcome {
    Resume(ResumeState),
    Fresh,
    Retry,
    DisallowedIntents,
    Fatal(String),
}

struct SessionEnd {
    outcome: SessionOutcome,
    ready: bool,
}

#[derive(Deserialize)]
struct MemberChunk {
    guild_id: String,
    #[serde(default)]
    members: Vec<Member>,
    #[serde(default)]
    presences: Vec<Presence>,
    #[serde(default)]
    chunk_index: u32,
    #[serde(default = "default_chunk_count")]
    chunk_count: u32,
}

fn default_chunk_count() -> u32 {
    1
}

pub async fn run(
    config: Config,
    rest: Rest,
    mut cmd_rx: UnboundedReceiver<ClientCommand>,
    ui_tx: UnboundedSender<AppEvent>,
) {
    // A cached session is only safe for reconnects inside one run: resuming a
    // stale session on startup can hang without ever delivering READY.
    let mut resume: Option<ResumeState> = None;

    let mut intents = INTENTS;
    let mut failures: u32 = 0;

    loop {
        let result = drive_session(
            &config,
            &rest,
            &mut cmd_rx,
            &ui_tx,
            resume.clone(),
            intents,
        )
        .await;

        let (outcome, ready) = match result {
            Ok(end) => (end.outcome, end.ready),
            Err(err) => {
                debug::log(&format!("gateway error: {err:#}"));
                let _ = ui_tx.send(AppEvent::Error(format!("gateway: {err:#}")));
                (SessionOutcome::Retry, false)
            }
        };

        if ready {
            failures = 0;
        }

        match outcome {
            SessionOutcome::Resume(next) => {
                debug::log("gateway: resuming the session");
                resume = Some(next);
            }
            SessionOutcome::Fresh => {
                debug::log("gateway: opening a fresh session");
                resume = None;
                state::clear_session();
            }
            SessionOutcome::Retry => {}
            SessionOutcome::DisallowedIntents => {
                if intents & GUILD_MEMBERS_INTENT != 0 {
                    debug::log("gateway: disallowed intents, dropping GUILD_MEMBERS and retrying");
                    intents &= !GUILD_MEMBERS_INTENT;
                    resume = None;
                    state::clear_session();
                    let _ = ui_tx.send(AppEvent::Status(
                        "member intent is disabled for this app".into(),
                    ));
                    continue;
                }
                if intents & PRESENCE_INTENT != 0 {
                    debug::log("gateway: disallowed intents, dropping GUILD_PRESENCES and retrying");
                    intents &= !PRESENCE_INTENT;
                    resume = None;
                    state::clear_session();
                    let _ = ui_tx.send(AppEvent::Status(
                        "presence intent is disabled for this app".into(),
                    ));
                    continue;
                }
                if intents & MESSAGE_CONTENT_INTENT != 0 {
                    debug::log("gateway: disallowed intents, dropping MESSAGE_CONTENT and retrying");
                    intents &= !MESSAGE_CONTENT_INTENT;
                    resume = None;
                    state::clear_session();
                    let _ = ui_tx.send(AppEvent::Status(
                        "retrying without the MESSAGE_CONTENT intent".into(),
                    ));
                    continue;
                }
                let _ = ui_tx.send(AppEvent::Fatal(
                    "Discord rejected the requested intents for this token".into(),
                ));
                return;
            }
            SessionOutcome::Fatal(message) => {
                debug::log(&format!("gateway: fatal: {message}"));
                let _ = ui_tx.send(AppEvent::Fatal(message));
                return;
            }
        }

        failures = failures.saturating_add(1);
        let delay_ms = backoff_delay_ms(failures);
        let _ = ui_tx.send(AppEvent::Status(format!(
            "reconnecting in {:.1}s…",
            delay_ms as f64 / 1000.0
        )));
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
}

/// Exponential backoff with jitter: 1s, 2s, 4s, 8s, 16s, capped at 30s.
fn backoff_delay_ms(failures: u32) -> u64 {
    let exponent = failures.saturating_sub(1).min(4);
    let base = 1000u64 << exponent;
    let jitter = rand::random::<u64>() % 500;
    (base + jitter).min(30_000)
}

async fn drive_session(
    config: &Config,
    rest: &Rest,
    cmd_rx: &mut UnboundedReceiver<ClientCommand>,
    ui_tx: &UnboundedSender<AppEvent>,
    resume: Option<ResumeState>,
    intents: u64,
) -> Result<SessionEnd> {
    let gateway = match &resume {
        Some(state) => state.url.clone(),
        None => rest.gateway_url().await?,
    };
    let url = format!("{}/?v=10&encoding=json", gateway.trim_end_matches('/'));
    debug::log(&format!("gateway: connecting to {url}"));

    let (socket, _) = connect_async(url.as_str())
        .await
        .context("could not connect to the gateway")?;
    let (mut sink, mut stream) = socket.split();

    let hello = read_payload(&mut stream)
        .await?
        .ok_or_else(|| anyhow!("gateway closed the connection before HELLO"))?;
    if hello["op"].as_u64() != Some(10) {
        return Err(anyhow!("unexpected first gateway payload: {hello}"));
    }
    let heartbeat_ms = hello["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250);

    match &resume {
        Some(state) => {
            debug::log(&format!(
                "gateway: resuming session {} at seq {}",
                state.session_id, state.seq
            ));
            send_json(
                &mut sink,
                json!({
                    "op": 6,
                    "d": {
                        "token": config.token,
                        "session_id": state.session_id,
                        "seq": state.seq,
                    }
                }),
            )
            .await?;
        }
        None => {
            send_json(
                &mut sink,
                json!({
                    "op": 2,
                    "d": {
                        "token": config.token,
                        "intents": intents,
                        "properties": {
                            "os": std::env::consts::OS,
                            "browser": "lumen",
                            "device": "lumen",
                        }
                    }
                }),
            )
            .await?;
            let _ = ui_tx.send(AppEvent::Status("identifying…".into()));
        }
    }

    let mut seq = resume.as_ref().map(|state| state.seq).unwrap_or(0);
    let mut session_id = resume
        .as_ref()
        .map(|state| state.session_id.clone())
        .unwrap_or_default();
    let mut resume_url = resume
        .as_ref()
        .map(|state| state.url.clone())
        .unwrap_or_default();
    let mut identified = resume.is_some();
    let mut ready_seen = false;
    let mut acked = true;
    let mut my_user_id = String::new();
    let mut voice_session_id: Option<String> = None;
    let mut voice_handle: Option<tokio::task::JoinHandle<()>> = None;
    let voice_mute = Arc::new(AtomicBool::new(false));
    let voice_deaf = Arc::new(AtomicBool::new(false));

    let mut heartbeat = tokio::time::interval(Duration::from_millis(heartbeat_ms));
    heartbeat.tick().await; // the first tick fires immediately

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !acked {
                    debug::log("gateway: heartbeat was not acknowledged, reconnecting");
                    return Ok(SessionEnd {
                        outcome: reconnect(&session_id, &resume_url, &gateway, seq, identified),
                        ready: ready_seen,
                    });
                }
                send_json(&mut sink, json!({ "op": 1, "d": seq })).await?;
                acked = false;
            }

            incoming = stream.next() => {
                let Some(incoming) = incoming else {
                    debug::log("gateway: socket closed by the server");
                    return Ok(SessionEnd {
                        outcome: reconnect(&session_id, &resume_url, &gateway, seq, identified),
                        ready: ready_seen,
                    });
                };
                let message = incoming.context("gateway websocket error")?;

                match message {
                    WsMessage::Text(text) => {
                        let payload: Value = serde_json::from_str(text.as_str())
                            .context("failed to parse a gateway payload")?;
                        if let Some(value) = payload["s"].as_u64() {
                            seq = value;
                        }
                        let op = payload["op"].as_u64().unwrap_or(0);

                        match op {
                            0 => {
                                let event = payload["t"].as_str().unwrap_or("");
                                let data = &payload["d"];
                                match event {
                                    "READY" => {
                                        match serde_json::from_value::<ReadyPayload>(data.clone()) {
                                            Ok(ready) => {
                                                session_id = ready.session_id.clone();
                                                if let Some(url) = ready.resume_gateway_url.clone() {
                                                    resume_url = url;
                                                }
                                                identified = true;
                                                ready_seen = true;
                                                my_user_id = ready.user.id.clone();
                                                state::save_session(&SavedSession {
                                                    resume_url: resume_url.clone(),
                                                    session_id: session_id.clone(),
                                                    seq,
                                                    saved_at: chrono::Utc::now().timestamp(),
                                                });
                                                debug::log(&format!(
                                                    "gateway: READY as {} ({})",
                                                    ready.user.handle(),
                                                    ready.user.id
                                                ));
                                                let _ = ui_tx.send(AppEvent::Ready {
                                                    user: ready.user,
                                                    dms: ready.private_channels,
                                                });
                                                handle_command(ClientCommand::FetchGuilds, rest, ui_tx);
                                            }
                                            Err(err) => {
                                                debug::log(&format!("gateway: bad READY payload: {err}"));
                                            }
                                        }
                                    }
                                    "GUILD_CREATE" => {
                                        if let Ok(guild) =
                                            serde_json::from_value::<GuildPayload>(data.clone())
                                        {
                                            if !guild.channels.is_empty() {
                                                let _ = ui_tx.send(AppEvent::Channels {
                                                    guild_id: guild.id.clone(),
                                                    channels: guild.channels,
                                                });
                                            }
                                            if !guild.members.is_empty() {
                                                let _ = ui_tx.send(AppEvent::Members {
                                                    guild_id: guild.id.clone(),
                                                    members: guild.members,
                                                });
                                            }
                                            if !guild.presences.is_empty() {
                                                let _ = ui_tx.send(AppEvent::Presences {
                                                    guild_id: guild.id,
                                                    presences: guild.presences,
                                                });
                                            }
                                        }
                                    }
                                    "MESSAGE_CREATE" => {
                                        if let Ok(message) =
                                            serde_json::from_value::<Message>(data.clone())
                                        {
                                            let _ = ui_tx.send(AppEvent::Message(message));
                                        }
                                    }
                                    "MESSAGE_UPDATE" => {
                                        if let Ok(message) =
                                            serde_json::from_value::<Message>(data.clone())
                                        {
                                            let _ = ui_tx.send(AppEvent::MessageUpdate(message));
                                        }
                                    }
                                    "MESSAGE_DELETE" => {
                                        if let Ok(deleted) =
                                            serde_json::from_value::<DeletedMessage>(data.clone())
                                        {
                                            let _ = ui_tx.send(AppEvent::MessageDelete {
                                                channel_id: deleted.channel_id,
                                                message_id: deleted.id,
                                            });
                                        }
                                    }
                                    "GUILD_MEMBERS_CHUNK" => {
                                        if let Ok(chunk) =
                                            serde_json::from_value::<MemberChunk>(data.clone())
                                        {
                                            if !chunk.members.is_empty() {
                                                let _ = ui_tx.send(AppEvent::MembersChunk {
                                                    guild_id: chunk.guild_id.clone(),
                                                    members: chunk.members,
                                                    chunk_index: chunk.chunk_index,
                                                    chunk_count: chunk.chunk_count,
                                                });
                                            }
                                            if !chunk.presences.is_empty() {
                                                let _ = ui_tx.send(AppEvent::Presences {
                                                    guild_id: chunk.guild_id,
                                                    presences: chunk.presences,
                                                });
                                            }
                                        }
                                    }
                                    "PRESENCE_UPDATE" => {
                                        if let Ok(presence) =
                                            serde_json::from_value::<Presence>(data.clone())
                                        {
                                            if let Some(guild_id) = data["guild_id"].as_str() {
                                                let _ = ui_tx.send(AppEvent::Presences {
                                                    guild_id: guild_id.to_string(),
                                                    presences: vec![presence],
                                                });
                                            }
                                        }
                                    }
                                    "MESSAGE_REACTION_ADD" => {
                                        if let Some(event) = reaction_event(data, true) {
                                            let _ = ui_tx.send(event);
                                        }
                                    }
                                    "MESSAGE_REACTION_REMOVE" => {
                                        if let Some(event) = reaction_event(data, false) {
                                            let _ = ui_tx.send(event);
                                        }
                                    }
                                    "VOICE_STATE_UPDATE" => {
                                        let user_id = data["user_id"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_string();
                                        let guild_id = data["guild_id"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_string();
                                        let channel_id = data["channel_id"]
                                            .as_str()
                                            .map(str::to_string);
                                        let session_id = data["session_id"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_string();
                                        let self_mute =
                                            data["self_mute"].as_bool().unwrap_or(false);
                                        let self_deaf =
                                            data["self_deaf"].as_bool().unwrap_or(false);
                                        let name = data["member"]["user"]["global_name"]
                                            .as_str()
                                            .or_else(|| {
                                                data["member"]["user"]["username"].as_str()
                                            })
                                            .map(str::to_string);

                                        let _ = ui_tx.send(AppEvent::VoiceState {
                                            guild_id: guild_id.clone(),
                                            channel_id: channel_id.clone(),
                                            user_id: user_id.clone(),
                                            name,
                                            self_mute,
                                            self_deaf,
                                        });

                                        if !my_user_id.is_empty() && user_id == my_user_id {
                                            if channel_id.is_some() {
                                                voice_session_id = Some(session_id);
                                            } else {
                                                voice_session_id = None;
                                                if let Some(handle) = voice_handle.take() {
                                                    handle.abort();
                                                }
                                                let _ = ui_tx.send(AppEvent::VoiceStatus(
                                                    "голос: отключено".into(),
                                                ));
                                            }
                                        }
                                    }
                                    "VOICE_SERVER_UPDATE" => {
                                        let guild_id = data["guild_id"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_string();
                                        let endpoint = data["endpoint"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_string();
                                        let token = data["token"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_string();

                                        if !endpoint.is_empty() {
                                            if let Some(handle) = voice_handle.take() {
                                                handle.abort();
                                            }
                                            if let Some(session_id) =
                                                voice_session_id.clone()
                                            {
                                                let ui = ui_tx.clone();
                                                let _ = ui_tx.send(AppEvent::VoiceStatus(
                                                    "голос: подключаюсь…".into(),
                                                ));
                                                voice_handle = Some(tokio::spawn(
                                                    voice::run(
                                                        endpoint,
                                                        guild_id,
                                                        my_user_id.clone(),
                                                        session_id,
                                                        token,
                                                        ui,
                                                        voice_mute.clone(),
                                                        voice_deaf.clone(),
                                                    ),
                                                ));
                                            }
                                        }
                                    }
                                    "TYPING_START" => {
                                        if let Ok(typing) =
                                            serde_json::from_value::<TypingPayload>(data.clone())
                                        {
                                            let name = typing
                                                .member
                                                .and_then(|member| member.user)
                                                .map(|user| user.display_name());
                                            let _ = ui_tx.send(AppEvent::Typing {
                                                channel_id: typing.channel_id,
                                                user_id: typing.user_id,
                                                name,
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            1 => {
                                // The gateway asks for an immediate heartbeat.
                                send_json(&mut sink, json!({ "op": 1, "d": seq })).await?;
                            }
                            7 => {
                                debug::log("gateway: reconnect requested");
                                return Ok(SessionEnd {
                                    outcome: reconnect(&session_id, &resume_url, &gateway, seq, identified),
                                    ready: ready_seen,
                                });
                            }
                            9 => {
                                let can_resume = payload["d"].as_bool().unwrap_or(false);
                                debug::log(&format!("gateway: invalid session (resumable={can_resume})"));
                                if can_resume && identified {
                                    return Ok(SessionEnd {
                                        outcome: reconnect(&session_id, &resume_url, &gateway, seq, identified),
                                        ready: ready_seen,
                                    });
                                }
                                return Ok(SessionEnd {
                                    outcome: SessionOutcome::Fresh,
                                    ready: ready_seen,
                                });
                            }
                            11 => {
                                acked = true;
                            }
                            _ => {}
                        }
                    }
                    WsMessage::Close(frame) => {
                        let code = frame
                            .as_ref()
                            .map(|frame| u16::from(frame.code))
                            .unwrap_or(1000);
                        let reason = frame
                            .as_ref()
                            .map(|frame| {
                                String::from_utf8_lossy(frame.reason.as_bytes()).into_owned()
                            })
                            .unwrap_or_default();
                        debug::log(&format!("gateway: close code {code} {reason}"));

                        let outcome = match code {
                            4004 => SessionOutcome::Fatal(
                                "authentication failed: the token is invalid (4004)".into(),
                            ),
                            4013 | 4014 => SessionOutcome::DisallowedIntents,
                            4007 | 4009 | 4000 | 1000 | 1001 => SessionOutcome::Fresh,
                            _ => reconnect(&session_id, &resume_url, &gateway, seq, identified),
                        };
                        return Ok(SessionEnd {
                            outcome,
                            ready: ready_seen,
                        });
                    }
                    _ => {}
                }
            }

            command = cmd_rx.recv() => {
                match command {
                    Some(ClientCommand::FetchMembers { guild_id }) => {
                        if intents & GUILD_MEMBERS_INTENT != 0 {
                            debug::log(&format!("gateway: requesting members of {guild_id}"));
                            send_json(&mut sink, json!({
                                "op": 8,
                                "d": {
                                    "guild_id": guild_id,
                                    "query": "",
                                    "limit": 0,
                                    "presences": true,
                                }
                            })).await?;
                        } else {
                            handle_command(ClientCommand::FetchMembers { guild_id }, rest, ui_tx);
                        }
                    }
                    Some(ClientCommand::JoinVoice {
                        guild_id,
                        channel_id,
                        self_mute,
                        self_deaf,
                    }) => {
                        voice_mute.store(self_mute, Ordering::Relaxed);
                        voice_deaf.store(self_deaf, Ordering::Relaxed);
                        send_json(&mut sink, json!({
                            "op": 4,
                            "d": {
                                "guild_id": guild_id,
                                "channel_id": channel_id,
                                "self_mute": self_mute,
                                "self_deaf": self_deaf,
                            }
                        })).await?;
                    }
                    Some(ClientCommand::UpdateVoice {
                        guild_id,
                        channel_id,
                        self_mute,
                        self_deaf,
                    }) => {
                        voice_mute.store(self_mute, Ordering::Relaxed);
                        voice_deaf.store(self_deaf, Ordering::Relaxed);
                        send_json(&mut sink, json!({
                            "op": 4,
                            "d": {
                                "guild_id": guild_id,
                                "channel_id": channel_id,
                                "self_mute": self_mute,
                                "self_deaf": self_deaf,
                            }
                        })).await?;
                    }
                    Some(ClientCommand::LeaveVoice { guild_id }) => {
                        send_json(&mut sink, json!({
                            "op": 4,
                            "d": {
                                "guild_id": guild_id,
                                "channel_id": serde_json::Value::Null,
                                "self_mute": false,
                                "self_deaf": false,
                            }
                        })).await?;
                        if let Some(handle) = voice_handle.take() {
                            handle.abort();
                        }
                        voice_session_id = None;
                        voice_mute.store(false, Ordering::Relaxed);
                        voice_deaf.store(false, Ordering::Relaxed);
                    }
                    Some(command) => handle_command(command, rest, ui_tx),
                    None => return Ok(SessionEnd {
                        outcome: SessionOutcome::Fresh,
                        ready: ready_seen,
                    }),
                }
            }
        }
    }
}

fn reconnect(
    session_id: &str,
    resume_url: &str,
    gateway: &str,
    seq: u64,
    identified: bool,
) -> SessionOutcome {
    if !identified || session_id.is_empty() {
        return SessionOutcome::Fresh;
    }

    let url = if resume_url.is_empty() {
        gateway.to_string()
    } else {
        resume_url.to_string()
    };

    state::save_session(&SavedSession {
        resume_url: url.clone(),
        session_id: session_id.to_string(),
        seq,
        saved_at: chrono::Utc::now().timestamp(),
    });

    SessionOutcome::Resume(ResumeState {
        url,
        session_id: session_id.to_string(),
        seq,
    })
}

fn reaction_event(data: &Value, add: bool) -> Option<AppEvent> {
    let channel_id = data["channel_id"].as_str()?.to_string();
    let message_id = data["message_id"].as_str()?.to_string();
    let user_id = data["user_id"].as_str()?.to_string();
    let emoji: Emoji = serde_json::from_value(data["emoji"].clone()).ok()?;
    Some(AppEvent::Reaction {
        channel_id,
        message_id,
        emoji: emoji.display(),
        add,
        user_id,
    })
}

fn handle_command(command: ClientCommand, rest: &Rest, ui_tx: &UnboundedSender<AppEvent>) {    let rest = rest.clone();
    let ui_tx = ui_tx.clone();

    tokio::spawn(async move {
        match command {
            ClientCommand::FetchGuilds => match rest.my_guilds().await {
                Ok(guilds) => {
                    let _ = ui_tx.send(AppEvent::Guilds(guilds));
                }
                Err(err) => {
                    let _ = ui_tx.send(AppEvent::Error(format!("guilds: {err:#}")));
                }
            },
            ClientCommand::FetchChannels { guild_id } => match rest.guild_channels(&guild_id).await {
                Ok(channels) => {
                    let _ = ui_tx.send(AppEvent::Channels { guild_id, channels });
                }
                Err(err) => {
                    let _ = ui_tx.send(AppEvent::Error(format!("channels: {err:#}")));
                }
            },
            ClientCommand::FetchMembers { guild_id } => {
                match rest.guild_members(&guild_id, 100).await {
                    Ok(members) => {
                        let _ = ui_tx.send(AppEvent::Members { guild_id, members });
                    }
                    Err(err) => {
                        debug::log(&format!("members: {err:#}"));
                    }
                }
            }
            ClientCommand::FetchMessages { channel_id } => {
                match rest.channel_messages(&channel_id, 50).await {
                    Ok(mut messages) => {
                        messages.reverse();
                        let _ = ui_tx.send(AppEvent::History {
                            channel_id,
                            messages,
                            older: false,
                        });
                    }
                    Err(err) => {
                        let _ = ui_tx.send(AppEvent::Error(format!("history: {err:#}")));
                    }
                }
            }
            ClientCommand::FetchOlder { channel_id, before } => {
                match rest.channel_messages_before(&channel_id, &before, 50).await {
                    Ok(mut messages) => {
                        messages.reverse();
                        let _ = ui_tx.send(AppEvent::History {
                            channel_id,
                            messages,
                            older: true,
                        });
                    }
                    Err(err) => {
                        let _ = ui_tx.send(AppEvent::Error(format!("older history: {err:#}")));
                    }
                }
            }
            ClientCommand::SendMessage {
                channel_id,
                content,
                reply_to,
            } => match rest
                .send_message(&channel_id, &content, reply_to.as_deref())
                .await
            {
                Ok(message) => {
                    let _ = ui_tx.send(AppEvent::Message(message));
                }
                Err(err) => {
                    let _ = ui_tx.send(AppEvent::Error(format!("send: {err:#}")));
                }
            },
            ClientCommand::DeleteMessage {
                channel_id,
                message_id,
            } => match rest.delete_message(&channel_id, &message_id).await {
                Ok(()) => {
                    let _ = ui_tx.send(AppEvent::MessageDelete {
                        channel_id,
                        message_id,
                    });
                }
                Err(err) => {
                    let _ = ui_tx.send(AppEvent::Error(format!("delete: {err:#}")));
                }
            },
            ClientCommand::ToggleReaction {
                channel_id,
                message_id,
                emoji,
                add,
            } => {
                let outcome = if add {
                    rest.add_reaction(&channel_id, &message_id, &emoji).await
                } else {
                    rest.remove_reaction(&channel_id, &message_id, &emoji).await
                };

                match outcome {
                    Ok(()) => {
                        let _ = ui_tx.send(AppEvent::Reaction {
                            channel_id,
                            message_id,
                            emoji,
                            add,
                            user_id: String::new(),
                        });
                    }
                    Err(err) => {
                        let _ = ui_tx.send(AppEvent::Error(format!("reaction: {err:#}")));
                    }
                }
            }
            ClientCommand::JoinVoice { .. }
            | ClientCommand::UpdateVoice { .. }
            | ClientCommand::LeaveVoice { .. } => {}
        }
    });
}

async fn read_payload(stream: &mut WsStream) -> Result<Option<Value>> {
    while let Some(message) = stream.next().await {
        let message = message.context("gateway websocket error while waiting for HELLO")?;
        if let WsMessage::Text(text) = message {
            return Ok(Some(serde_json::from_str(text.as_str())?));
        }
    }
    Ok(None)
}

async fn send_json(sink: &mut WsSink, value: Value) -> Result<()> {
    sink.send(WsMessage::Text(value.to_string().into()))
        .await
        .context("failed to send a gateway payload")
}

#[cfg(test)]
mod smoke {
    use super::*;

    /// Talks to the real Discord REST API and gateway without a token.
    /// Run with: cargo test -- --ignored
    #[tokio::test]
    #[ignore = "hits the real Discord API (network required)"]
    async fn gateway_url_and_hello() {
        let rest = Rest::new("not-a-real-token".to_string(), false).expect("rest client");
        let url = rest.gateway_url().await.expect("gateway url");
        assert!(url.starts_with("wss://"), "unexpected gateway url: {url}");

        let (socket, _) = connect_async(format!("{url}/?v=10&encoding=json"))
            .await
            .expect("websocket handshake");
        let (_, mut stream) = socket.split();

        let hello = read_payload(&mut stream)
            .await
            .expect("read payload")
            .expect("gateway closed before HELLO");
        assert_eq!(hello["op"].as_u64(), Some(10), "expected HELLO: {hello}");
        assert!(
            hello["d"]["heartbeat_interval"].as_u64().unwrap_or(0) > 0,
            "missing heartbeat interval: {hello}"
        );
    }

    /// The full session loop: connect, HELLO, IDENTIFY with a bad token, expect 4004.
    #[tokio::test]
    #[ignore = "hits the real Discord API (network required)"]
    async fn bad_token_is_rejected_with_4004() {
        let config = Config {
            token: "this-token-is-definitely-invalid".to_string(),
            is_bot: false,
        };
        let rest = Rest::new(config.token.clone(), config.is_bot).expect("rest client");
        let (_cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ui_tx, _ui_rx) = tokio::sync::mpsc::unbounded_channel();

        let end = tokio::time::timeout(
            Duration::from_secs(30),
            drive_session(&config, &rest, &mut cmd_rx, &ui_tx, None, INTENTS),
        )
        .await
        .expect("gateway session timed out")
        .expect("gateway session failed");

        match end.outcome {
            SessionOutcome::Fatal(message) => {
                assert!(message.contains("4004"), "unexpected message: {message}");
            }
            other => panic!("expected a fatal 4004, got {other:?}"),
        }
    }
}
