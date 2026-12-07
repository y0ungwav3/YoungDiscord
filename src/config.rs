use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

const KEYRING_SERVICE: &str = "discord-tui";
const KEYRING_ACCOUNT: &str = "default";

#[derive(Debug, Clone)]
pub struct Config {
    pub token: String,
    pub is_bot: bool,
}

#[derive(Debug, Deserialize)]
struct FileConfig {
    token: String,
    #[serde(default)]
    bot: bool,
}

pub fn load() -> Result<Config> {
    let mut token: Option<String> = None;
    let mut is_bot = false;
    let mut save_token = false;
    let mut forget_token = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-t" | "--token" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("`--token` requires a value"))?;
                token = Some(value);
            }
            "--bot" => is_bot = true,
            "--save-token" => save_token = true,
            "--forget-token" => forget_token = true,
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(anyhow!("unknown argument `{other}`\n\n{}", help_text())),
        }
    }

    if forget_token {
        match keyring_entry()?.delete_credential() {
            Ok(()) => println!("Token removed from the system keyring."),
            Err(err) => println!("Could not remove the token: {err}"),
        }
        std::process::exit(0);
    }

    let file_config = read_config_file()?;

    if token.is_none() {
        token = std::env::var("DISCORD_TOKEN")
            .ok()
            .filter(|value| !value.trim().is_empty());
    }

    if token.is_none() {
        token = read_keyring_token();
    }

    if token.is_none() {
        if let Some(file) = &file_config {
            token = Some(file.token.clone());
        }
    }

    if let Some(file) = &file_config {
        is_bot |= file.bot;
    }

    let mut token = token
        .ok_or_else(|| anyhow!("no Discord token found.\n\n{}", help_text()))?
        .trim()
        .to_string();

    // Accept tokens copied straight from the bot section of the portal.
    if let Some(stripped) = token.strip_prefix("Bot ") {
        token = stripped.trim().to_string();
        is_bot = true;
    }

    if token.is_empty() {
        return Err(anyhow!("the Discord token is empty"));
    }

    if save_token {
        match keyring_entry()?.set_password(&token) {
            Ok(()) => println!(
                "Token saved to the system keyring (service `{KEYRING_SERVICE}`, account `{KEYRING_ACCOUNT}`)."
            ),
            Err(err) => return Err(anyhow!("could not save the token to the keyring: {err}")),
        }
        std::process::exit(0);
    }

    Ok(Config { token, is_bot })
}

fn keyring_entry() -> Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .context("failed to open the system keyring")
}

fn read_keyring_token() -> Option<String> {
    let entry = keyring_entry().ok()?;
    match entry.get_password() {
        Ok(token) if !token.trim().is_empty() => Some(token),
        _ => None,
    }
}

fn read_config_file() -> Result<Option<FileConfig>> {
    for path in config_paths() {
        if path.is_file() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            let parsed: FileConfig = toml::from_str(&text)
                .with_context(|| format!("failed to parse {}", path.display()))?;
            return Ok(Some(parsed));
        }
    }
    Ok(None)
}

fn config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();

    if let Ok(explicit) = std::env::var("DISCORD_TUI_CONFIG") {
        paths.push(PathBuf::from(explicit));
    }

    if let Ok(appdata) = std::env::var("APPDATA") {
        paths.push(
            PathBuf::from(appdata)
                .join("discord-tui")
                .join("config.toml"),
        );
    }

    paths.push(PathBuf::from("config.toml"));
    paths
}

fn help_text() -> String {
    format!(
        "discord-tui — a terminal client for Discord\n\
         \n\
         Usage: discord-tui [--token <TOKEN>] [--bot] [--save-token] [--forget-token]\n\
         \n\
         The token is looked up in this order:\n\
         \x20 1. --token <TOKEN>\n\
         \x20 2. DISCORD_TOKEN environment variable\n\
         \x20 3. the system keyring (Windows Credential Manager)\n\
         \x20 4. config.toml (./config.toml or {})\n\
         \n\
         Options:\n\
         \x20 --save-token     store the resolved token in the system keyring\n\
         \x20 --forget-token   remove the token from the system keyring\n\
         \x20 --bot            use the bot authorization scheme\n\
         \n\
         Config file format:\n\
         \x20 token = \"your-token-here\"\n\
         \x20 bot = false   # true for a bot token\n\
         \n\
         Logs are written to {}",
        std::env::var("APPDATA")
            .map(|dir| format!("{dir}\\discord-tui\\config.toml"))
            .unwrap_or_else(|_| "%APPDATA%\\discord-tui\\config.toml".to_string()),
        crate::debug::log_path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "the system temp directory".to_string()),
    )
}

fn print_help() {
    println!("{}", help_text());
}
