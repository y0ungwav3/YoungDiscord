use std::time::Duration;

use eframe::egui;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::app::{App, AppEvent};
use crate::config::Config;
use crate::discord::gateway::{self, ClientCommand};
use crate::discord::model::Message;
use crate::discord::remote_auth::{self, RemoteAuthEvent};
use crate::discord::rest::Rest;

const ACCENT: egui::Color32 = egui::Color32::from_rgb(88, 101, 242);
const BG: egui::Color32 = egui::Color32::from_rgb(49, 51, 56);
const PANEL_BG: egui::Color32 = egui::Color32::from_rgb(43, 45, 49);
const TEXT: egui::Color32 = egui::Color32::from_rgb(219, 222, 225);
const MUTED: egui::Color32 = egui::Color32::from_rgb(148, 155, 164);
const DIM: egui::Color32 = egui::Color32::from_rgb(110, 116, 126);
const GREEN: egui::Color32 = egui::Color32::from_rgb(87, 242, 135);
const YELLOW: egui::Color32 = egui::Color32::from_rgb(254, 200, 60);
const RED: egui::Color32 = egui::Color32::from_rgb(237, 66, 69);
const LINK: egui::Color32 = egui::Color32::from_rgb(120, 160, 220);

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
}

impl Gui {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: Option<Config>,
        runtime: Handle,
        ui_tx: UnboundedSender<AppEvent>,
        ui_rx: UnboundedReceiver<AppEvent>,
    ) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.window_fill = PANEL_BG;
        visuals.override_text_color = Some(TEXT);
        cc.egui_ctx.set_visuals(visuals);

        let mut gui = Self {
            app: None,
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
        };

        if let Some(config) = config {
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
        egui::Panel::top("header").exact_size(38.0).show(ui, |ui| self.header(ui));
        egui::Panel::bottom("status")
            .exact_size(26.0)
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::bottom("composer")
            .exact_size(52.0)
            .show(ui, |ui| self.composer(ui));
        egui::Panel::left("sidebar")
            .exact_size(232.0)
            .resizable(false)
            .show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default().show(ui, |ui| self.chat(ui));
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let (guild, channel, status, user, online) = {
            let app = self.app.as_ref().expect("app state");
            (
                app.current_guild_name(),
                app.current_channel_name(),
                app.status.clone(),
                app.user.as_ref().map(|user| user.handle()),
                app.status == "online",
            )
        };

        ui.add_space(6.0);
        let mut do_refresh = false;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("YoungDiscord")
                    .size(17.0)
                    .strong()
                    .color(ACCENT),
            );
            ui.separator();
            ui.label(egui::RichText::new(format!("{guild}  /  #{channel}")).color(TEXT));

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("⟳")
                    .on_hover_text("Обновить каналы и историю")
                    .clicked()
                {
                    do_refresh = true;
                }
                ui.label(
                    egui::RichText::new(if online { "● online".to_string() } else { status })
                        .color(if online { GREEN } else { YELLOW }),
                );
                if let Some(user) = user {
                    ui.label(egui::RichText::new(user).color(MUTED));
                }
            });
        });

        if do_refresh {
            if let Some(app) = self.app.as_mut() {
                if let Some(tx) = self.cmd_tx.as_ref() {
                    app.refresh(tx);
                }
            }
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let (guilds, loading, typing) = {
            let app = self.app.as_mut().expect("app state");
            (
                app.guilds.len().saturating_sub(1),
                app.loading_history,
                app.typing_label(),
            )
        };

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("{guilds} servers"))
                    .small()
                    .color(MUTED),
            );
            if loading {
                ui.label(egui::RichText::new("· loading older messages…").small().color(MUTED));
            }
            if let Some(typing) = typing {
                ui.label(egui::RichText::new(format!("· {typing}")).small().color(MUTED));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new("Enter — отправить · прокрутка вверх — история")
                        .small()
                        .color(DIM),
                );
            });
        });
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let can_send = self
            .app
            .as_ref()
            .and_then(|app| app.current_channel.clone())
            .is_some();
        let mut do_send = false;

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 120.0).max(120.0);
            let response = ui.add_enabled(
                can_send,
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text("Написать сообщение…")
                    .desired_width(width),
            );

            if self.focus_input {
                response.request_focus();
                self.focus_input = false;
            }

            let enter = response.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let clicked = ui
                .add_enabled(
                    can_send && !self.input.trim().is_empty(),
                    egui::Button::new("Отправить"),
                )
                .clicked();

            if enter || clicked {
                do_send = true;
            }
        });

        if do_send {
            let content = std::mem::take(&mut self.input);
            if let Some(app) = self.app.as_mut() {
                if let Some(tx) = self.cmd_tx.as_ref() {
                    app.send(&content, tx);
                }
            }
            self.focus_input = true;
            ui.ctx().request_repaint();
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let mut guild_click: Option<usize> = None;
        let mut channel_click: Option<usize> = None;

        {
            let app = self.app.as_ref().expect("app state");
            egui::ScrollArea::vertical()
                .id_salt("sidebar")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("SERVERS").small().color(MUTED));
                    ui.add_space(2.0);

                    for (index, guild) in app.guilds.iter().enumerate() {
                        let prefix = if guild.id == "@me" { "@" } else { "#" };
                        let label = format!("{prefix} {}", guild.name);
                        if ui
                            .selectable_label(index == app.guild_idx, label)
                            .clicked()
                        {
                            guild_click = Some(index);
                        }
                    }

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(4.0);

                    let title = format!("{}", app.current_guild_name().to_uppercase());
                    ui.label(egui::RichText::new(title).small().color(MUTED));
                    ui.add_space(2.0);

                    for (index, channel) in app.channels().iter().enumerate() {
                        let prefix = if matches!(channel.kind, 1 | 3) { "@" } else { "#" };
                        let label = format!("{prefix} {}", channel.display_name());
                        if ui
                            .selectable_label(index == app.channel_idx, label)
                            .clicked()
                        {
                            channel_click = Some(index);
                        }
                    }
                });
        }

        let tx = self.cmd_tx.clone();
        if let (Some(app), Some(tx)) = (self.app.as_mut(), tx.as_ref()) {
            if let Some(index) = guild_click {
                app.select_guild(index, tx);
            } else if let Some(index) = channel_click {
                app.select_channel(index, tx);
                self.focus_input = true;
            }
        }
    }

    fn chat(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);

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

                    for message in &app.messages {
                        draw_message(ui, message);
                    }
                })
        };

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
                    egui::RichText::new("YoungDiscord")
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

        if self.app.is_none() {
            self.login_ui(ui);
        } else {
            self.main_ui(ui);
        }

        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
}

fn draw_message(ui: &mut egui::Ui, message: &Message) {
    if let Some(reply) = &message.referenced_message {
        ui.label(
            egui::RichText::new(format!(
                "↳ {}: {}",
                reply.author.display_name(),
                snippet(&reply.content, 90)
            ))
            .small()
            .color(DIM),
        );
    }

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(
            egui::RichText::new(format_time(&message.timestamp))
                .small()
                .color(DIM),
        );
        ui.label(
            egui::RichText::new(message.author.display_name())
                .color(author_color(&message.author.id))
                .strong(),
        );
        if message.author.bot {
            ui.label(
                egui::RichText::new("BOT")
                    .small()
                    .color(egui::Color32::WHITE)
                    .background_color(ACCENT),
            );
        }
        if message.content.is_empty() {
            ui.label(egui::RichText::new("(no text content)").color(DIM).italics());
        } else {
            ui.label(egui::RichText::new(message.content.as_str()).color(TEXT));
        }
        if message.edited_timestamp.is_some() {
            ui.label(egui::RichText::new("(edited)").small().color(DIM));
        }
    });

    for attachment in &message.attachments {
        let icon = match attachment.content_type.as_deref() {
            Some(kind) if kind.starts_with("image/") => "🖼",
            Some(kind) if kind.starts_with("video/") => "🎬",
            Some(kind) if kind.starts_with("audio/") => "🎵",
            _ => "📎",
        };
        ui.label(
            egui::RichText::new(format!(
                "  {icon} {} ({})",
                attachment.filename,
                human_size(attachment.size)
            ))
            .color(LINK),
        );
        if !attachment.url.is_empty() {
            ui.label(egui::RichText::new(format!("    {}", attachment.url)).small().color(DIM));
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
            ui.label(egui::RichText::new(format!("  │ {header}")).color(
                egui::Color32::from_rgb(165, 155, 225),
            ));
        }
    }

    if !message.reactions.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            for reaction in &message.reactions {
                let text = format!("{} {}", reaction.emoji.display(), reaction.count);
                if reaction.me {
                    ui.label(egui::RichText::new(text).color(ACCENT).strong());
                } else {
                    ui.label(egui::RichText::new(text).color(MUTED));
                }
            }
        });
    }

    ui.add_space(8.0);
}

fn format_time(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|time| time.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_else(|_| "--:--".to_string())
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
    use super::{human_size, qr_matrix, snippet, truncate_chars};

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
    fn builds_a_square_qr_matrix() {
        let matrix = qr_matrix("https://discord.com/ra/abcdef").expect("qr matrix");
        assert!(matrix.len() >= 21, "too small: {}", matrix.len());
        assert!(matrix.iter().all(|row| row.len() == matrix.len()));
    }
}
