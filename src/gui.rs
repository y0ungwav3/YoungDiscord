use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::{DateTime, Local, NaiveDate};
use eframe::egui::{self, Align2, FontId, Stroke};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::app::{App, AppEvent, Guild, PresenceInfo, VoiceParticipant};
use crate::config::Config;
use crate::discord::gateway::{self, ClientCommand};
use crate::discord::model::{
    Attachment, Channel, Embed, Emoji, Member, Message, Reaction, User,
};
use crate::discord::remote_auth::{self, RemoteAuthEvent};
use crate::discord::rest::Rest;

const ACCENT: egui::Color32 = egui::Color32::from_rgb(88, 101, 242);
const RAIL_BG: egui::Color32 = egui::Color32::from_rgb(30, 31, 34);
const SIDEBAR_BG: egui::Color32 = egui::Color32::from_rgb(43, 45, 49);
const CHAT_BG: egui::Color32 = egui::Color32::from_rgb(49, 51, 56);
const INPUT_BG: egui::Color32 = egui::Color32::from_rgb(56, 58, 64);
const HOVER_BG: egui::Color32 = egui::Color32::from_rgb(53, 55, 60);
const SELECTED_BG: egui::Color32 = egui::Color32::from_rgb(64, 66, 73);
const TEXT: egui::Color32 = egui::Color32::from_rgb(242, 243, 245);
const MUTED: egui::Color32 = egui::Color32::from_rgb(148, 155, 164);
const DIM: egui::Color32 = egui::Color32::from_rgb(110, 116, 126);
const GREEN: egui::Color32 = egui::Color32::from_rgb(35, 165, 90);
const YELLOW: egui::Color32 = egui::Color32::from_rgb(254, 200, 60);
const RED: egui::Color32 = egui::Color32::from_rgb(237, 66, 69);
const LINK: egui::Color32 = egui::Color32::from_rgb(0, 168, 252);

const AUTHOR_COLORS: [egui::Color32; 8] = [
    egui::Color32::from_rgb(237, 66, 69),
    egui::Color32::from_rgb(250, 120, 60),
    egui::Color32::from_rgb(254, 200, 60),
    egui::Color32::from_rgb(87, 242, 135),
    egui::Color32::from_rgb(59, 165, 216),
    egui::Color32::from_rgb(88, 101, 242),
    egui::Color32::from_rgb(160, 120, 240),
    egui::Color32::from_rgb(235, 110, 190),
];

struct ReplyTarget {
    message_id: String,
    author: String,
    snippet: String,
}

enum ChatAction {
    Reply(ReplyTarget),
    Copy(String),
    Delete { message_id: String },
    React { message_id: String, emoji: String },
}

enum ImageLoad {
    Loaded {
        url: String,
        image: egui::ColorImage,
    },
    Failed {
        url: String,
        error: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginMode {
    Token,
    Qr,
}

pub struct Gui {
    app: Option<App>,
    cmd_tx: Option<UnboundedSender<ClientCommand>>,
    ui_tx: UnboundedSender<AppEvent>,
    ui_rx: UnboundedReceiver<AppEvent>,
    runtime: Handle,
    input: String,
    focus_input: bool,
    login_token: String,
    login_bot: bool,
    login_error: Option<String>,
    login_mode: LoginMode,
    qr_image: Option<Vec<Vec<bool>>>,
    qr_status: String,
    qr_rx: Option<UnboundedReceiver<RemoteAuthEvent>>,
    reply_to: Option<ReplyTarget>,
    images: HashMap<String, egui::TextureHandle>,
    image_pending: HashSet<String>,
    image_failed: HashMap<String, Instant>,
    image_tx: UnboundedSender<ImageLoad>,
    image_rx: UnboundedReceiver<ImageLoad>,
}

impl Gui {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: Option<Config>,
        demo: bool,
        runtime: Handle,
        ui_tx: UnboundedSender<AppEvent>,
        ui_rx: UnboundedReceiver<AppEvent>,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        configure_style(&cc.egui_ctx);

        let (image_tx, image_rx) = mpsc::unbounded_channel();
        let mut gui = Self {            app: None,
            cmd_tx: None,
            ui_tx,
            ui_rx,
            runtime,
            input: String::new(),
            focus_input: false,
            login_token: String::new(),
            login_bot: false,
            login_error: None,
            login_mode: LoginMode::Token,
            qr_image: None,
            qr_status: String::new(),
            qr_rx: None,
            reply_to: None,
            images: HashMap::new(),
            image_pending: HashSet::new(),
            image_failed: HashMap::new(),
            image_tx,
            image_rx,
        };

        if demo {
            gui.app = Some(demo_app());
            gui.reply_to = Some(ReplyTarget {
                message_id: "m1".into(),
                author: "Алиса".into(),
                snippet: "Привет! Как тебе Lumen?".into(),
            });
        } else if let Some(config) = config {
            gui.start(config);
        }
        gui
    }

    fn start(&mut self, config: Config) {
        self.qr_rx = None;
        self.qr_image = None;
        self.qr_status.clear();

        match Rest::new(config.token.clone(), config.is_bot) {
            Ok(rest) => {
                let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
                self.cmd_tx = Some(cmd_tx);
                self.app = Some(App::new());
                self.runtime
                    .spawn(gateway::run(config, rest, cmd_rx, self.ui_tx.clone()));
                self.login_error = None;
            }
            Err(err) => self.login_error = Some(format!("{err:#}")),
        }
    }

    fn submit_login(&mut self) {
        let raw = self.login_token.trim();
        if raw.is_empty() {
            self.login_error = Some("Введите токен".into());
            return;
        }
        let is_bot = self.login_bot || raw.starts_with("Bot ");
        let token = raw.strip_prefix("Bot ").unwrap_or(raw).trim().to_string();

        if let Err(err) = crate::config::store_token(&token) {
            crate::debug::log(&format!("could not save the token to the keyring: {err:#}"));
        }

        self.start(Config { token, is_bot });
    }

    fn drain_images(&mut self, ctx: &egui::Context) {
        let mut loaded = Vec::new();
        while let Ok(message) = self.image_rx.try_recv() {
            loaded.push(message);
        }

        for message in loaded {
            match message {
                ImageLoad::Loaded { url, image } => {
                    let texture = ctx.load_texture(
                        format!("image:{url}"),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.images.insert(url.clone(), texture);
                    self.image_pending.remove(&url);
                    self.image_failed.remove(&url);
                }
                ImageLoad::Failed { url, error } => {
                    crate::debug::log(&format!("image {url}: {error}"));
                    self.image_pending.remove(&url);
                    self.image_failed.insert(url, Instant::now());
                }
            }
        }
    }

    fn image_urls(&self) -> Vec<String> {
        let Some(app) = self.app.as_ref() else {
            return Vec::new();
        };
        let mut urls: HashSet<String> = HashSet::new();

        if let Some(user) = &app.user {
            if let Some(url) = avatar_url(user) {
                urls.insert(url);
            }
        }

        for guild in &app.guilds {
            if let Some(hash) = &guild.icon {
                urls.insert(guild_icon_url(&guild.id, hash));
            }
            for member in &guild.members {
                if let Some(url) = avatar_url(&member.user) {
                    urls.insert(url);
                }
            }
        }

        for message in &app.messages {
            if let Some(url) = avatar_url(&message.author) {
                urls.insert(url);
            }
            for attachment in &message.attachments {
                let is_image = attachment
                    .content_type
                    .as_deref()
                    .map(|kind| kind.starts_with("image/"))
                    .unwrap_or(false);
                if is_image && !attachment.url.is_empty() {
                    urls.insert(attachment.url.clone());
                }
            }
        }

        urls.into_iter().collect()
    }

    fn ensure_images(&mut self, urls: Vec<String>) {
        for url in urls {
            if self.images.contains_key(&url) || self.image_pending.contains(&url) {
                continue;
            }
            if let Some(failed_at) = self.image_failed.get(&url) {
                if failed_at.elapsed() < Duration::from_secs(60) {
                    continue;
                }
            }
            self.image_pending.insert(url.clone());
            let tx = self.image_tx.clone();
            self.runtime.spawn(async move {
                match fetch_image(&url).await {
                    Ok(image) => {
                        let _ = tx.send(ImageLoad::Loaded { url, image });
                    }
                    Err(error) => {
                        let _ = tx.send(ImageLoad::Failed {
                            url,
                            error: format!("{error:#}"),
                        });
                    }
                }
            });
        }
    }

    fn drain_events(&mut self) {
        while let Ok(event) = self.ui_rx.try_recv() {
            let Some(app) = self.app.as_mut() else {
                continue;
            };
            let Some(tx) = self.cmd_tx.as_ref() else {
                continue;
            };
            app.handle_event(event, tx);
        }
    }

    fn start_qr_login(&mut self) {
        let (tx, rx) = mpsc::unbounded_channel();
        self.runtime.spawn(remote_auth::run(tx));
        self.qr_rx = Some(rx);
        self.qr_image = None;
        self.qr_status = "Генерирую QR-код…".to_string();
        self.login_mode = LoginMode::Qr;
        self.login_error = None;
    }

    fn drain_qr(&mut self) {
        let mut events = Vec::new();
        if let Some(rx) = self.qr_rx.as_mut() {
            while let Ok(event) = rx.try_recv() {
                events.push(event);
            }
        }

        for event in events {
            match event {
                RemoteAuthEvent::Qr(url) => {
                    self.qr_image = qr_matrix(&url);
                    self.qr_status = "Отсканируйте код в приложении Discord".to_string();
                }
                RemoteAuthEvent::Scanned { username } => {
                    self.qr_status =
                        format!("Сканировано: {username}. Подтвердите вход на телефоне…");
                }
                RemoteAuthEvent::Captcha => {
                    self.qr_status =
                        "Discord требует капчу — решите её в открывшемся браузере".to_string();
                }
                RemoteAuthEvent::Token(token) => {
                    if let Err(err) = crate::config::store_token(&token) {
                        crate::debug::log(&format!("could not save the QR token: {err:#}"));
                    }
                    self.qr_rx = None;
                    self.qr_image = None;
                    self.qr_status.clear();
                    self.start(Config {
                        token,
                        is_bot: false,
                    });
                }
                RemoteAuthEvent::Cancelled(reason) => {
                    self.qr_rx = None;
                    self.qr_image = None;
                    self.qr_status = format!("QR-вход не удался: {reason}");
                }
            }
        }
    }

    fn main_ui(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("rail")
            .exact_size(72.0)
            .resizable(false)
            .frame(
                egui::Frame::default()
                    .fill(RAIL_BG)
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(ui, |ui| self.guild_rail(ui));
        egui::Panel::left("sidebar")
            .exact_size(240.0)
            .resizable(false)
            .frame(
                egui::Frame::default()
                    .fill(SIDEBAR_BG)
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(ui, |ui| self.sidebar(ui));
        egui::Panel::right("members")
            .exact_size(220.0)
            .resizable(false)
            .frame(
                egui::Frame::default()
                    .fill(SIDEBAR_BG)
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(ui, |ui| self.members_panel(ui));
        egui::Panel::top("chat_header")
            .exact_size(48.0)
            .frame(
                egui::Frame::default()
                    .fill(CHAT_BG)
                    .inner_margin(egui::Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| self.chat_header(ui));
        let composer_height = if self.reply_to.is_some() { 92.0 } else { 68.0 };
        egui::Panel::bottom("composer")
            .exact_size(composer_height)
            .frame(
                egui::Frame::default()
                    .fill(CHAT_BG)
                    .inner_margin(egui::Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| self.composer(ui));
        egui::Panel::bottom("typing")
            .exact_size(18.0)
            .frame(
                egui::Frame::default()
                    .fill(CHAT_BG)
                    .inner_margin(egui::Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| self.typing_bar(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::default()
                    .fill(CHAT_BG)
                    .inner_margin(egui::Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| self.chat(ui));
    }

    fn chat_header(&mut self, ui: &mut egui::Ui) {
        let (channel, status, online, voice_status) = {
            let app = self.app.as_ref().expect("app state");
            (
                app.current_channel_name(),
                app.status.clone(),
                app.status == "online",
                app.voice_status.clone(),
            )
        };

        let mut do_refresh = false;
        ui.horizontal_centered(|ui| {
            ui.label(egui::RichText::new("#").size(20.0).color(MUTED));
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(channel)
                    .font(bold(16.0))
                    .color(egui::Color32::WHITE),
            );

            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if ui
                        .button("⟳")
                        .on_hover_text("Обновить каналы и историю")
                        .clicked()
                    {
                        do_refresh = true;
                    }
                    if !online {
                        ui.label(egui::RichText::new(status).small().color(YELLOW));
                    }
                    if let Some(voice_status) = voice_status {
                        ui.label(
                            egui::RichText::new(voice_status)
                                .small()
                                .color(MUTED),
                        );
                    }
                },
            );
        });

        if do_refresh {
            if let Some(app) = self.app.as_mut() {
                if let Some(tx) = self.cmd_tx.as_ref() {
                    app.refresh(tx);
                }
            }
        }
    }

    fn typing_bar(&mut self, ui: &mut egui::Ui) {
        let typing = self.app.as_mut().and_then(|app| app.typing_label());
        ui.horizontal_centered(|ui| {
            if let Some(typing) = typing {
                ui.label(egui::RichText::new(typing).small().color(TEXT));
            }
        });
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let (can_send, channel) = {
            let app = self.app.as_ref().expect("app state");
            (app.current_channel.is_some(), app.current_channel_name())
        };
        let mut do_send = false;
        let mut clear_reply = false;

        ui.add_space(6.0);
        if let Some(reply) = &self.reply_to {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Ответ {}", reply.author))
                        .small()
                        .color(TEXT),
                );
                ui.label(
                    egui::RichText::new(&reply.snippet)
                        .small()
                        .color(MUTED),
                );
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if ui.small_button("×").on_hover_text("Отменить ответ").clicked() {
                            clear_reply = true;
                        }
                    },
                );
            });
        }
        if clear_reply {
            self.reply_to = None;
        }

        egui::Frame::default()
            .fill(INPUT_BG)
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 48.0).max(120.0);
                    let response = ui.add_enabled(
                        can_send,
                        egui::TextEdit::singleline(&mut self.input)
                            .hint_text(format!("Написать в #{channel}"))
                            .frame(egui::Frame::NONE)
                            .desired_width(width),
                    );

                    if self.focus_input {
                        response.request_focus();
                        self.focus_input = false;
                    }

                    let enter = response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    let send = send_button(ui, can_send && !self.input.trim().is_empty());

                    if enter || send {
                        do_send = true;
                    }
                });
            });

        if do_send {
            let content = std::mem::take(&mut self.input);
            let reply_id = self.reply_to.as_ref().map(|reply| reply.message_id.clone());
            if let Some(app) = self.app.as_mut() {
                if let Some(tx) = self.cmd_tx.as_ref() {
                    app.send(&content, reply_id, tx);
                }
            }
            self.reply_to = None;
            self.focus_input = true;
            ui.ctx().request_repaint();
        }
    }

    fn guild_rail(&mut self, ui: &mut egui::Ui) {
        let mut clicked = None;

        {
            let app = self.app.as_ref().expect("app state");
            let images = &self.images;
            egui::ScrollArea::vertical()
                .id_salt("rail")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(10.0);
                    for (index, guild) in app.guilds.iter().enumerate() {
                        let selected = index == app.guild_idx;
                        let unread = guild
                            .channels
                            .iter()
                            .any(|channel| app.unread_channels.contains(&channel.id));
                        let mentions: u32 = guild
                            .channels
                            .iter()
                            .map(|channel| {
                                app.mention_counts.get(&channel.id).copied().unwrap_or(0)
                            })
                            .sum();
                        let (rect, response) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 52.0),
                            egui::Sense::click(),
                        );
                        let response = response.on_hover_text(&guild.name);

                        let center = rect.center();
                        if selected || response.hovered() {
                            ui.painter().circle_filled(
                                center,
                                24.0,
                                if selected {
                                    ACCENT
                                } else {
                                    egui::Color32::from_rgb(61, 64, 71)
                                },
                            );
                        } else {
                            ui.painter()
                                .circle_filled(center, 24.0, egui::Color32::from_rgb(49, 51, 56));
                        }

                        if selected {
                            let pill = egui::Rect::from_center_size(
                                egui::pos2(rect.left() + 4.0, center.y),
                                egui::vec2(4.0, 36.0),
                            );
                            ui.painter().rect_filled(pill, 2.0, egui::Color32::WHITE);
                        }

                        if mentions > 0 {
                            let text = if mentions > 99 {
                                "99+".to_string()
                            } else {
                                mentions.to_string()
                            };
                            let galley = ui.painter().layout_no_wrap(
                                text,
                                bold(11.0),
                                egui::Color32::WHITE,
                            );
                            let width = galley.size().x.max(12.0) + 8.0;
                            let badge = egui::Rect::from_center_size(
                                egui::pos2(center.x + 16.0, center.y + 16.0),
                                egui::vec2(width, 16.0),
                            );
                            ui.painter().rect_filled(badge, 8.0, RED);
                            ui.painter().galley(
                                badge.center() - galley.size() / 2.0,
                                galley,
                                egui::Color32::WHITE,
                            );
                        } else if unread {
                            let dot = egui::pos2(center.x + 16.0, center.y + 16.0);
                            ui.painter().circle_filled(dot, 5.0, RAIL_BG);
                            ui.painter().circle_filled(
                                dot,
                                3.5,
                                egui::Color32::WHITE,
                            );
                        }

                        ui.painter().text(
                            center,
                            Align2::CENTER_CENTER,
                            initials(&guild.name),
                            bold(18.0),
                            egui::Color32::WHITE,
                        );

                        if let Some(hash) = &guild.icon {
                            let url = guild_icon_url(&guild.id, hash);
                            if let Some(texture) = images.get(&url) {
                                egui::Image::new(egui::load::SizedTexture::new(
                                    texture.id(),
                                    egui::vec2(48.0, 48.0),
                                ))
                                .corner_radius(egui::CornerRadius::same(24))
                                .paint_at(
                                    ui,
                                    egui::Rect::from_center_size(
                                        center,
                                        egui::vec2(48.0, 48.0),
                                    ),
                                );
                            }
                        }

                        if response.clicked() {
                            clicked = Some(index);
                        }
                    }
                    ui.add_space(10.0);
                });
        }

        if let Some(index) = clicked {
            let tx = self.cmd_tx.clone();
            if let (Some(app), Some(tx)) = (self.app.as_mut(), tx.as_ref()) {
                app.select_guild(index, tx);
                self.reply_to = None;
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("user_panel")
            .exact_size(56.0)
            .frame(
                egui::Frame::default()
                    .fill(egui::Color32::from_rgb(35, 36, 40))
                    .inner_margin(egui::Margin::symmetric(8, 8)),
            )
            .show(ui, |ui| self.user_panel(ui));
        egui::Panel::top("server_header")
            .exact_size(48.0)
            .frame(
                egui::Frame::default()
                    .fill(SIDEBAR_BG)
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ui, |ui| self.server_header(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::default()
                    .fill(SIDEBAR_BG)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show(ui, |ui| self.channel_list(ui));
    }

    fn server_header(&self, ui: &mut egui::Ui) {
        let name = self
            .app
            .as_ref()
            .map(|app| app.current_guild_name())
            .unwrap_or_default();
        ui.horizontal_centered(|ui| {
            ui.label(
                egui::RichText::new(name)
                    .font(bold(15.0))
                    .color(egui::Color32::WHITE),
            );
            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.label(egui::RichText::new("⌄").size(16.0).color(MUTED));
                },
            );
        });
    }

    fn channel_list(&mut self, ui: &mut egui::Ui) {
        let mut channel_click = None;
        let mut voice_click = None;

        {
            let app = self.app.as_ref().expect("app state");
            egui::ScrollArea::vertical()
                .id_salt("channels")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(8.0);
                    if !app.channels().is_empty() {
                        ui.label(
                            egui::RichText::new("ТЕКСТОВЫЕ КАНАЛЫ")
                                .font(bold(11.0))
                                .color(MUTED),
                        );
                        ui.add_space(4.0);
                    }

                    for (index, channel) in app.channels().iter().enumerate() {
                        let prefix = if matches!(channel.kind, 1 | 3) { "@" } else { "#" };
                        let unread = app.unread_channels.contains(&channel.id);
                        let mentions = app
                            .mention_counts
                            .get(&channel.id)
                            .copied()
                            .unwrap_or(0);
                        if sidebar_row(
                            ui,
                            index == app.channel_idx,
                            &channel.display_name(),
                            prefix,
                            unread,
                            mentions,
                        )
                        .clicked()
                        {
                            channel_click = Some(index);
                        }
                    }

                    let voice_channels = app
                        .guilds
                        .get(app.guild_idx)
                        .map(|guild| guild.voice_channels.as_slice())
                        .unwrap_or(&[]);

                    if !voice_channels.is_empty() {
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new("ГОЛОСОВЫЕ КАНАЛЫ")
                                .font(bold(11.0))
                                .color(MUTED),
                        );
                        ui.add_space(4.0);

                        for channel in voice_channels {
                            let joined =
                                app.voice_channel.as_deref() == Some(channel.id.as_str());
                            let participants = app
                                .voice_states
                                .get(&channel.id)
                                .map(|list| list.as_slice())
                                .unwrap_or(&[]);

                            if voice_row(ui, joined, &channel.display_name(), participants)
                                .clicked()
                            {
                                voice_click = Some(channel.id.clone());
                            }
                        }
                    }
                });
        }

        if let Some(channel_id) = voice_click {
            let guild_id = self
                .app
                .as_ref()
                .and_then(|app| app.guilds.get(app.guild_idx).map(|g| g.id.clone()));
            let joined = self
                .app
                .as_ref()
                .and_then(|app| app.voice_channel.clone())
                .as_deref()
                == Some(channel_id.as_str());
            let tx = self.cmd_tx.clone();

            if let (Some(app), Some(guild_id), Some(tx)) =
                (self.app.as_mut(), guild_id, tx.as_ref())
            {
                if joined {
                    app.leave_voice(tx);
                } else {
                    app.join_voice(&guild_id, &channel_id, tx);
                }
            }
        } else if let Some(index) = channel_click {
            let tx = self.cmd_tx.clone();
            if let (Some(app), Some(tx)) = (self.app.as_mut(), tx.as_ref()) {
                app.select_channel(index, tx);
                self.focus_input = true;
                self.reply_to = None;
            }
        }
    }

    fn user_panel(&mut self, ui: &mut egui::Ui) {
        let (user, online, status) = {
            let app = self.app.as_ref().expect("app state");
            (app.user.clone(), app.status == "online", app.status.clone())
        };
        let name = user
            .as_ref()
            .map(|user| user.display_name())
            .unwrap_or_else(|| "не подключено".to_string());
        let images = &self.images;
        let (muted, deafened) = self
            .app
            .as_ref()
            .map(|app| (app.self_mute, app.self_deaf))
            .unwrap_or((false, false));
        let mut toggle_mute = false;
        let mut toggle_deafen = false;

        ui.horizontal_centered(|ui| {
            match &user {
                Some(user) => {
                    avatar_widget(ui, user, 36.0, images);
                }
                None => {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 18.0, MUTED);
                }
            }
            ui.add_space(6.0);

            ui.vertical(|ui| {
                ui.label(egui::RichText::new(name).font(bold(14.0)).color(TEXT));
                ui.horizontal(|ui| {
                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        dot.center(),
                        3.0,
                        if online { GREEN } else { YELLOW },
                    );
                    ui.label(
                        egui::RichText::new(if online {
                            "online".to_string()
                        } else {
                            status
                        })
                        .small()
                        .color(MUTED),
                    );
                });
            });

            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if ui
                        .small_button(if deafened { "🔇" } else { "🎧" })
                        .on_hover_text("Оглушить")
                        .clicked()
                    {
                        toggle_deafen = true;
                    }
                    if ui
                        .small_button(if muted { "🔇" } else { "🎙" })
                        .on_hover_text("Микрофон")
                        .clicked()
                    {
                        toggle_mute = true;
                    }
                },
            );
        });

        if toggle_mute || toggle_deafen {
            if let Some(app) = self.app.as_mut() {
                if let Some(tx) = self.cmd_tx.as_ref() {
                    if toggle_deafen {
                        app.toggle_deafen(tx);
                    } else {
                        app.toggle_mute(tx);
                    }
                }
            }
        }
    }

    fn members_panel(&self, ui: &mut egui::Ui) {
        let app = self.app.as_ref().expect("app state");
        let guild = app.guilds.get(app.guild_idx);
        let members = guild.map(|guild| guild.members.as_slice()).unwrap_or(&[]);
        let empty = HashMap::new();
        let presences = guild.map(|guild| &guild.presences).unwrap_or(&empty);

        if members.is_empty() {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new("УЧАСТНИКИ")
                        .font(bold(12.0))
                        .color(MUTED),
                );
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(egui::RichText::new("Нет данных").small().color(DIM));
            });
            return;
        }

        let mut online: Vec<&Member> = members
            .iter()
            .filter(|member| is_online(presences, &member.user.id))
            .collect();
        let mut offline: Vec<&Member> = members
            .iter()
            .filter(|member| !is_online(presences, &member.user.id))
            .collect();
        online.sort_by_key(|member| member.display_name().to_lowercase());
        offline.sort_by_key(|member| member.display_name().to_lowercase());
        let images = &self.images;

        egui::ScrollArea::vertical()
            .id_salt("members")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(12.0);
                member_section(
                    ui,
                    &format!("В СЕТИ — {}", online.len()),
                    &online,
                    presences,
                    images,
                    false,
                );
                ui.add_space(14.0);
                member_section(
                    ui,
                    &format!("НЕ В СЕТИ — {}", offline.len()),
                    &offline,
                    presences,
                    images,
                    true,
                );
                ui.add_space(10.0);
            });
    }

    fn chat(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);

        let mut actions = Vec::new();
        let me = self
            .app
            .as_ref()
            .and_then(|app| app.user.as_ref())
            .map(|user| user.id.clone());

        let output = {
            let app = self.app.as_ref().expect("app state");
            egui::ScrollArea::vertical()
                .id_salt("chat")
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if app.messages.is_empty() {
                        ui.label(
                            egui::RichText::new(if app.current_channel.is_some() {
                                "История загружается…"
                            } else {
                                "Выберите канал слева"
                            })
                            .color(MUTED),
                        );
                        return;
                    }

                    draw_messages(
                        ui,
                        &app.messages,
                        me.as_deref(),
                        &self.images,
                        &mut actions,
                    );
                })
        };

        for action in actions {
            match action {
                ChatAction::Reply(target) => {
                    self.reply_to = Some(target);
                    self.focus_input = true;
                }
                ChatAction::Copy(text) => ui.ctx().copy_text(text),
                ChatAction::Delete { message_id } => {
                    let channel = self
                        .app
                        .as_ref()
                        .and_then(|app| app.current_channel.clone());
                    if let (Some(channel), Some(tx)) = (channel, self.cmd_tx.as_ref()) {
                        let _ = tx.send(ClientCommand::DeleteMessage {
                            channel_id: channel,
                            message_id,
                        });
                    }
                }
                ChatAction::React { message_id, emoji } => {
                    let add = self
                        .app
                        .as_ref()
                        .and_then(|app| {
                            app.messages
                                .iter()
                                .find(|message| message.id == message_id)
                        })
                        .map(|message| {
                            !message
                                .reactions
                                .iter()
                                .any(|reaction| reaction.emoji.display() == emoji && reaction.me)
                        })
                        .unwrap_or(true);
                    let channel = self
                        .app
                        .as_ref()
                        .and_then(|app| app.current_channel.clone());
                    if let (Some(channel), Some(tx)) = (channel, self.cmd_tx.as_ref()) {
                        let _ = tx.send(ClientCommand::ToggleReaction {
                            channel_id: channel,
                            message_id,
                            emoji,
                            add,
                        });
                    }
                }
            }
        }

        // Reaching the very top asks for the previous page.
        if output.state.clamped_offset().y <= 4.0 {
            let tx = self.cmd_tx.clone();
            if let (Some(app), Some(tx)) = (self.app.as_mut(), tx.as_ref()) {
                app.load_older(tx);
            }
        }
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.10).max(16.0));
                ui.label(
                    egui::RichText::new("Lumen")
                        .size(36.0)
                        .strong()
                        .color(ACCENT),
                );
                ui.label(egui::RichText::new("Rust GUI client for Discord").color(MUTED));
                ui.add_space(20.0);

                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(self.login_mode == LoginMode::Token, "Токен")
                        .clicked()
                    {
                        self.login_mode = LoginMode::Token;
                    }
                    if ui
                        .selectable_label(self.login_mode == LoginMode::Qr, "QR-код")
                        .clicked()
                    {
                        if self.login_mode != LoginMode::Qr {
                            self.start_qr_login();
                        }
                    }
                });
                ui.add_space(18.0);

                match self.login_mode {
                    LoginMode::Token => {
                        ui.label(egui::RichText::new("Discord token").small().color(MUTED));
                        let response = ui.add(
                            egui::TextEdit::singleline(&mut self.login_token)
                                .password(true)
                                .desired_width(460.0)
                                .hint_text("вставьте токен"),
                        );
                        ui.add_space(6.0);
                        ui.checkbox(&mut self.login_bot, "Это токен бота");
                        ui.add_space(12.0);

                        let clicked = ui
                            .add(egui::Button::new(
                                egui::RichText::new("Подключиться").size(16.0),
                            ))
                            .clicked();
                        let enter = response.lost_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));

                        if clicked || enter {
                            self.submit_login();
                        }
                    }
                    LoginMode::Qr => self.qr_login_ui(ui),
                }

                if let Some(error) = &self.login_error {
                    ui.add_space(10.0);
                    ui.colored_label(RED, error);
                }

                ui.add_space(26.0);
                ui.label(
                    egui::RichText::new(
                        "Токен хранится в Windows Credential Manager.\n\
                         Сторонние клиенты и user-токены нарушают ToS Discord — используйте на свой риск.",
                    )
                    .small()
                    .color(DIM),
                );
            });
        });
    }

    fn qr_login_ui(&mut self, ui: &mut egui::Ui) {
        if self.qr_rx.is_none() && self.qr_image.is_none() && self.qr_status.is_empty() {
            self.start_qr_login();
        }

        match &self.qr_image {
            Some(matrix) => {
                ui.add_space(4.0);
                draw_qr(ui, matrix);
            }
            None => {
                ui.add_space(80.0);
                ui.spinner();
                ui.add_space(80.0);
            }
        }

        ui.add_space(10.0);
        let status = if self.qr_status.is_empty() {
            "Готовлю QR-код…"
        } else {
            self.qr_status.as_str()
        };
        ui.label(egui::RichText::new(status).color(MUTED));

        ui.add_space(8.0);
        if ui.button("Обновить QR-код").clicked() {
            self.start_qr_login();
        }

        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(
                "Откройте Discord на телефоне и наведите сканер QR-кода на картинку.",
            )
            .small()
            .color(DIM),
        );
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.drain_qr();
        self.drain_images(ui.ctx());
        let urls = self.image_urls();
        self.ensure_images(urls);

        if self.app.is_none() {
            self.login_ui(ui);
        } else {
            self.main_ui(ui);
        }

        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
}

fn draw_messages(
    ui: &mut egui::Ui,
    messages: &[Message],
    me: Option<&str>,
    images: &HashMap<String, egui::TextureHandle>,
    actions: &mut Vec<ChatAction>,
) {
    let mut last_date: Option<NaiveDate> = None;
    let mut previous: Option<&Message> = None;

    for message in messages {
        let time = parse_time(&message.timestamp);
        let date = time.map(|time| time.date_naive());

        if let Some(date) = date {
            if last_date != Some(date) {
                day_separator(ui, date);
            }
            last_date = Some(date);
        }

        let compact = previous
            .map(|prev| {
                prev.author.id == message.author.id
                    && message.referenced_message.is_none()
                    && parse_time(&prev.timestamp)
                        .zip(time.clone())
                        .map(|(previous_time, current_time)| {
                            previous_time.date_naive() == current_time.date_naive()
                                && (current_time - previous_time).num_minutes() < 5
                        })
                        .unwrap_or(false)
            })
            .unwrap_or(false);

        draw_message(ui, message, time, compact, me, images, actions);
        previous = Some(message);
    }
}

fn bold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("bold".into()))
}

async fn fetch_image(url: &str) -> anyhow::Result<egui::ColorImage> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("Lumen/0.3")
            .timeout(Duration::from_secs(20))
            .build()
            .expect("image http client")
    });

    let bytes = client
        .get(url)
        .send()
        .await
        .context("image request failed")?
        .error_for_status()
        .context("image request was rejected")?
        .bytes()
        .await
        .context("could not read the image body")?;

    let decoded = image::load_from_memory(&bytes).context("could not decode the image")?;
    let rgba = decoded.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

fn demo_app() -> App {
    let now = Local::now();
    let user = |id: &str, name: &str| User {
        id: id.to_string(),
        username: name.to_string(),
        global_name: Some(name.to_string()),
        avatar: None,
        discriminator: None,
        bot: false,
    };
    let alice = user("100", "Алиса");
    let bob = user("200", "Боб");
    let members = vec![
        Member {
            user: user("1", "youngwave"),
            nick: None,
        },
        Member {
            user: alice.clone(),
            nick: None,
        },
        Member {
            user: bob.clone(),
            nick: None,
        },
    ];

    let channel = |id: &str, name: &str| Channel {
        id: id.to_string(),
        name: Some(name.to_string()),
        kind: 0,
        position: 0,
        parent_id: None,
        recipients: Vec::new(),
    };
    let voice = |id: &str, name: &str| Channel {
        id: id.to_string(),
        name: Some(name.to_string()),
        kind: 2,
        position: 0,
        parent_id: None,
        recipients: Vec::new(),
    };

    let mut presences = HashMap::new();
    presences.insert(
        "1".to_string(),
        PresenceInfo {
            status: "online".into(),
            activity: None,
        },
    );
    presences.insert(
        "100".to_string(),
        PresenceInfo {
            status: "online".into(),
            activity: Some("Играет в Dota 2".into()),
        },
    );
    presences.insert(
        "200".to_string(),
        PresenceInfo {
            status: "idle".into(),
            activity: Some("Слушает Spotify".into()),
        },
    );

    let mut app = App::new();
    app.user = Some(user("1", "youngwave"));
    app.status = "online".into();
    app.guilds = vec![
        Guild {
            id: "g1".into(),
            name: "Young Discord".into(),
            icon: None,
            loaded: true,
            members: members.clone(),
            members_loaded: true,
            presences: presences.clone(),
            channels: vec![
                channel("c1", "general"),
                channel("c2", "rust"),
                channel("c3", "off-topic"),
            ],
            voice_channels: vec![voice("v1", "Общий")],
        },
        Guild {
            id: "g2".into(),
            name: "Rust RU".into(),
            icon: None,
            loaded: true,
            members: Vec::new(),
            members_loaded: true,
            presences: HashMap::new(),
            channels: vec![channel("c4", "flood")],
            voice_channels: vec![voice("v2", "Флудилка")],
        },
        Guild {
            id: "g3".into(),
            name: "Design".into(),
            icon: None,
            loaded: true,
            members: Vec::new(),
            members_loaded: true,
            presences: HashMap::new(),
            channels: vec![channel("c5", "ui")],
            voice_channels: Vec::new(),
        },
    ];
    app.guild_idx = 0;
    app.channel_idx = 0;
    app.current_channel = Some("c1".into());

    let yesterday = Message {
        id: "m0".into(),
        channel_id: "c1".into(),
        author: alice.clone(),
        content: "Вчерашнее сообщение для проверки разделителя дней.".into(),
        timestamp: (now - chrono::Duration::days(1)).to_rfc3339(),
        edited_timestamp: None,
        attachments: Vec::new(),
        embeds: Vec::new(),
        reactions: Vec::new(),
        referenced_message: None,
    };

    let first = Message {
        id: "m1".into(),
        channel_id: "c1".into(),
        author: alice.clone(),
        content: "Привет! Как тебе Lumen?".into(),
        timestamp: (now - chrono::Duration::minutes(9)).to_rfc3339(),
        edited_timestamp: None,
        attachments: Vec::new(),
        embeds: Vec::new(),
        reactions: Vec::new(),
        referenced_message: None,
    };

    app.messages = vec![
        yesterday,
        first.clone(),
        Message {
            id: "m2".into(),
            channel_id: "c1".into(),
            author: alice.clone(),
            content: "**жирный**, *курсив*, `код`, ~~зачёркнутый~~ и ссылка https://discord.com"
                .into(),
            timestamp: (now - chrono::Duration::minutes(8)).to_rfc3339(),
            edited_timestamp: None,
            attachments: Vec::new(),
            embeds: Vec::new(),
            reactions: Vec::new(),
            referenced_message: None,
        },
        Message {
            id: "m3".into(),
            channel_id: "c1".into(),
            author: bob.clone(),
            content: "Выглядит почти как оригинал, приятно.".into(),
            timestamp: (now - chrono::Duration::minutes(6)).to_rfc3339(),
            edited_timestamp: None,
            attachments: Vec::new(),
            embeds: Vec::new(),
            reactions: vec![Reaction {
                count: 3,
                me: true,
                emoji: Emoji {
                    id: None,
                    name: Some("🔥".into()),
                },
            }],
            referenced_message: Some(Box::new(first)),
        },
        Message {
            id: "m4".into(),
            channel_id: "c1".into(),
            author: bob,
            content: String::new(),
            timestamp: (now - chrono::Duration::minutes(4)).to_rfc3339(),
            edited_timestamp: None,
            attachments: vec![Attachment {
                id: "a1".into(),
                filename: "ferris.png".into(),
                size: 245_760,
                url: "https://raw.githubusercontent.com/emilk/egui/main/crates/egui/assets/ferris.png".into(),
                content_type: Some("image/png".into()),
            }],
            embeds: vec![Embed {
                title: Some("Lumen на GitHub".into()),
                description: None,
                url: Some("https://github.com/y0ungwav3/lumen".into()),
                kind: Some("rich".into()),
            }],
            reactions: Vec::new(),
            referenced_message: None,
        },
        Message {
            id: "m5".into(),
            channel_id: "c1".into(),
            author: alice,
            content: "Это сообщение было отредактировано.".into(),
            timestamp: (now - chrono::Duration::minutes(2)).to_rfc3339(),
            edited_timestamp: Some((now - chrono::Duration::minutes(1)).to_rfc3339()),
            attachments: Vec::new(),
            embeds: Vec::new(),
            reactions: Vec::new(),
            referenced_message: None,
        },
    ];

    app.typing = Some(crate::app::TypingState {
        name: "Алиса".into(),
        at: std::time::Instant::now(),
    });
    app.unread_channels.insert("c2".into());
    app.mention_counts.insert("c3".into(), 2);
    app.unread_channels.insert("c4".into());
    app.voice_states.insert(
        "v1".into(),
        vec![
            VoiceParticipant {
                user_id: "100".into(),
                name: "Алиса".into(),
                mute: false,
                deaf: false,
            },
            VoiceParticipant {
                user_id: "200".into(),
                name: "Боб".into(),
                mute: true,
                deaf: false,
            },
        ],
    );

    app
}

fn install_fonts(ctx: &egui::Context) {
    use std::sync::Arc;

    let mut fonts = egui::FontDefinitions::default();
    let mut proportional = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut monospace = fonts
        .families
        .get(&egui::FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let mut bold_family = proportional.clone();
    let mut italic_family = proportional.clone();

    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts.font_data.insert(
            "segoe".into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        proportional.insert(0, "segoe".into());
        bold_family = proportional.clone();
        italic_family = proportional.clone();
    }
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeuib.ttf") {
        fonts.font_data.insert(
            "segoe-bold".into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        bold_family.insert(0, "segoe-bold".into());
    }
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeuii.ttf") {
        fonts.font_data.insert(
            "segoe-italic".into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        italic_family.insert(0, "segoe-italic".into());
    }
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts.font_data.insert(
            "consolas".into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        monospace.insert(0, "consolas".into());
    }

    fonts
        .families
        .insert(egui::FontFamily::Proportional, proportional);
    fonts.families.insert(egui::FontFamily::Monospace, monospace);
    fonts
        .families
        .insert(egui::FontFamily::Name("bold".into()), bold_family);
    fonts
        .families
        .insert(egui::FontFamily::Name("italic".into()), italic_family);

    ctx.set_fonts(fonts);
}

fn configure_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.text_styles = [
        (
            egui::TextStyle::Body,
            FontId::new(15.0, egui::FontFamily::Proportional),
        ),
        (
            egui::TextStyle::Button,
            FontId::new(14.0, egui::FontFamily::Proportional),
        ),
        (
            egui::TextStyle::Small,
            FontId::new(12.0, egui::FontFamily::Proportional),
        ),
        (
            egui::TextStyle::Heading,
            FontId::new(20.0, egui::FontFamily::Name("bold".into())),
        ),
        (
            egui::TextStyle::Monospace,
            FontId::new(14.0, egui::FontFamily::Monospace),
        ),
    ]
    .into_iter()
    .collect();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    ctx.set_style_of(egui::Theme::Dark, style);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = CHAT_BG;
    visuals.window_fill = SIDEBAR_BG;
    visuals.extreme_bg_color = INPUT_BG;
    visuals.faint_bg_color = HOVER_BG;
    visuals.override_text_color = Some(TEXT);
    visuals.hyperlink_color = LINK;
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0, egui::Color32::WHITE);

    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        widget.corner_radius = egui::CornerRadius::same(4);
    }

    ctx.set_visuals_of(egui::Theme::Dark, visuals);
}

fn draw_message(
    ui: &mut egui::Ui,
    message: &Message,
    time: Option<DateTime<Local>>,
    compact: bool,
    me: Option<&str>,
    images: &HashMap<String, egui::TextureHandle>,
    actions: &mut Vec<ChatAction>,
) {
    let row_top = ui.cursor().min.y;
    ui.horizontal_top(|ui| {
        if compact {
            ui.add_space(46.0);
        } else {
            avatar_widget(ui, &message.author, 38.0, images);
            ui.add_space(8.0);
        }

        let content_width = ui.available_width().max(120.0);
        ui.vertical(|ui| {
            ui.set_max_width(content_width);

            if let Some(reply) = &message.referenced_message {
                let reply_name = reply.author.display_name();
                let reply_text = snippet(&reply.content, 90);
                ui.horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(16.0, 14.0), egui::Sense::hover());
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "↳",
                        FontId::proportional(13.0),
                        MUTED,
                    );
                    ui.label(
                        egui::RichText::new(format!("{reply_name}: {reply_text}"))
                            .small()
                            .color(MUTED),
                    );
                });
            }

            if !compact {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        egui::RichText::new(message.author.display_name())
                            .font(bold(15.0))
                            .color(author_color(&message.author.id)),
                    );
                    if message.author.bot {
                        ui.label(
                            egui::RichText::new("BOT")
                                .small()
                                .color(egui::Color32::WHITE)
                                .background_color(ACCENT),
                        );
                    }
                    if let Some(time) = time {
                        ui.label(
                            egui::RichText::new(time.format("%H:%M").to_string())
                                .small()
                                .color(MUTED),
                        );
                    }
                    if message.edited_timestamp.is_some() {
                        ui.label(egui::RichText::new("(edited)").small().color(DIM));
                    }
                });
            }

            if message.content.is_empty()
                && message.attachments.is_empty()
                && message.embeds.is_empty()
            {
                ui.label(
                    egui::RichText::new("(no text content)")
                        .color(DIM)
                        .italics(),
                );
            } else if !message.content.is_empty() {
                ui.add(egui::Label::new(message_layout(&message.content, 15.0)).wrap());
            }

            for attachment in &message.attachments {
                let is_image = attachment
                    .content_type
                    .as_deref()
                    .map(|kind| kind.starts_with("image/"))
                    .unwrap_or(false);

                if is_image && !attachment.url.is_empty() {
                    if let Some(texture) = images.get(&attachment.url) {
                        #[allow(deprecated)]
                        let size = texture.size_vec2();
                        let max_width = ui.available_width().min(420.0).max(80.0);
                        let scale = (max_width / size.x.max(1.0))
                            .min(1.0)
                            .min(320.0 / size.y.max(1.0));
                        let target = egui::vec2(size.x * scale, size.y * scale);
                        let response = ui.add(
                            egui::Image::new(egui::load::SizedTexture::new(
                                texture.id(),
                                target,
                            ))
                            .corner_radius(egui::CornerRadius::same(6))
                            .sense(egui::Sense::click()),
                        );
                        if response.clicked() {
                            let _ = open::that(&attachment.url);
                        }
                    } else {
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width().min(420.0), 64.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().rect_filled(
                            rect,
                            6.0,
                            egui::Color32::from_rgb(43, 45, 49),
                        );
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "загрузка изображения…",
                            FontId::proportional(12.0),
                            MUTED,
                        );
                    }
                    ui.label(
                        egui::RichText::new(attachment.filename.as_str())
                            .small()
                            .color(DIM),
                    );
                    continue;
                }

                let icon = match attachment.content_type.as_deref() {
                    Some(kind) if kind.starts_with("image/") => "🖼",
                    Some(kind) if kind.starts_with("video/") => "🎬",
                    Some(kind) if kind.starts_with("audio/") => "🎵",
                    _ => "📎",
                };
                ui.label(
                    egui::RichText::new(format!(
                        "{icon} {} ({})",
                        attachment.filename,
                        human_size(attachment.size)
                    ))
                    .color(LINK),
                );
                if !attachment.url.is_empty() {
                    ui.label(
                        egui::RichText::new(attachment.url.as_str())
                            .small()
                            .color(DIM),
                    );
                }
            }

            for embed in &message.embeds {
                let header = embed
                    .title
                    .clone()
                    .or_else(|| embed.description.clone())
                    .or_else(|| embed.url.clone())
                    .unwrap_or_default()
                    .replace('\n', " ");
                if !header.trim().is_empty() {
                    ui.label(
                        egui::RichText::new(format!("│ {header}"))
                            .color(egui::Color32::from_rgb(165, 155, 225)),
                    );
                }
            }

            if !message.reactions.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for reaction in &message.reactions {
                        let text = format!("{} {}", reaction.emoji.display(), reaction.count);
                        let font = FontId::proportional(13.0);
                        let galley =
                            ui.painter()
                                .layout_no_wrap(text, font, if reaction.me { TEXT } else { MUTED });
                        let size = egui::vec2(galley.size().x + 18.0, 24.0);
                        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                        ui.painter().rect_filled(
                            rect,
                            12.0,
                            if reaction.me {
                                egui::Color32::from_rgb(46, 50, 82)
                            } else {
                                egui::Color32::from_rgb(43, 45, 49)
                            },
                        );
                        ui.painter().galley(
                            rect.center() - galley.size() / 2.0,
                            galley,
                            TEXT,
                        );
                    }
                });
            }
        });
    });

    let row_bottom = ui.cursor().min.y;
    let rect = egui::Rect::from_min_max(
        egui::pos2(ui.max_rect().left(), row_top),
        egui::pos2(ui.max_rect().right(), row_bottom),
    );
    let response = ui.interact(
        rect,
        ui.make_persistent_id(("message", message.id.as_str())),
        egui::Sense::click(),
    );
    response.context_menu(|ui| {
        ui.horizontal(|ui| {
            for emoji in ["👍", "🔥", "😂", "❤️", "🎉"] {
                if ui.small_button(emoji).clicked() {
                    actions.push(ChatAction::React {
                        message_id: message.id.clone(),
                        emoji: emoji.to_string(),
                    });
                    ui.close();
                }
            }
        });
        ui.separator();
        if ui.button("Ответить").clicked() {
            let snippet_text = if message.content.is_empty() {
                "вложение".to_string()
            } else {
                snippet(&message.content, 80)
            };
            actions.push(ChatAction::Reply(ReplyTarget {
                message_id: message.id.clone(),
                author: message.author.display_name(),
                snippet: snippet_text,
            }));
            ui.close();
        }
        if ui.button("Копировать текст").clicked() {
            actions.push(ChatAction::Copy(message.content.clone()));
            ui.close();
        }
        if me == Some(message.author.id.as_str()) {
            ui.separator();
            if ui.button("Удалить").clicked() {
                actions.push(ChatAction::Delete {
                    message_id: message.id.clone(),
                });
                ui.close();
            }
        }
    });

    if ui.rect_contains_pointer(rect) {
        let bar_pos = egui::pos2(rect.right() - 108.0, rect.top() + 2.0);
        egui::Area::new(egui::Id::unique(("msg_actions", message.id.as_str())))
            .order(egui::Order::Foreground)
            .fixed_pos(bar_pos)
            .show(ui.ctx(), |ui| {
                egui::Frame::default()
                    .fill(egui::Color32::from_rgb(43, 45, 49))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(2))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        ui.horizontal(|ui| {
                            if ui.small_button("👍").on_hover_text("Реакция").clicked() {
                                actions.push(ChatAction::React {
                                    message_id: message.id.clone(),
                                    emoji: "👍".into(),
                                });
                            }
                            if ui.small_button("↩").on_hover_text("Ответить").clicked() {
                                let snippet_text = if message.content.is_empty() {
                                    "вложение".to_string()
                                } else {
                                    snippet(&message.content, 80)
                                };
                                actions.push(ChatAction::Reply(ReplyTarget {
                                    message_id: message.id.clone(),
                                    author: message.author.display_name(),
                                    snippet: snippet_text,
                                }));
                            }
                            if me == Some(message.author.id.as_str())
                                && ui
                                    .small_button("🗑")
                                    .on_hover_text("Удалить")
                                    .clicked()
                            {
                                actions.push(ChatAction::Delete {
                                    message_id: message.id.clone(),
                                });
                            }
                        });
                    });
            });
    }

    ui.add_space(if compact { 2.0 } else { 8.0 });
}

fn is_online(presences: &HashMap<String, PresenceInfo>, user_id: &str) -> bool {
    presences
        .get(user_id)
        .map(|presence| presence.status != "offline")
        .unwrap_or(false)
}

fn status_color(status: &str) -> egui::Color32 {
    match status {
        "online" => GREEN,
        "idle" => YELLOW,
        "dnd" => RED,
        _ => egui::Color32::from_rgb(128, 132, 142),
    }
}

fn member_section(
    ui: &mut egui::Ui,
    title: &str,
    members: &[&Member],
    presences: &HashMap<String, PresenceInfo>,
    images: &HashMap<String, egui::TextureHandle>,
    dim: bool,
) {
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.label(egui::RichText::new(title).font(bold(11.0)).color(MUTED));
    });
    ui.add_space(6.0);

    for member in members {
        member_row(ui, member, presences.get(&member.user.id), images, dim);
        ui.add_space(4.0);
    }
}

fn member_row(
    ui: &mut egui::Ui,
    member: &Member,
    presence: Option<&PresenceInfo>,
    images: &HashMap<String, egui::TextureHandle>,
    dim: bool,
) {
    let status = presence
        .map(|presence| presence.status.as_str())
        .unwrap_or("offline");
    let color = status_color(status);

    ui.horizontal(|ui| {
        ui.add_space(10.0);
        let avatar = avatar_widget(ui, &member.user, 32.0, images);
        let dot = avatar.rect.right_bottom() + egui::vec2(-4.0, -4.0);
        ui.painter().circle_filled(dot, 5.5, SIDEBAR_BG);
        ui.painter().circle_filled(dot, 4.0, color);
        ui.add_space(8.0);

        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new(member.display_name()).color(if dim {
                    MUTED
                } else {
                    egui::Color32::from_rgb(181, 186, 193)
                }),
            );
            if let Some(activity) = presence.and_then(|presence| presence.activity.as_ref()) {
                ui.label(
                    egui::RichText::new(activity.as_str())
                        .small()
                        .color(DIM),
                );
            }
        });
    });
}

fn send_button(ui: &mut egui::Ui, enabled: bool) -> bool {    let size = 30.0;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(size, size),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);

    if enabled && response.hovered() {
        ui.painter()
            .circle_filled(rect.center(), 15.0, egui::Color32::from_rgb(65, 68, 76));
    }

    let color = if enabled { ACCENT } else { DIM };
    let center = rect.center();
    let triangle = vec![
        egui::pos2(center.x - 5.0, center.y - 7.0),
        egui::pos2(center.x - 5.0, center.y + 7.0),
        egui::pos2(center.x + 8.0, center.y),
    ];
    ui.painter().add(egui::Shape::convex_polygon(
        triangle,
        color,
        Stroke::NONE,
    ));

    enabled && response.clicked()
}

fn guild_icon_url(id: &str, hash: &str) -> String {
    format!("https://cdn.discordapp.com/icons/{id}/{hash}.png?size=96")
}

fn avatar_url(user: &User) -> Option<String> {
    user.avatar
        .as_ref()
        .filter(|hash| !hash.is_empty())
        .map(|hash| {
            format!(
                "https://cdn.discordapp.com/avatars/{}/{}.png?size=64",
                user.id, hash
            )
        })
}

fn avatar_widget(
    ui: &mut egui::Ui,
    user: &User,
    size: f32,
    images: &HashMap<String, egui::TextureHandle>,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(size, size),
        egui::Sense::hover(),
    );
    let painter = ui.painter();
    painter.circle_filled(rect.center(), size / 2.0, author_color(&user.id));
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initials(&user.display_name()),
        bold(size * 0.38),
        egui::Color32::WHITE,
    );

    if let Some(url) = avatar_url(user) {
        if let Some(texture) = images.get(&url) {
            egui::Image::new(egui::load::SizedTexture::new(texture.id(), rect.size()))
                .corner_radius(egui::CornerRadius::same((size / 2.0) as u8))
                .paint_at(ui, rect);
        }
    }

    response
}

fn initials(name: &str) -> String {
    let mut out = String::new();
    for word in name.split_whitespace() {
        if let Some(ch) = word.chars().find(|ch| ch.is_alphanumeric()) {
            out.extend(ch.to_uppercase());
            if out.chars().count() >= 2 {
                break;
            }
        }
    }
    if out.is_empty() {
        "?".to_string()
    } else {
        out
    }
}

fn day_separator(ui: &mut egui::Ui, date: NaiveDate) {
    ui.add_space(12.0);
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 18.0), egui::Sense::hover());
    let painter = ui.painter();

    let label = day_label(date);
    let galley = painter.layout_no_wrap(label, FontId::proportional(12.0), MUTED);
    let center = rect.center();
    let half = galley.size().x / 2.0 + 14.0;
    let color = egui::Color32::from_rgb(60, 63, 70);

    painter.line_segment(
        [
            egui::pos2(rect.left(), center.y),
            egui::pos2(center.x - half, center.y),
        ],
        Stroke::new(1.0, color),
    );
    painter.line_segment(
        [
            egui::pos2(center.x + half, center.y),
            egui::pos2(rect.right(), center.y),
        ],
        Stroke::new(1.0, color),
    );
    painter.galley(
        egui::pos2(
            center.x - galley.size().x / 2.0,
            center.y - galley.size().y / 2.0,
        ),
        galley,
        MUTED,
    );
    ui.add_space(8.0);
}

fn day_label(date: NaiveDate) -> String {
    let today = Local::now().date_naive();
    if date == today {
        "Сегодня".to_string()
    } else if Some(date) == today.pred_opt() {
        "Вчера".to_string()
    } else {
        date.format("%d.%m.%Y").to_string()
    }
}

fn parse_time(raw: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|time| time.with_timezone(&Local))
}

/// Renders Discord-flavoured markdown: `**bold**`, `*italic*`, `__underline__`,
/// `~~strike~~`, `` `code` `` and plain URLs.
fn message_layout(text: &str, size: f32) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};

    let base = TextFormat {
        font_id: FontId::proportional(size),
        color: TEXT,
        ..Default::default()
    };
    let bold = TextFormat {
        font_id: FontId::new(size, egui::FontFamily::Name("bold".into())),
        color: egui::Color32::WHITE,
        ..base.clone()
    };
    let italic = TextFormat {
        font_id: FontId::new(size, egui::FontFamily::Name("italic".into())),
        italics: true,
        ..base.clone()
    };
    let underline = TextFormat {
        underline: Stroke::new(1.0, TEXT),
        ..base.clone()
    };
    let strike = TextFormat {
        strikethrough: Stroke::new(1.0, MUTED),
        ..base.clone()
    };
    let code = TextFormat {
        font_id: FontId::monospace(size - 1.0),
        color: egui::Color32::from_rgb(230, 233, 239),
        background: egui::Color32::from_rgb(32, 34, 39),
        ..Default::default()
    };
    let link = TextFormat {
        color: LINK,
        underline: Stroke::new(1.0, LINK),
        ..base.clone()
    };

    let mut job = LayoutJob::default();
    let mut rest = text;

    while !rest.is_empty() {
        let mut matched = false;

        for (marker, format) in [("**", &bold), ("__", &underline), ("~~", &strike)] {
            if let Some(after) = rest.strip_prefix(marker) {
                if let Some(end) = after.find(marker) {
                    job.append(&after[..end], 0.0, (*format).clone());
                    rest = &after[end + marker.len()..];
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            continue;
        }

        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                job.append(&after[..end], 0.0, code.clone());
                rest = &after[end + 1..];
                continue;
            }
        }

        if let Some(after) = rest.strip_prefix('*') {
            if let Some(end) = after.find('*') {
                job.append(&after[..end], 0.0, italic.clone());
                rest = &after[end + 1..];
                continue;
            }
        }

        if let Some(after) = rest.strip_prefix('_') {
            if let Some(end) = after.find('_') {
                job.append(&after[..end], 0.0, italic.clone());
                rest = &after[end + 1..];
                continue;
            }
        }

        if rest.starts_with("http://") || rest.starts_with("https://") {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            job.append(&rest[..end], 0.0, link.clone());
            rest = &rest[end..];
            continue;
        }

        let end = rest
            .char_indices()
            .skip(1)
            .find(|(_, ch)| matches!(ch, '*' | '_' | '~' | '`' | 'h'))
            .map(|(index, _)| index)
            .unwrap_or(rest.len());
        job.append(&rest[..end], 0.0, base.clone());
        rest = &rest[end..];
    }

    job
}

fn voice_row(
    ui: &mut egui::Ui,
    joined: bool,
    label: &str,
    participants: &[VoiceParticipant],
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 28.0),
        egui::Sense::click(),
    );

    if joined {
        ui.painter().rect_filled(rect, 4.0, SELECTED_BG);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 4.0, HOVER_BG);
    }

    let painter = ui
        .painter()
        .with_clip_rect(rect.shrink2(egui::vec2(4.0, 0.0)));
    painter.text(
        egui::pos2(rect.left() + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        "🔊",
        FontId::proportional(14.0),
        if joined { ACCENT } else { MUTED },
    );
    painter.text(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(15.0),
        if joined { egui::Color32::WHITE } else { MUTED },
    );

    for participant in participants {
        ui.horizontal(|ui| {
            ui.add_space(34.0);
            let (avatar, _) =
                ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(avatar.center(), 10.0, author_color(&participant.user_id));
            ui.painter().text(
                avatar.center(),
                Align2::CENTER_CENTER,
                initials(&participant.name),
                bold(9.0),
                egui::Color32::WHITE,
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(participant.name.as_str())
                    .small()
                    .color(MUTED),
            );
            if participant.deaf {
                ui.label(egui::RichText::new("🔕").small().color(DIM));
            } else if participant.mute {
                ui.label(egui::RichText::new("🔇").small().color(DIM));
            }
        });
        ui.add_space(2.0);
    }

    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn sidebar_row(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    prefix: &str,
    unread: bool,
    mentions: u32,
) -> egui::Response {
    let height = 30.0;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );

    if selected {
        ui.painter().rect_filled(rect, 4.0, SELECTED_BG);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 4.0, HOVER_BG);
    }

    let painter = ui
        .painter()
        .with_clip_rect(rect.shrink2(egui::vec2(4.0, 0.0)));
    painter.text(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        prefix,
        FontId::proportional(15.0),
        if selected { ACCENT } else { MUTED },
    );
    painter.text(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(15.0),
        if selected {
            egui::Color32::WHITE
        } else if unread {
            TEXT
        } else if response.hovered() {
            TEXT
        } else {
            MUTED
        },
    );

    if mentions > 0 {
        let text = if mentions > 99 {
            "99+".to_string()
        } else {
            mentions.to_string()
        };
        let galley = painter.layout_no_wrap(text, bold(11.0), egui::Color32::WHITE);
        let width = galley.size().x.max(12.0) + 8.0;
        let badge = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 14.0 - width / 2.0, rect.center().y),
            egui::vec2(width, 16.0),
        );
        painter.rect_filled(badge, 8.0, RED);
        painter.galley(
            badge.center() - galley.size() / 2.0,
            galley,
            egui::Color32::WHITE,
        );
    } else if unread {
        painter.circle_filled(
            egui::pos2(rect.right() - 14.0, rect.center().y),
            3.5,
            egui::Color32::WHITE,
        );
    }

    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn author_color(id: &str) -> egui::Color32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    AUTHOR_COLORS[(hash as usize) % AUTHOR_COLORS.len()]
}

fn snippet(text: &str, max: usize) -> String {
    let line = text.split('\n').next().unwrap_or("");
    truncate_chars(line, max)
}

fn human_size(bytes: u64) -> String {
    let value = bytes as f64;
    if value >= 1024.0 * 1024.0 {
        format!("{:.1} MB", value / (1024.0 * 1024.0))
    } else if value >= 1024.0 {
        format!("{:.1} KB", value / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn qr_matrix(url: &str) -> Option<Vec<Vec<bool>>> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    Some(
        colors
            .chunks(width)
            .map(|row| {
                row.iter()
                    .map(|color| *color == qrcode::Color::Dark)
                    .collect()
            })
            .collect(),
    )
}

fn draw_qr(ui: &mut egui::Ui, modules: &[Vec<bool>]) {
    let size = 240.0;
    let cells = modules.len().max(1) as f32;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::WHITE);

    let cell = size / cells;
    for (y, row) in modules.iter().enumerate() {
        for (x, dark) in row.iter().enumerate() {
            if *dark {
                let min = rect.min + egui::vec2(x as f32 * cell, y as f32 * cell);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, egui::vec2(cell, cell)),
                    egui::CornerRadius::ZERO,
                    egui::Color32::BLACK,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{human_size, initials, message_layout, qr_matrix, snippet, truncate_chars};

    #[test]
    fn formats_attachment_sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(human_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn snippet_takes_the_first_line() {
        assert_eq!(snippet("first\nsecond", 20), "first");
    }

    #[test]
    fn truncates_long_text() {
        assert_eq!(truncate_chars("abcdefghij", 4), "abc…");
        assert_eq!(truncate_chars("abc", 4), "abc");
    }

    #[test]
    fn builds_avatars_initials() {
        assert_eq!(initials("Alice"), "A");
        assert_eq!(initials("john doe"), "JD");
        assert_eq!(initials("  "), "?");
    }

    #[test]
    fn markdown_layout_strips_markers() {
        let job = message_layout("**bold** and `code` and *it*", 14.0);
        assert_eq!(job.text, "bold and code and it");
    }

    #[test]
    fn day_label_handles_today_and_yesterday() {
        let today = chrono::Local::now().date_naive();
        assert_eq!(super::day_label(today), "Сегодня");
        if let Some(yesterday) = today.pred_opt() {
            assert_eq!(super::day_label(yesterday), "Вчера");
        }
    }

    #[tokio::test]
    #[ignore = "hits the network"]
    async fn fetches_and_decodes_a_remote_image() {
        let image = super::fetch_image(
            "https://raw.githubusercontent.com/emilk/egui/main/crates/egui/assets/ferris.png",
        )
        .await
        .expect("image");
        assert!(image.resolution()[0] > 0 && image.resolution()[1] > 0);
    }

    #[test]
    fn builds_a_square_qr_matrix() {
        let matrix = qr_matrix("https://discord.com/ra/abcdef").expect("qr matrix");
        assert!(matrix.len() >= 21, "too small: {}", matrix.len());
        assert!(matrix.iter().all(|row| row.len() == matrix.len()));
    }
}
