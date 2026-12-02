use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use kopru_core::proxy::Proxy;
use kopru_core::{update_profile, update_relay::UpdateRelay};

pub struct Updater {
    profile_root: PathBuf,
    journal_root: PathBuf,
    relay: Arc<UpdateRelay>,
}

impl Updater {
    pub async fn start(proxy: &Proxy, config: &Path) -> Result<Self> {
        let profile_root = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .context("Discord profil klasörü bulunamadı")?;
        Ok(Self {
            profile_root,
            journal_root: config.join("update-profiles"),
            relay: UpdateRelay::start(proxy).await?,
        })
    }

    pub fn activate(&self, profile: &str) -> Result<()> {
        let (settings, journal) = self.paths(profile);
        update_profile::activate(&settings, &journal, self.relay.repository())
            .context("Discord güncelleme adresi ayarlanamadı")
    }

    pub fn restore(&self, profile: &str) -> Result<bool> {
        let (settings, journal) = self.paths(profile);
        update_profile::restore(&settings, &journal)
            .context("Discord güncelleme adresi geri alınamadı")
    }

    pub fn restore_all(&self, proxy: &Proxy) -> bool {
        let mut recovered = false;
        for profile in ["discord", "discordptb", "discordcanary"] {
            match self.restore(profile) {
                Ok(true) => {
                    recovered = true;
                    proxy
                        .stats
                        .log("info", "Discord profilindeki güncelleme adresi geri alındı");
                }
                Ok(false) => {}
                Err(error) => proxy.stats.log("warn", format!("{error:#}")),
            }
        }
        recovered
    }

    fn paths(&self, profile: &str) -> (PathBuf, PathBuf) {
        (
            self.profile_root.join(profile).join("settings.json"),
            self.journal_root.join(format!("{profile}.json")),
        )
    }
}
