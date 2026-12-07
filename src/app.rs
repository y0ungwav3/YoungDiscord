use std::collections::HashMap;
use std::collections::HashSet;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;
use tokio::sync::mpsc::UnboundedSender;

use crate::discord::gateway::ClientCommand;
use crate::discord::model::{Channel, GuildInfo, Message, User};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Guilds,
    Channels,
    Input,
}

#[derive(Debug, Clone)]
pub struct Guild {
    pub id: String,
    pub name: String,
    pub channels: Vec<Channel>,
    pub loaded: bool,
}

#[derive(Debug, Clone)]
pub struct TypingState {
    pub name: String,
    pub at: Instant,
}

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
    Typing {
        channel_id: String,
        user_id: String,
        name: Option<String>,
    },
    Error(String),
    Fatal(String),
}

pub struct App {
    pub user: Option<User>,
    pub status: String,
    pub guilds: Vec<Guild>,
    pub guild_idx: usize,
    pub channel_idx: usize,
    pub guild_list_state: ListState,
    pub channel_list_state: ListState,
    pub messages: Vec<Message>,
    pub current_channel: Option<String>,
    pub input: String,
    pub editing: bool,
    pub focus: Focus,
    pub quit: bool,
    /// How many lines the chat pane is scrolled up from the bottom.
    pub scroll: usize,
    pub max_scroll: usize,
    pub show_help: bool,
    /// Last opened server and channel, restored across restarts.
    pub last_guild_id: Option<String>,
    pub last_channel_id: Option<String>,
    pub loading_history: bool,
    pub history_exhausted: bool,
    /// Height of the rendered chat on the last draw. Used to keep the viewport
    /// stable when older messages are prepended.
    pub total_lines: usize,
    pub adjust_scroll_on_next_draw: bool,
    pub typing: Option<TypingState>,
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
            status: "connecting to Discord…".into(),
            guilds: Vec::new(),
            guild_idx: 0,
            channel_idx: 0,
            guild_list_state: ListState::default(),
            channel_list_state: ListState::default(),
            messages: Vec::new(),
            current_channel: None,
            input: String::new(),
            editing: false,
            focus: Focus::Guilds,
            quit: false,
            scroll: 0,
            max_scroll: 0,
            show_help: false,
            last_guild_id: saved.guild_id,
            last_channel_id: saved.channel_id,
            loading_history: false,
            history_exhausted: false,
            total_lines: 0,
            adjust_scroll_on_next_draw: false,
            typing: None,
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
                            channels,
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
                channels.retain(|channel| channel.kind == 0);

                let preferred = self
                    .last_channel_id
                    .as_ref()
                    .and_then(|id| channels.iter().position(|channel| &channel.id == id));

                if let Some(guild) = self.guilds.iter_mut().find(|guild| guild.id == guild_id) {
                    guild.channels = channels;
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
                    self.adjust_scroll_on_next_draw = true;
                } else {
                    self.loading_history = false;
                    self.history_exhausted = messages.len() < 50;
                    self.messages = messages;
                    self.scroll = 0;
                    self.total_lines = 0;
                }
            }
            AppEvent::Message(message) => {
                if self.current_channel.as_deref() != Some(message.channel_id.as_str()) {
                    return;
                }
                if self.messages.iter().any(|existing| existing.id == message.id) {
                    return;
                }
                self.messages.push(message);
                self.typing = None;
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

        self.sync_list_states();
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
                merged.push(guild);
            } else {
                merged.push(Guild {
                    id: info.id,
                    name: info.name,
                    channels: Vec::new(),
                    loaded: false,
                });
            }
        }

        self.guilds = merged;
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
        self.scroll = 0;
        self.total_lines = 0;
        self.loading_history = false;
        self.history_exhausted = false;
        self.adjust_scroll_on_next_draw = false;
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

    fn sync_list_states(&mut self) {
        self.guild_list_state.select(if self.guilds.is_empty() {
            None
        } else {
            Some(self.guild_idx.min(self.guilds.len() - 1))
        });

        let channels = self.channels().len();
        self.channel_list_state.select(if channels == 0 {
            None
        } else {
            Some(self.channel_idx.min(channels - 1))
        });
    }

    // ---------------------------------------------------------------- keyboard

    pub fn handle_key(&mut self, key: KeyEvent, tx: &UnboundedSender<ClientCommand>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q')) {
            self.quit = true;
            return;
        }

        if self.show_help {
            self.show_help = false;
            return;
        }

        if self.editing {
            match key.code {
                KeyCode::Esc => self.editing = false,
                KeyCode::Enter => {
                    let content = self.input.trim_end().to_string();
                    if let (false, Some(channel_id)) = (content.is_empty(), self.current_channel.clone()) {
                        let _ = tx.send(ClientCommand::SendMessage {
                            channel_id,
                            content,
                        });
                        self.input.clear();
                        self.scroll = 0;
                    }
                }
                KeyCode::Backspace => {
                    self.input.pop();
                }
                KeyCode::Char(ch) => self.input.push(ch),
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('i') => self.editing = true,
            KeyCode::Tab => self.focus = self.next_focus(),
            KeyCode::BackTab => self.focus = self.previous_focus(),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1, tx),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1, tx),
            KeyCode::Enter => self.activate(tx),
            KeyCode::PageUp => self.scroll_up(3, tx),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(3),
            KeyCode::Home => {
                self.scroll = self.max_scroll;
                self.maybe_load_older(tx);
            }
            KeyCode::End => self.scroll = 0,
            KeyCode::Char('r') => self.refresh(tx),
            _ => {}
        }
    }

    fn next_focus(&self) -> Focus {
        match self.focus {
            Focus::Guilds => Focus::Channels,
            Focus::Channels => Focus::Input,
            Focus::Input => Focus::Guilds,
        }
    }

    fn previous_focus(&self) -> Focus {
        match self.focus {
            Focus::Guilds => Focus::Input,
            Focus::Channels => Focus::Guilds,
            Focus::Input => Focus::Channels,
        }
    }

    fn move_selection(&mut self, delta: isize, tx: &UnboundedSender<ClientCommand>) {
        match self.focus {
            Focus::Guilds => {
                if self.guilds.is_empty() {
                    return;
                }
                let max = self.guilds.len() as isize - 1;
                let next = (self.guild_idx as isize + delta).clamp(0, max) as usize;
                if next != self.guild_idx {
                    self.guild_idx = next;
                    self.last_guild_id = self.guilds.get(next).map(|guild| guild.id.clone());
                    self.channel_idx = 0;
                    self.current_channel = None;
                    self.messages.clear();
                    self.ensure_channels(tx);
                    self.persist_selection();
                }
            }
            Focus::Channels => {
                let count = self.channels().len();
                if count == 0 {
                    return;
                }
                let max = count as isize - 1;
                let next = (self.channel_idx as isize + delta).clamp(0, max) as usize;
                if next != self.channel_idx {
                    self.channel_idx = next;
                    self.open_selected(tx);
                }
            }
            Focus::Input => {}
        }
    }

    fn activate(&mut self, tx: &UnboundedSender<ClientCommand>) {
        match self.focus {
            Focus::Guilds => {
                self.focus = Focus::Channels;
                self.open_selected(tx);
            }
            Focus::Channels => {
                self.open_selected(tx);
                self.focus = Focus::Input;
                self.editing = true;
            }
            Focus::Input => self.editing = true,
        }
    }

    fn refresh(&mut self, tx: &UnboundedSender<ClientCommand>) {
        if let Some(guild) = self.guilds.get(self.guild_idx) {
            let _ = tx.send(ClientCommand::FetchChannels {
                guild_id: guild.id.clone(),
            });
        }
        if let Some(channel_id) = self.current_channel.clone() {
            let _ = tx.send(ClientCommand::FetchMessages { channel_id });
        }
    }

    fn scroll_up(&mut self, amount: usize, tx: &UnboundedSender<ClientCommand>) {
        self.scroll = (self.scroll + amount).min(self.max_scroll);
        self.maybe_load_older(tx);
    }

    /// Loads the next older page when the user is already at the top.
    fn maybe_load_older(&mut self, tx: &UnboundedSender<ClientCommand>) {
        if self.loading_history || self.history_exhausted || self.scroll < self.max_scroll {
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
