use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Köprü açılınca Discord'u da başlat
    pub launch_on_start: bool,
    /// Köprüsüz açılmış Discord'u otomatik olarak köprüyle yeniden başlat
    pub auto_fix: bool,
    /// Köprüden çıkarken Discord'u da kapat (köprü olmadan bağlanamaz)
    pub close_discord_on_exit: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { launch_on_start: true, auto_fix: true, close_discord_on_exit: true }
    }
}

impl Settings {
    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join("settings.json")
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)
    }

    /// Arayüzden gelen tek bir ayarı değiştirir.
    pub fn set(&mut self, key: &str, value: bool) -> bool {
        match key {
            "launch_on_start" => self.launch_on_start = value,
            "auto_fix" => self.auto_fix = value,
            "close_discord_on_exit" => self.close_discord_on_exit = value,
            _ => return false,
        }
        true
    }
}
