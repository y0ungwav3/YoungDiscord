use chrono::{DateTime, Local};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph};
use ratatui::Frame;

use crate::app::{App, Focus};
use crate::discord::model::Message;

const ACCENT: Color = Color::Rgb(88, 101, 242);
const CHAT_BG: Color = Color::Rgb(49, 51, 56);
const TEXT: Color = Color::Rgb(219, 222, 225);
const MUTED: Color = Color::Rgb(148, 155, 164);

const AUTHOR_COLORS: [Color; 8] = [
    Color::Rgb(237, 66, 69),
    Color::Rgb(250, 120, 60),
    Color::Rgb(254, 200, 60),
    Color::Rgb(87, 242, 135),
    Color::Rgb(59, 165, 216),
    Color::Rgb(88, 101, 242),
    Color::Rgb(160, 120, 240),
    Color::Rgb(235, 110, 190),
];

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let rows = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .split(area);

    let columns = Layout::horizontal([
        Constraint::Length(24),
        Constraint::Length(28),
        Constraint::Min(24),
    ])
    .split(rows[0]);

    draw_guilds(frame, app, columns[0]);
    draw_channels(frame, app, columns[1]);
    draw_chat(frame, app, columns[2]);
    draw_input(frame, app, rows[1]);
    draw_status(frame, app, rows[2]);

    if app.show_help {
        draw_help(frame, area);
    }
}

fn draw_guilds(frame: &mut Frame, app: &mut App, area: Rect) {
    let items: Vec<ListItem> = app
        .guilds
        .iter()
        .map(|guild| {
            let prefix = if guild.id == "@me" { "@ " } else { "# " };
            ListItem::new(Line::from(vec![
                Span::styled(prefix, Style::default().fg(MUTED)),
                Span::raw(truncate_chars(&guild.name, area.width.saturating_sub(7) as usize)),
            ]))
        })
        .collect();

    let focused = app.focus == Focus::Guilds;
    let list = List::new(items)
        .block(panel(" Servers ", focused))
        .highlight_style(
            Style::default()
                .bg(ACCENT)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▍");

    app.guild_list_state
        .select(if app.guilds.is_empty() { None } else { Some(app.guild_idx) });
    frame.render_stateful_widget(list, area, &mut app.guild_list_state);
}

fn draw_channels(frame: &mut Frame, app: &mut App, area: Rect) {
    let items: Vec<ListItem> = app
        .channels()
        .iter()
        .map(|channel| {
            let prefix = if matches!(channel.kind, 1 | 3) { "@ " } else { "# " };
            ListItem::new(Line::from(vec![
                Span::styled(prefix, Style::default().fg(MUTED)),
                Span::raw(truncate_chars(
                    &channel.display_name(),
                    area.width.saturating_sub(7) as usize,
                )),
            ]))
        })
        .collect();

    let focused = app.focus == Focus::Channels;
    let title = format!(" {} ", truncate_chars(&app.current_guild_name(), 18));
    let list = List::new(items)
        .block(panel(&title, focused))
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(70, 74, 84))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol(" ");

    let selection = if app.channels().is_empty() {
        None
    } else {
        Some(app.channel_idx)
    };
    app.channel_list_state.select(selection);
    frame.render_stateful_widget(list, area, &mut app.channel_list_state);
}

fn draw_chat(frame: &mut Frame, app: &mut App, area: Rect) {
    let channel_name = app.current_channel_name();
    let guild_name = app.current_guild_name();
    let title = if app.current_channel.is_some() {
        format!(" #{channel_name}  ·  {guild_name} ")
    } else {
        " #no-channel ".to_string()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Rgb(64, 68, 75)))
        .style(Style::default().bg(CHAT_BG).fg(TEXT))
        .title(Span::styled(title, Style::default().fg(MUTED)));

    let inner = block.inner(area);
    if inner.width < 6 || inner.height == 0 {
        frame.render_widget(block, area);
        return;
    }

    let mut lines = build_chat_lines(&app.messages, inner.width as usize);

    if app.messages.is_empty() {
        let hint = if app.current_channel.is_some() {
            "No messages loaded yet…"
        } else {
            "Choose a channel: Tab to the channel list, ↑/↓, then Enter."
        };
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(hint, Style::default().fg(MUTED))));
    }

    // Prepending an older page grows the content above the viewport; keep the
    // same messages on screen by shifting the scroll offset by the growth.
    if app.adjust_scroll_on_next_draw {
        app.scroll = app
            .scroll
            .saturating_add(lines.len().saturating_sub(app.total_lines));
        app.adjust_scroll_on_next_draw = false;
    }
    app.total_lines = lines.len();

    let height = inner.height as usize;
    let max_scroll = lines.len().saturating_sub(height);
    app.max_scroll = max_scroll;

    let scroll = app.scroll.min(max_scroll);
    let end = lines.len() - scroll;
    let start = end.saturating_sub(height);
    let visible: Vec<Line> = lines.drain(start..end).collect();

    frame.render_widget(Paragraph::new(visible).block(block), area);
}

fn draw_input(frame: &mut Frame, app: &mut App, area: Rect) {
    if app
        .typing
        .as_ref()
        .map(|typing| typing.at.elapsed().as_secs() >= 8)
        .unwrap_or(false)
    {
        app.typing = None;
    }

    let title = if app.editing {
        " Message — Enter to send, Esc to cancel ".to_string()
    } else if let Some(typing) = &app.typing {
        format!(" {} печатает… ", truncate_chars(&typing.name, 40))
    } else {
        " Message — press i to type ".to_string()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if app.editing { ACCENT } else { Color::Rgb(64, 68, 75) }))
        .style(Style::default().bg(CHAT_BG))
        .title(Span::styled(title, Style::default().fg(MUTED)));

    let content = if app.input.is_empty() {
        if app.editing {
            vec![Span::styled("› ", Style::default().fg(ACCENT))]
        } else {
            vec![
                Span::styled("› ", Style::default().fg(MUTED)),
                Span::styled(
                    "type a message…",
                    Style::default().fg(MUTED).add_modifier(Modifier::DIM),
                ),
            ]
        }
    } else {
        vec![
            Span::styled("› ", Style::default().fg(ACCENT)),
            Span::raw(app.input.clone()),
        ]
    };

    frame.render_widget(Paragraph::new(Line::from(content)).block(block), area);

    if app.editing {
        let x = area
            .x
            .saturating_add(3)
            .saturating_add(app.input.chars().count() as u16)
            .min(area.right().saturating_sub(2));
        let y = area.y.saturating_add(1);
        frame.set_cursor_position((x, y));
    }
}

fn draw_status(frame: &mut Frame, app: &mut App, area: Rect) {
    let online = app.status == "online";
    let dot = if online { "● online" } else { app.status.as_str() };

    let user = app
        .user
        .as_ref()
        .map(|user| user.handle())
        .unwrap_or_else(|| "not connected".to_string());

    let mut spans = vec![
        Span::styled(
            format!(" {dot} "),
            Style::default()
                .fg(if online { Color::Rgb(87, 242, 135) } else { Color::Rgb(254, 200, 60) })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("│ ", Style::default().fg(Color::Rgb(90, 95, 104))),
        Span::styled(user, Style::default().fg(Color::White)),
    ];

    if online {
        spans.push(Span::styled(
            format!("  ({} servers)", app.guilds.len().saturating_sub(1)),
            Style::default().fg(MUTED),
        ));
    }

    if app.loading_history {
        spans.push(Span::styled(
            "  · loading older messages…",
            Style::default().fg(MUTED),
        ));
    }

    let hints = "Tab focus · ↑↓ select · Enter open · i type · PgUp/PgDn scroll · ? help · q quit";
    spans.push(Span::styled(
        format!("   {hints}"),
        Style::default().fg(Color::Rgb(170, 176, 186)),
    ));

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(Color::Rgb(40, 42, 48))),
        area,
    );
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let popup = centered_rect(64, 16, area);
    frame.render_widget(Clear, popup);

    let lines = vec![
        Line::from(Span::styled(
            "discord-tui — keys",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  Tab / Shift-Tab   switch pane (servers → channels → input)"),
        Line::from("  ↑ ↓ / j k         move selection"),
        Line::from("  Enter             open channel / start typing"),
        Line::from("  i                 start typing"),
        Line::from("  Esc               stop typing"),
        Line::from("  PgUp / PgDn       scroll the chat (PgUp at the top loads older)"),
        Line::from("  Home / End        jump to the oldest / newest message"),
        Line::from("  r                 reload channels and history"),
        Line::from("  q / Ctrl-C        quit"),
        Line::from(""),
        Line::from(Span::styled(
            "  press any key to close",
            Style::default().fg(MUTED),
        )),
    ];

    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(ACCENT))
                .style(Style::default().bg(Color::Rgb(32, 34, 37))),
        ),
        popup,
    );
}

fn panel(title: &str, focused: bool) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused { ACCENT } else { Color::Rgb(64, 68, 75) }))
        .style(Style::default().bg(Color::Rgb(43, 45, 49)))
        .title(Span::styled(
            title.to_string(),
            Style::default().fg(if focused { Color::White } else { MUTED }),
        ))
}

fn build_chat_lines(messages: &[Message], width: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    for message in messages {
        let time = format_time(&message.timestamp);
        let name = truncate_chars(&message.author.display_name(), 32);
        let color = color_for(&message.author.id);
        let prefix_len = time.chars().count() + 1 + name.chars().count() + 2;
        let indent = " ".repeat(prefix_len.min(width.saturating_sub(8)));

        if let Some(reply) = &message.referenced_message {
            let reply_author = truncate_chars(&reply.author.display_name(), 24);
            let reply_text = snippet(&reply.content, width.saturating_sub(12));
            lines.push(Line::from(Span::styled(
                format!("  ↳ {reply_author}: {reply_text}"),
                Style::default().fg(Color::Rgb(120, 126, 136)),
            )));
        }

        if message.content.trim().is_empty() {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{time} "),
                    Style::default().fg(Color::Rgb(120, 126, 136)),
                ),
                Span::styled(
                    name.clone(),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled("(no text content)", Style::default().fg(MUTED)),
            ]));
        } else {
            let mut first = true;
            for part in message.content.split('\n') {
                let available = width.saturating_sub(prefix_len).max(8);
                for chunk in wrap(part, available) {
                    if first {
                        lines.push(Line::from(vec![
                            Span::styled(
                                format!("{time} "),
                                Style::default().fg(Color::Rgb(120, 126, 136)),
                            ),
                            Span::styled(
                                name.clone(),
                                Style::default().fg(color).add_modifier(Modifier::BOLD),
                            ),
                            Span::raw("  "),
                            Span::raw(chunk),
                        ]));
                        first = false;
                    } else {
                        lines.push(Line::from(vec![
                            Span::raw(indent.clone()),
                            Span::raw(chunk),
                        ]));
                    }
                }
            }
        }

        if message.edited_timestamp.is_some() {
            if let Some(last) = lines.last_mut() {
                last.spans.push(Span::styled(
                    " (edited)",
                    Style::default()
                        .fg(Color::Rgb(110, 115, 125))
                        .add_modifier(Modifier::DIM),
                ));
            }
        }

        for attachment in &message.attachments {
            let icon = match attachment.content_type.as_deref() {
                Some(kind) if kind.starts_with("image/") => "🖼",
                Some(kind) if kind.starts_with("video/") => "🎬",
                Some(kind) if kind.starts_with("audio/") => "🎵",
                _ => "📎",
            };
            let filename = truncate_chars(&attachment.filename, width.saturating_sub(18));
            lines.push(Line::from(Span::styled(
                format!("  {icon} {filename} ({})", human_size(attachment.size)),
                Style::default().fg(Color::Rgb(150, 170, 200)),
            )));
            if !attachment.url.is_empty() {
                let url = truncate_chars(&attachment.url, width.saturating_sub(6));
                lines.push(Line::from(Span::styled(
                    format!("    {url}"),
                    Style::default().fg(Color::Rgb(100, 106, 116)),
                )));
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
                let text = truncate_chars(&header, width.saturating_sub(6));
                lines.push(Line::from(Span::styled(
                    format!("  │ {text}"),
                    Style::default().fg(Color::Rgb(165, 155, 225)),
                )));
            }
        }

        if !message.reactions.is_empty() {
            let mut spans = vec![Span::raw("  ")];
            for (index, reaction) in message.reactions.iter().enumerate() {
                if index > 0 {
                    spans.push(Span::raw("   "));
                }
                let style = if reaction.me {
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Rgb(140, 146, 156))
                };
                spans.push(Span::styled(
                    format!("{} {}", reaction.emoji.display(), reaction.count),
                    style,
                ));
            }
            lines.push(Line::from(spans));
        }

        lines.push(Line::from(""));
    }

    lines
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

fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut count = 0usize;

    for word in text.split(' ') {
        let word_len = word.chars().count();

        if count > 0 && count + 1 + word_len > width {
            lines.push(std::mem::take(&mut line));
            count = 0;
        }

        if count == 0 && word_len > width {
            let mut buffer = String::new();
            let mut taken = 0usize;
            for ch in word.chars() {
                buffer.push(ch);
                taken += 1;
                if taken == width {
                    lines.push(std::mem::take(&mut buffer));
                    taken = 0;
                }
            }
            line = buffer;
            count = taken;
            continue;
        }

        if count > 0 {
            line.push(' ');
            count += 1;
        }
        line.push_str(word);
        count += word_len;
    }

    lines.push(line);
    lines
}

fn format_time(raw: &str) -> String {
    match DateTime::parse_from_rfc3339(raw) {
        Ok(time) => time.with_timezone(&Local).format("%H:%M").to_string(),
        Err(_) => "--:--".to_string(),
    }
}

fn color_for(id: &str) -> Color {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    AUTHOR_COLORS[(hash as usize) % AUTHOR_COLORS.len()]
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

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::{human_size, snippet, wrap};

    #[test]
    fn wraps_on_spaces() {
        assert_eq!(wrap("hello world foo", 11), vec!["hello world", "foo"]);
    }

    #[test]
    fn splits_long_words() {
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn keeps_empty_text() {
        assert_eq!(wrap("", 10), vec![""]);
    }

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
}

#[cfg(test)]
mod render_tests {
    use super::draw;
    use crate::app::{App, Guild};
    use crate::discord::model::{Attachment, Channel, Message, User};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn user() -> User {
        User {
            id: "1".into(),
            username: "alice".into(),
            global_name: None,
            discriminator: None,
            bot: false,
        }
    }

    #[test]
    fn renders_panels_and_message() {
        let mut app = App::new();
        app.user = Some(user());
        app.status = "online".into();
        app.guilds = vec![Guild {
            id: "g1".into(),
            name: "Test Server".into(),
            loaded: true,
            channels: vec![Channel {
                id: "c1".into(),
                name: Some("general".into()),
                kind: 0,
                position: 0,
                parent_id: None,
                recipients: Vec::new(),
            }],
        }];
        app.current_channel = Some("c1".into());
        app.messages = vec![Message {
            id: "m1".into(),
            channel_id: "c1".into(),
            author: user(),
            content: "hello from the test".into(),
            timestamp: "2026-12-08T10:00:00+00:00".into(),
            edited_timestamp: Some("2026-12-08T10:01:00+00:00".into()),
            attachments: vec![Attachment {
                id: "a1".into(),
                filename: "log.txt".into(),
                size: 2048,
                url: "https://cdn.example/log.txt".into(),
                content_type: None,
            }],
            embeds: Vec::new(),
            reactions: Vec::new(),
            referenced_message: None,
        }];

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal.draw(|frame| draw(frame, &mut app)).expect("draw");

        let buffer = terminal.backend().buffer().clone();
        let screen: String = buffer.content.iter().map(|cell| cell.symbol()).collect();

        assert!(screen.contains("Test Server"), "guild missing:\n{screen}");
        assert!(screen.contains("general"), "channel missing:\n{screen}");
        assert!(screen.contains("hello from the test"), "message missing:\n{screen}");
        assert!(screen.contains("alice"), "author missing:\n{screen}");
        assert!(screen.contains("online"), "status missing:\n{screen}");
        assert!(screen.contains("log.txt"), "attachment missing:\n{screen}");
        assert!(screen.contains("2.0 KB"), "attachment size missing:\n{screen}");
        assert!(screen.contains("(edited)"), "edited marker missing:\n{screen}");
    }
}
