use std::sync::{Mutex, OnceLock};

use gtk::glib;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enable_background_play: bool,
    /// Read by the player service until it has saved a volume.
    #[serde(skip_serializing_if = "Option::is_none")]
    volume: Option<f64>,
    pub sidebar_pinned: bool,
    pub dynamic_theme: bool,
    /// Calm's default scene when unset.
    pub scene_id: Option<String>,
    pub scene_sound: bool,
    pub scene_volume: f64,
    pub scene_animate: bool,
    pub scene_when_idle: bool,
    pub language_checked_for: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enable_background_play: true,
            volume: None,
            sidebar_pinned: true,
            dynamic_theme: true,
            scene_id: None,
            scene_sound: false,
            scene_volume: 1.0,
            scene_animate: true,
            scene_when_idle: false,
            language_checked_for: None,
        }
    }
}

fn file_path() -> Option<std::path::PathBuf> {
    let dir = glib::user_config_dir().join("still");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("settings.json"))
}

fn cell() -> &'static Mutex<Settings> {
    static CELL: OnceLock<Mutex<Settings>> = OnceLock::new();
    CELL.get_or_init(|| {
        let loaded = file_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Mutex::new(loaded)
    })
}

pub fn get() -> Settings {
    cell().lock().map(|s| s.clone()).unwrap_or_default()
}

pub fn update(change: impl FnOnce(&mut Settings)) {
    let Ok(mut settings) = cell().lock() else { return };
    change(&mut settings);
    let Some(path) = file_path() else { return };
    let json = serde_json::to_string_pretty(&*settings).expect("settings serialize");
    if let Err(e) = std::fs::write(path, json) {
        eprintln!("[settings] couldn't save: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_keep_their_defaults() {
        let settings: Settings = serde_json::from_str(r#"{"scene_volume":0.4}"#).unwrap();
        assert_eq!(settings, Settings { scene_volume: 0.4, ..Default::default() });
    }
}
