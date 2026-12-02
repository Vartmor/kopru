//! "Bilgisayar açılınca başlat": Linux'ta XDG autostart, Windows'ta
//! HKCU\...\Run kaydı. İkisi de yönetici izni gerektirmez.
//! Otomatik başlatmada `--tray` verilir: pencere açılmaz, tepside başlar.

use anyhow::Result;

/// Çalışan programın kalıcı yolu (AppImage'da geçici bağlama noktası değil).
pub fn exe_path() -> Result<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("APPIMAGE") {
        return Ok(p.into());
    }
    Ok(std::env::current_exe()?)
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    use anyhow::{Context, Result};

    fn desktop_file() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("autostart").join("kopru.desktop"))
    }

    pub fn is_enabled() -> bool {
        desktop_file().is_some_and(|p| p.is_file())
    }

    pub fn set(enable: bool) -> Result<()> {
        let path = desktop_file().context("yapılandırma klasörü bulunamadı")?;
        if !enable {
            if path.exists() {
                std::fs::remove_file(&path)?;
            }
            return Ok(());
        }
        let exe = super::exe_path()?;
        let exe = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(
            &path,
            format!(
                "[Desktop Entry]\nType=Application\nName=Köprü\nComment=Discord için DPI atlatma köprüsü\n\
                 Exec=\"{exe}\" --tray\nIcon=kopru\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
            ),
        )?;
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use anyhow::Result;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "Kopru";

    pub fn is_enabled() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN, KEY_READ)
            .and_then(|k| k.get_value::<String, _>(NAME))
            .is_ok()
    }

    pub fn set(enable: bool) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(RUN, KEY_READ | KEY_WRITE)?;
        if enable {
            let exe = super::exe_path()?;
            key.set_value(NAME, &format!("\"{}\" --tray", exe.display()))?;
        } else if key.get_value::<String, _>(NAME).is_ok() {
            key.delete_value(NAME)?;
        }
        Ok(())
    }
}

pub use imp::{is_enabled, set};
