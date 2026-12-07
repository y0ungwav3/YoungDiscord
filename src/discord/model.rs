use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub discriminator: Option<String>,
    #[serde(default)]
    pub bot: bool,
}

impl User {
    pub fn display_name(&self) -> String {
        self.global_name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.username.clone())
    }

    /// `name` for modern accounts, `name#1234` for legacy ones.
    pub fn handle(&self) -> String {
        match self.discriminator.as_deref() {
            Some(disc) if disc != "0" && !disc.is_empty() => {
                format!("{}#{disc}", self.username)
            }
            _ => self.username.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuildInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub recipients: Vec<User>,
}

impl Channel {
    pub fn display_name(&self) -> String {
        if matches!(self.kind, 1 | 3) {
            let names: Vec<String> = self
                .recipients
                .iter()
                .map(|user| user.display_name())
                .collect();
            if names.is_empty() {
                "direct message".to_string()
            } else {
                names.join(", ")
            }
        } else {
            self.name.clone().unwrap_or_else(|| "unnamed".to_string())
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    pub id: String,
    pub channel_id: String,
    pub author: User,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub referenced_message: Option<Box<Message>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReadyPayload {
    pub session_id: String,
    #[serde(default)]
    pub resume_gateway_url: Option<String>,
    pub user: User,
    #[serde(default)]
    pub private_channels: Vec<Channel>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuildPayload {
    pub id: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub name: Option<String>,
    #[serde(default)]
    pub channels: Vec<Channel>,
}
