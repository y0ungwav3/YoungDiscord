use std::path::PathBuf;

/// Directory for config, cached state and the saved session.
pub fn app_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("lumen");
    }
    std::env::temp_dir().join("lumen")
}

pub fn ensure_app_dir() {
    let _ = std::fs::create_dir_all(app_dir());
}

pub fn state_file() -> PathBuf {
    app_dir().join("state.json")
}

pub fn session_file() -> PathBuf {
    app_dir().join("session.json")
}

/// Directory used before the app was renamed to Lumen.
pub fn legacy_app_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("youngdiscord");
    }
    std::env::temp_dir().join("youngdiscord")
}

pub fn legacy_state_file() -> PathBuf {
    legacy_app_dir().join("state.json")
}

pub fn legacy_session_file() -> PathBuf {
    legacy_app_dir().join("session.json")
}
