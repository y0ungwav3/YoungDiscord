mod app;
mod config;
mod debug;
mod discord;
mod paths;
mod state;
mod ui;

use std::io::stdout;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::app::App;

fn main() -> Result<()> {
    debug::init();
    let config = config::load()?;
    debug::log(&format!(
        "starting discord-tui (bot={}, token length={})",
        config.is_bot,
        config.token.len()
    ));

    let rest = discord::rest::Rest::new(config.token.clone(), config.is_bot)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ui_tx, ui_rx) = mpsc::unbounded_channel();
    runtime.spawn(discord::gateway::run(config, rest, cmd_rx, ui_tx));

    let mut terminal = setup_terminal()?;
    let _guard = TerminalGuard;
    let result = run_app(&mut terminal, cmd_tx, ui_rx);
    restore_terminal(&mut terminal)?;
    result
}

fn setup_terminal() -> Result<Terminal<CrosstermBackend<std::io::Stdout>>> {
    enable_raw_mode()?;
    let mut out = stdout();
    execute!(out, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(out);
    let terminal = Terminal::new(backend)?;
    Ok(terminal)
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    cmd_tx: mpsc::UnboundedSender<discord::gateway::ClientCommand>,
    mut ui_rx: mpsc::UnboundedReceiver<app::AppEvent>,
) -> Result<()> {
    let mut app = App::new();

    loop {
        while let Ok(event) = ui_rx.try_recv() {
            app.handle_event(event, &cmd_tx);
        }

        terminal.draw(|frame| ui::draw(frame, &mut app))?;

        if event::poll(Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Release {
                    app.handle_key(key, &cmd_tx);
                }
            }
        }

        if app.quit {
            break;
        }
    }

    Ok(())
}

/// Restores the terminal even if the app panics.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}
