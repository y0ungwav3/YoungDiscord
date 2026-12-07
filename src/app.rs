use std::collections::{HashMap, HashSet};
use std::time::Instant;

use tokio::sync::mpsc::UnboundedSender;

use crate::discord::gateway::ClientCommand;
use crate::discord::model::{Channel, GuildInfo, Member, Message, Presence, User};

#[derive(Debug, Clone)]
pub struct PresenceInfo {
    pub status: String,
    pub activity: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Guild {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub channels: Vec<Channel>,
    pub voice_channels: Vec<Channel>,
    pub members: Vec<Member>,
    pub members_loaded: bool,
    pub presences: HashMap<String, PresenceInfo>,
    pub loaded: bool,
}

#[derive(Debug, Clone)]
pub struct VoiceParticipant {
    pub user_id: String,
    pub name: String,
    pub mute: bool,
    pub deaf: bool,
}

#[derive(Debug, Clone)]
pub struct TypingState {
    pub name: String,
    pub at: Instant,
}

/// Events produced by the Discord side and consumed by the UI.
#[derive(Debug)]
pub enum AppEvent {
    Status(String),
    Ready {
        user: User,
        dms: Vec<Channel>,
    },
    Guilds(Vec<GuildInfo>),
    Channels {
        guild_id: String,
        channels: Vec<Channel>,
    },
    Members {
        guild_id: String,
        members: Vec<Member>,
    },
    MembersChunk {
        guild_id: String,
        members: Vec<Member>,
        chunk_index: u32,
        chunk_count: u32,
    },
    Presences {
        guild_id: String,
        presences: Vec<Presence>,
    },
    History {
        channel_id: String,
        messages: Vec<Message>,
        older: bool,
    },
    Message(Message),
    MessageUpdate(Message),
    MessageDelete {
        channel_id: String,
        message_id: String,
    },
    Reaction {
        channel_id: String,
        message_id: String,
        emoji: String,
        add: bool,
        user_id: String,
    },
    Typing {
        channel_id: String,
        user_id: String,
        name: Option<String>,
    },
    VoiceState {
        guild_id: String,
        channel_id: Option<String>,
        user_id: String,
        name: Option<String>,
        self_mute: bool,
        self_deaf: bool,
    },
    VoiceStatus(String),
    Error(String),
    Fatal(String),
}

/// UI-independent client state: servers, channels, messages and selection.
pub struct App {
    pub user: Option<User>,
    pub status: String,
    pub guilds: Vec<Guild>,
    pub guild_idx: usize,
    pub channel_idx: usize,
    pub messages: Vec<Message>,
    pub current_channel: Option<String>,
    /// Last opened server and channel, restored across restarts.
    pub last_guild_id: Option<String>,
    pub last_channel_id: Option<String>,
    pub loading_history: bool,
    pub history_exhausted: bool,
    pub typing: Option<TypingState>,
    /// Presences that arrived before the guild list.
    pub pending_presences: HashMap<String, HashMap<String, PresenceInfo>>,
    pub unread_channels: HashSet<String>,
    pub mention_counts: HashMap<String, u32>,
    pub voice_states: HashMap<String, Vec<VoiceParticipant>>,
    pub voice_channel: Option<String>,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub voice_status: Option<String>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        let saved = crate::state::load_state();
        Self {
            user: None,
            status: "connecting…".into(),
            guilds: Vec::new(),
            guild_idx: 0,
            channel_idx: 0,
            messages: Vec::new(),
            current_channel: None,
            last_guild_id: saved.guild_id,
            last_channel_id: saved.channel_id,
            loading_history: false,
            history_exhausted: false,
            typing: None,
            pending_presences: HashMap::new(),
            unread_channels: HashSet::new(),
            mention_counts: HashMap::new(),
            voice_states: HashMap::new(),
            voice_channel: None,
            self_mute: false,
            self_deaf: false,
            voice_status: None,
        }
    }

    pub fn channels(&self) -> &[Channel] {
        self.guilds
            .get(self.guild_idx)
            .map(|guild| guild.channels.as_slice())
            .unwrap_or(&[])
    }

    pub fn current_channel_name(&self) -> String {
        self.channels()
            .get(self.channel_idx)
            .map(|channel| channel.display_name())
            .unwrap_or_else(|| "no channel".to_string())
    }

    pub fn current_guild_name(&self) -> String {
        self.guilds
            .get(self.guild_idx)
            .map(|guild| guild.name.clone())
            .unwrap_or_default()
    }

    /// `Some("Alice печатает…")` while someone is typing; expires after 8 s.
    pub fn typing_label(&mut self) -> Option<String> {
        if self
            .typing
            .as_ref()
            .map(|typing| typing.at.elapsed().as_secs() >= 8)
            .unwrap_or(false)
        {
            self.typing = None;
        }
        self.typing
            .as_ref()
            .map(|typing| format!("{} печатает…", typing.name))
    }

    // ---------------------------------------------------------------- actions

    pub fn select_guild(&mut self, index: usize, tx: &UnboundedSender<ClientCommand>) {
        if index >= self.guilds.len() || index == self.guild_idx {
            return;
        }
        self.guild_idx = index;
        self.last_guild_id = self.guilds.get(index).map(|guild| guild.id.clone());
        self.channel_idx = 0;
        self.current_channel = None;
        self.messages.clear();
        self.loading_history = false;
        self.history_exhausted = false;
        self.typing = None;
        self.ensure_channels(tx);
        self.ensure_members(tx);
        self.persist_selection();
    }

    pub fn select_channel(&mut self, index: usize, tx: &UnboundedSender<ClientCommand>) {
        if index >= self.channels().len() {
            return;
        }
        self.channel_idx = index;
        self.open_selected(tx);
    }

    pub fn send(
        &mut self,
        content: &str,
        reply_to: Option<String>,
        tx: &UnboundedSender<ClientCommand>,
    ) {
        let content = content.trim_end();
        if content.is_empty() {
            return;
        }
        let Some(channel_id) = self.current_channel.clone() else {
            return;
        };
        let _ = tx.send(ClientCommand::SendMessage {
            channel_id,
            content: content.to_string(),
            reply_to,
        });
    }

    pub fn load_older(&mut self, tx: &UnboundedSender<ClientCommand>) {
        if self.loading_history || self.history_exhausted {
            return;
        }
        let Some(channel_id) = self.current_channel.clone() else {
            return;
        };
        let Some(before) = self.messages.first().map(|message| message.id.clone()) else {
            return;
        };
        self.loading_history = true;
        let _ = tx.send(ClientCommand::FetchOlder { channel_id, before });
    }

    pub fn join_voice(
        &mut self,
        guild_id: &str,
        channel_id: &str,
        tx: &UnboundedSender<ClientCommand>,
    ) {
        self.voice_status = Some("подключение к голосу…".into());
        let _ = tx.send(ClientCommand::JoinVoice {
            guild_id: guild_id.to_string(),
            channel_id: channel_id.to_string(),
            self_mute: self.self_mute,
            self_deaf: self.self_deaf,
        });
    }

    pub fn leave_voice(&mut self, tx: &UnboundedSender<ClientCommand>) {
        if let Some(guild) = self.guilds.get(self.guild_idx) {
            let _ = tx.send(ClientCommand::LeaveVoice {
                guild_id: guild.id.clone(),
            });
        }
        self.voice_channel = None;
        self.voice_status = None;
    }

    pub fn toggle_mute(&mut self, tx: &UnboundedSender<ClientCommand>) {
        self.self_mute = !self.self_mute;
        self.send_voice_update(tx);
    }

    pub fn toggle_deafen(&mut self, tx: &UnboundedSender<ClientCommand>) {
        self.self_deaf = !self.self_deaf;
        if self.self_deaf {
            self.self_mute = true;
        }
        self.send_voice_update(tx);
    }

    fn send_voice_update(&self, tx: &UnboundedSender<ClientCommand>) {
        let (Some(channel_id), Some(guild)) =
            (self.voice_channel.as_ref(), self.guilds.get(self.guild_idx))
        else {
            return;
        };
        let _ = tx.send(ClientCommand::UpdateVoice {
            guild_id: guild.id.clone(),
            channel_id: channel_id.clone(),
            self_mute: self.self_mute,
            self_deaf: self.self_deaf,
        });
    }

    pub fn refresh(&mut self, tx: &UnboundedSender<ClientCommand>) {        if let Some(guild) = self.guilds.get(self.guild_idx) {
            let _ = tx.send(ClientCommand::FetchChannels {
                guild_id: guild.id.clone(),
            });
        }
        if let Some(channel_id) = self.current_channel.clone() {
            let _ = tx.send(ClientCommand::FetchMessages { channel_id });
        }
    }

    // ---------------------------------------------------------------- events

    pub fn handle_event(&mut self, event: AppEvent, tx: &UnboundedSender<ClientCommand>) {
        match event {
            AppEvent::Status(status) => self.status = status,
            AppEvent::Ready { user, dms } => {
                self.user = Some(user);
                self.status = "online".into();
                let mut channels: Vec<Channel> = dms
                    .into_iter()
                    .filter(|channel| matches!(channel.kind, 1 | 3))
                    .collect();
                if !channels.is_empty() {
                    channels.sort_by(|a, b| a.id.cmp(&b.id));
                    self.guilds.retain(|guild| guild.id != "@me");
                    self.guilds.insert(
                        0,
                        Guild {
                            id: "@me".into(),
                            name: "Direct Messages".into(),
                            icon: None,
                            channels,
                            voice_channels: Vec::new(),
                            members: Vec::new(),
                            members_loaded: true,
                            presences: HashMap::new(),
                            loaded: true,
                        },
                    );
                }
            }
            AppEvent::Guilds(guilds) => self.merge_guilds(guilds, tx),
            AppEvent::Channels {
                guild_id,
                mut channels,
            } => {
                sort_channels(&mut channels);

                let mut voice_channels: Vec<Channel> = channels
                    .iter()
                    .filter(|channel| channel.kind == 2)
                    .cloned()
                    .collect();
                voice_channels.sort_by_key(|channel| channel.position);

                channels.retain(|channel| channel.kind == 0);

                let preferred = self
                    .last_channel_id
                    .as_ref()
                    .and_then(|id| channels.iter().position(|channel| &channel.id == id));

                if let Some(guild) = self.guilds.iter_mut().find(|guild| guild.id == guild_id) {
                    guild.channels = channels;
                    guild.voice_channels = voice_channels;
                    guild.loaded = true;
                }

                if self
                    .guilds
                    .get(self.guild_idx)
                    .map(|guild| guild.id == guild_id)
                    .unwrap_or(false)
                {
                    self.channel_idx = preferred.unwrap_or(0);
                    self.current_channel = None;
                    self.open_selected(tx);
                }
            }
            AppEvent::Members { guild_id, members } => {
                if let Some(guild) = self.guilds.iter_mut().find(|guild| guild.id == guild_id) {
                    guild.members = members;
                    guild.members_loaded = true;
                }
            }
            AppEvent::MembersChunk {
                guild_id,
                members,
                chunk_index,
                chunk_count,
            } => {
                if let Some(guild) = self.guilds.iter_mut().find(|guild| guild.id == guild_id) {
                    if chunk_index == 0 {
                        guild.members = members;
                    } else {
                        let existing: HashSet<String> = guild
                            .members
                            .iter()
                            .map(|member| member.user.id.clone())
                            .collect();
                        guild.members.extend(
                            members
                                .into_iter()
                                .filter(|member| !existing.contains(&member.user.id)),
                        );
                    }
                    guild.members_loaded = chunk_index + 1 >= chunk_count;
                }
            }
            AppEvent::Presences {
                guild_id,
                presences,
            } => {
                let mut updates = HashMap::new();
                for presence in presences {
                    let status = if presence.status.is_empty() {
                        "offline".to_string()
                    } else {
                        presence.status.clone()
                    };
                    updates.insert(
                        presence.user.id.clone(),
                        PresenceInfo {
                            status,
                            activity: presence.activity_label(),
                        },
                    );
                }

                if let Some(guild) = self.guilds.iter_mut().find(|guild| guild.id == guild_id) {
                    guild.presences.extend(updates);
                } else {
                    self.pending_presences
                        .entry(guild_id)
                        .or_default()
                        .extend(updates);
                }
            }
            AppEvent::History {
                channel_id,
                messages,
                older,
            } => {
                if self.current_channel.as_deref() != Some(channel_id.as_str()) {
                    return;
                }

                if older {
                    self.loading_history = false;
                    if messages.is_empty() {
                        self.history_exhausted = true;
                        return;
                    }

                    let existing: HashSet<String> =
                        self.messages.iter().map(|message| message.id.clone()).collect();
                    let mut fresh: Vec<Message> = messages
                        .into_iter()
                        .filter(|message| !existing.contains(&message.id))
                        .collect();

                    if fresh.is_empty() {
                        self.history_exhausted = true;
                        return;
                    }

                    fresh.append(&mut self.messages);
                    self.messages = fresh;
                } else {
                    self.loading_history = false;
                    self.history_exhausted = messages.len() < 50;
                    self.messages = messages;
                }
            }
            AppEvent::Message(message) => {
                let is_current =
                    self.current_channel.as_deref() == Some(message.channel_id.as_str());

                if is_current {
                    let channel_id = message.channel_id.clone();
                    self.unread_channels.remove(&channel_id);
                    self.mention_counts.remove(&channel_id);
                    self.typing = None;
                    if !self.messages.iter().any(|existing| existing.id == message.id) {
                        self.messages.push(message);
                    }
                    return;
                }

                self.unread_channels.insert(message.channel_id.clone());

                if let Some(me) = self.user.as_ref().map(|user| user.id.clone()) {
                    if message.author.id != me && mentions_user(&message.content, &me) {
                        *self
                            .mention_counts
                            .entry(message.channel_id.clone())
                            .or_insert(0) += 1;
                    }
                }
            }
            AppEvent::MessageUpdate(message) => {
                if self.current_channel.as_deref() != Some(message.channel_id.as_str()) {
                    return;
                }
                if let Some(slot) = self
                    .messages
                    .iter_mut()
                    .find(|existing| existing.id == message.id)
                {
                    *slot = message;
                }
            }
            AppEvent::MessageDelete {
                channel_id,
                message_id,
            } => {
                if self.current_channel.as_deref() != Some(channel_id.as_str()) {
                    return;
                }
                self.messages.retain(|message| message.id != message_id);
            }
            AppEvent::Reaction {
                channel_id,
                message_id,
                emoji,
                add,
                user_id,
            } => {
                if self.current_channel.as_deref() != Some(channel_id.as_str()) {
                    return;
                }
                let mine = user_id.is_empty()
                    || self
                        .user
                        .as_ref()
                        .map(|user| user.id == user_id)
                        .unwrap_or(false);

                let Some(message) = self
                    .messages
                    .iter_mut()
                    .find(|message| message.id == message_id)
                else {
                    return;
                };

                if add {
                    if let Some(reaction) = message
                        .reactions
                        .iter_mut()
                        .find(|reaction| reaction.emoji.display() == emoji)
                    {
                        reaction.count += 1;
                        if mine {
                            reaction.me = true;
                        }
                    } else {
                        message.reactions.push(crate::discord::model::Reaction {
                            count: 1,
                            me: mine,
                            emoji: crate::discord::model::Emoji {
                                id: None,
                                name: Some(emoji),
                            },
                        });
                    }
                } else if let Some(index) = message
                    .reactions
                    .iter()
                    .position(|reaction| reaction.emoji.display() == emoji)
                {
                    let reaction = &mut message.reactions[index];
                    reaction.count = reaction.count.saturating_sub(1);
                    if mine {
                        reaction.me = false;
                    }
                    if reaction.count == 0 {
                        message.reactions.remove(index);
                    }
                }
            }
            AppEvent::VoiceState {
                guild_id,
                channel_id,
                user_id,
                name,
                self_mute,
                self_deaf,
            } => {
                for participants in self.voice_states.values_mut() {
                    participants.retain(|participant| participant.user_id != user_id);
                }
                self.voice_states.retain(|_, participants| !participants.is_empty());

                let is_me = self
                    .user
                    .as_ref()
                    .map(|user| user.id == user_id)
                    .unwrap_or(false);
                if is_me {
                    self.voice_channel = channel_id.clone();
                    self.self_mute = self_mute;
                    self.self_deaf = self_deaf;
                }

                if let Some(channel_id) = channel_id {
                    let display_name = name
                        .or_else(|| {
                            self.guilds
                                .iter()
                                .find(|guild| guild.id == guild_id)
                                .and_then(|guild| {
                                    guild
                                        .members
                                        .iter()
                                        .find(|member| member.user.id == user_id)
                                        .map(|member| member.display_name())
                                })
                        })
                        .unwrap_or_else(|| "user".to_string());

                    self.voice_states
                        .entry(channel_id)
                        .or_default()
                        .push(VoiceParticipant {
                            user_id,
                            name: display_name,
                            mute: self_mute,
                            deaf: self_deaf,
                        });
                }
            }
            AppEvent::VoiceStatus(status) => self.voice_status = Some(status),
            AppEvent::Typing {
                channel_id,
                user_id,
                name,
            } => {
                if self.current_channel.as_deref() != Some(channel_id.as_str()) {
                    return;
                }
                let name = name
                    .or_else(|| {
                        self.messages
                            .iter()
                            .find(|message| message.author.id == user_id)
                            .map(|message| message.author.display_name())
                    })
                    .unwrap_or_else(|| "кто-то".to_string());
                self.typing = Some(TypingState {
                    name,
                    at: Instant::now(),
                });
            }
            AppEvent::Error(error) => {
                crate::debug::log(&format!("app error: {error}"));
                self.status = format!("error: {error}");
            }
            AppEvent::Fatal(error) => {
                crate::debug::log(&format!("fatal: {error}"));
                self.status = format!("FATAL: {error}");
            }
        }
    }

    fn merge_guilds(&mut self, guilds: Vec<GuildInfo>, tx: &UnboundedSender<ClientCommand>) {
        let selected_id = self.guilds.get(self.guild_idx).map(|guild| guild.id.clone());

        let mut merged: Vec<Guild> = Vec::new();
        if let Some(dms) = self.guilds.iter().find(|guild| guild.id == "@me") {
            merged.push(dms.clone());
        }
        for info in guilds {
            if let Some(existing) = self.guilds.iter().find(|guild| guild.id == info.id) {
                let mut guild = existing.clone();
                guild.name = info.name;
                guild.icon = info.icon;
                merged.push(guild);
            } else {
                merged.push(Guild {
                    id: info.id,
                    name: info.name,
                    icon: info.icon,
                    channels: Vec::new(),
                    voice_channels: Vec::new(),
                    members: Vec::new(),
                    members_loaded: false,
                    presences: HashMap::new(),
                    loaded: false,
                });
            }
        }

        self.guilds = merged;

        for guild in &mut self.guilds {
            if let Some(pending) = self.pending_presences.remove(&guild.id) {
                guild.presences.extend(pending);
            }
        }

        self.status = "online".into();

        let preferred = self
            .last_guild_id
            .clone()
            .filter(|id| self.guilds.iter().any(|guild| &guild.id == id))
            .or_else(|| selected_id.filter(|id| id != "@me"))
            .or_else(|| {
                self.guilds
                    .iter()
                    .find(|guild| guild.id != "@me")
                    .map(|guild| guild.id.clone())
            });

        self.guild_idx = preferred
            .and_then(|id| self.guilds.iter().position(|guild| guild.id == id))
            .unwrap_or(0);

        self.ensure_channels(tx);
        self.ensure_members(tx);
    }

    fn ensure_members(&mut self, tx: &UnboundedSender<ClientCommand>) {
        let Some(guild) = self.guilds.get_mut(self.guild_idx) else {
            return;
        };
        if guild.id == "@me" || guild.members_loaded {
            return;
        }
        guild.members_loaded = true;
        let _ = tx.send(ClientCommand::FetchMembers {
            guild_id: guild.id.clone(),
        });
    }

    fn ensure_channels(&mut self, tx: &UnboundedSender<ClientCommand>) {
        let Some(guild) = self.guilds.get(self.guild_idx) else {
            return;
        };

        if !guild.loaded {
            let _ = tx.send(ClientCommand::FetchChannels {
                guild_id: guild.id.clone(),
            });
            return;
        }

        if !guild.channels.is_empty() && self.current_channel.is_none() {
            self.channel_idx = 0;
            self.open_selected(tx);
        }
    }

    fn open_selected(&mut self, tx: &UnboundedSender<ClientCommand>) {
        let Some(channel) = self
            .guilds
            .get(self.guild_idx)
            .and_then(|guild| guild.channels.get(self.channel_idx))
        else {
            return;
        };

        let channel_id = channel.id.clone();
        if self.current_channel.as_deref() == Some(channel_id.as_str()) {
            return;
        }

        self.current_channel = Some(channel_id.clone());
        self.last_channel_id = Some(channel_id.clone());
        self.messages.clear();
        self.unread_channels.remove(&channel_id);
        self.mention_counts.remove(&channel_id);
        self.loading_history = false;
        self.history_exhausted = false;
        self.typing = None;
        self.persist_selection();
        let _ = tx.send(ClientCommand::FetchMessages { channel_id });
    }

    /// Remembers the current server and channel so the next launch reopens them.
    fn persist_selection(&self) {
        let guild_id = self
            .guilds
            .get(self.guild_idx)
            .map(|guild| guild.id.clone());
        crate::state::save_state(&crate::state::SavedState {
            guild_id,
            channel_id: self.last_channel_id.clone(),
        });
    }
}

fn mentions_user(content: &str, user_id: &str) -> bool {
    if user_id.is_empty() {
        return false;
    }
    content.contains(&format!("<@{user_id}>")) || content.contains(&format!("<@!{user_id}>"))
}

/// Sort channels so that channels inside a category follow that category.
fn sort_channels(channels: &mut [Channel]) {
    let categories: HashMap<String, i64> = channels
        .iter()
        .filter(|channel| channel.kind == 4)
        .map(|channel| (channel.id.clone(), channel.position))
        .collect();

    channels.sort_by(|a, b| {
        let key_a = a
            .parent_id
            .as_ref()
            .and_then(|parent| categories.get(parent).copied())
            .unwrap_or(a.position);
        let key_b = b
            .parent_id
            .as_ref()
            .and_then(|parent| categories.get(parent).copied())
            .unwrap_or(b.position);
        key_a.cmp(&key_b).then(a.position.cmp(&b.position))
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn detects_user_mentions() {
        assert!(super::mentions_user("привет <@123>", "123"));
        assert!(super::mentions_user("привет <@!123>", "123"));
        assert!(!super::mentions_user("привет <@1234>", "123"));
        assert!(!super::mentions_user("привет", ""));
    }
}
