use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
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
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Member {
    pub user: User,
    #[serde(default)]
    pub nick: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PresenceUser {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: u8,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Presence {
    pub user: PresenceUser,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub activities: Vec<Activity>,
}

impl Presence {
    pub fn activity_label(&self) -> Option<String> {
        for activity in &self.activities {
            // Type 4 is a custom status: show its text, not the "Custom Status" name.
            if activity.kind == 4 {
                if let Some(state) = activity.state.as_ref().filter(|state| !state.is_empty()) {
                    return Some(state.clone());
                }
                continue;
            }
            if activity.name.is_empty() {
                continue;
            }
            return Some(match activity.kind {
                0 => format!("Играет в {}", activity.name),
                1 => format!("Стримит {}", activity.name),
                2 => format!("Слушает {}", activity.name),
                3 => format!("Смотрит {}", activity.name),
                5 => format!("Соревнуется в {}", activity.name),
                _ => activity.name.clone(),
            });
        }
        None
    }
}

impl Member {
    pub fn display_name(&self) -> String {
        self.nick
            .clone()
            .filter(|nick| !nick.is_empty())
            .unwrap_or_else(|| self.user.display_name())
    }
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
pub struct Attachment {
    #[allow(dead_code)]
    pub id: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Embed {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default, rename = "type")]
    #[allow(dead_code)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Emoji {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

impl Emoji {
    pub fn display(&self) -> String {
        match (&self.name, &self.id) {
            (Some(name), Some(_)) => format!(":{name}:"),
            (Some(name), None) => name.clone(),
            _ => "?".to_string(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Reaction {
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub me: bool,
    pub emoji: Emoji,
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
    pub edited_timestamp: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub embeds: Vec<Embed>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    #[allow(dead_code)]
    pub referenced_message: Option<Box<Message>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeletedMessage {
    pub id: String,
    pub channel_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TypingMember {
    #[serde(default)]
    pub user: Option<User>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TypingPayload {
    pub channel_id: String,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub member: Option<TypingMember>,
}

#[cfg(test)]
mod tests {
    use super::{Activity, Presence, PresenceUser};

    fn presence(activities: Vec<Activity>) -> Presence {
        Presence {
            user: PresenceUser { id: "1".into() },
            status: "online".into(),
            activities,
        }
    }

    #[test]
    fn playing_activity_is_formatted() {
        let value = presence(vec![Activity {
            name: "Dota 2".into(),
            state: None,
            kind: 0,
        }]);
        assert_eq!(value.activity_label().as_deref(), Some("Играет в Dota 2"));
    }

    #[test]
    fn custom_status_uses_its_text() {
        let value = presence(vec![Activity {
            name: "Custom Status".into(),
            state: Some("на позитиве".into()),
            kind: 4,
        }]);
        assert_eq!(value.activity_label().as_deref(), Some("на позитиве"));
    }

    #[test]
    fn empty_custom_status_is_ignored() {
        let value = presence(vec![Activity {
            name: "Custom Status".into(),
            state: None,
            kind: 4,
        }]);
        assert!(value.activity_label().is_none());
    }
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
    #[serde(default)]
    pub members: Vec<Member>,
    #[serde(default)]
    pub presences: Vec<Presence>,
}
