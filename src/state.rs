use serde::{Deserialize, Serialize};

use crate::paths;

/// UI state that should survive restarts.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SavedState {
    #[serde(default)]
    pub guild_id: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
}

pub fn load_state() -> SavedState {
    std::fs::read_to_string(paths::state_file())
        .or_else(|_| std::fs::read_to_string(paths::legacy_state_file()))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_state(state: &SavedState) {
    paths::ensure_app_dir();
    if let Ok(text) = serde_json::to_string_pretty(state) {
        let _ = std::fs::write(paths::state_file(), text);
    }
}

/// A gateway session that can be resumed without a full IDENTIFY.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub resume_url: String,
    pub session_id: String,
    pub seq: u64,
    #[serde(default)]
    pub saved_at: i64,
}

/// Discord keeps sessions resumable for a few minutes; older entries are useless.
const SESSION_MAX_AGE_SECS: i64 = 240;

#[allow(dead_code)]
pub fn load_session() -> Option<SavedSession> {
    let path = paths::session_file();
    let text = std::fs::read_to_string(&path)
        .or_else(|_| std::fs::read_to_string(paths::legacy_session_file()))
        .ok()?;
    let session: SavedSession = serde_json::from_str(&text).ok()?;

    let age = chrono::Utc::now().timestamp() - session.saved_at;
    if !(0..=SESSION_MAX_AGE_SECS).contains(&age) {
        let _ = std::fs::remove_file(&path);
        return None;
    }

    Some(session)
}

pub fn save_session(session: &SavedSession) {
    paths::ensure_app_dir();
    if let Ok(text) = serde_json::to_string_pretty(session) {
        let _ = std::fs::write(paths::session_file(), text);
    }
}

pub fn clear_session() {
    let _ = std::fs::remove_file(paths::session_file());
    let _ = std::fs::remove_file(paths::legacy_session_file());
}
