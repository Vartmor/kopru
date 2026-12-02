//! Linux: Köprü'nün kurduğu Discord için uygulama menüsüne kısayol.
//! Kısayol Discord'u doğrudan değil, Köprü üzerinden (`--open-discord`) açar;
//! böylece Discord her zaman köprüyle başlar.

use std::path::PathBuf;

use anyhow::{Context, Result};
use kopru_core::install;

pub fn write_discord_entry() -> Result<()> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .context("HOME yok")?;
    let apps = data.join("applications");
    std::fs::create_dir_all(&apps)?;
    let exe = crate::autostart::exe_path()?;
    let exe = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let icon = install::linux_install_dir()
        .map(|d| d.join("Discord").join("discord.png"))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "kopru".into());
    std::fs::write(
        apps.join("kopru-discord.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Discord\nComment=Discord (Köprü üzerinden)\n\
             Exec=\"{exe}\" --open-discord\nIcon={icon}\nTerminal=false\n\
             Categories=Network;InstantMessaging;\nStartupWMClass=discord\n"
        ),
    )?;
    Ok(())
}
