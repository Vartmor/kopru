//! Discord kurulu değilse resmi kurulum dosyasını köprü üzerinden indirip kurar.
//! (discord.com engelli olduğu için tarayıcıdan indirmek mümkün olmayabilir.)
//!
//! Windows: DiscordSetup.exe indirilir ve çalıştırılır (kullanıcı klasörüne kurar).
//! Linux: root gerektirmeyen tar.gz sürümü ~/.local/share/kopru altına açılır;
//! asıl uygulamayı Discord'un başlatıcısı ilk açılışta (köprü üzerinden) indirir.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tokio::io::AsyncWriteExt;

#[cfg(windows)]
const URL: &str =
    "https://discord.com/api/downloads/distributions/app/installers/latest?channel=stable&platform=win&arch=x64";
#[cfg(not(windows))]
const URL: &str = "https://discord.com/api/download?platform=linux&format=tar.gz";

#[derive(Clone, Serialize)]
pub struct InstallState {
    /// "idle" | "downloading" | "installing" | "done" | "failed"
    pub phase: &'static str,
    pub downloaded: u64,
    /// 0 = bilinmiyor
    pub total: u64,
    pub error: Option<String>,
}

pub struct InstallProgress(Mutex<InstallState>);

impl Default for InstallProgress {
    fn default() -> Self {
        Self(Mutex::new(InstallState { phase: "idle", downloaded: 0, total: 0, error: None }))
    }
}

impl InstallProgress {
    pub fn get(&self) -> InstallState {
        self.0.lock().unwrap().clone()
    }

    pub fn busy(&self) -> bool {
        matches!(self.0.lock().unwrap().phase, "downloading" | "installing")
    }

    fn set(&self, f: impl FnOnce(&mut InstallState)) {
        f(&mut self.0.lock().unwrap());
    }
}

/// Linux'ta tar.gz sürümünün açıldığı klasör.
pub fn linux_install_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("kopru"))
}

/// Linux'ta Köprü'nün kurduğu Discord başlatıcısı.
pub fn linux_launcher() -> Option<PathBuf> {
    Some(linux_install_dir()?.join("Discord").join("discord"))
}

/// Discord'u indirip kurar. Bittiğinde `crate::discord::find()` kurulumu bulmalı.
pub async fn install(port: u16, progress: &InstallProgress) -> Result<()> {
    progress.set(|s| *s = InstallState { phase: "downloading", downloaded: 0, total: 0, error: None });
    let r = install_inner(port, progress).await;
    progress.set(|s| match &r {
        Ok(()) => s.phase = "done",
        Err(e) => {
            s.phase = "failed";
            s.error = Some(format!("{e:#}"));
        }
    });
    r
}

async fn install_inner(port: u16, progress: &InstallProgress) -> Result<()> {
    let dir = std::env::temp_dir().join("kopru-install");
    tokio::fs::create_dir_all(&dir).await?;
    let file = dir.join(if cfg!(windows) { "DiscordSetup.exe" } else { "Discord.tar.gz" });
    download(port, &file, progress).await.context("Discord indirilemedi")?;

    progress.set(|s| s.phase = "installing");
    let f = file.clone();
    tokio::task::spawn_blocking(move || install_file(&f, port)).await??;
    let _ = tokio::fs::remove_file(&file).await;

    if crate::discord::find().is_none() {
        bail!("kurulum bitti ama Discord bulunamadı");
    }
    Ok(())
}

async fn download(port: u16, dest: &Path, progress: &InstallProgress) -> Result<()> {
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(crate::tls_config())
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))?)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .build()?;
    let mut resp = client.get(URL).send().await?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    progress.set(|s| s.total = total);

    let part = dest.with_extension("part");
    let mut out = tokio::fs::File::create(&part).await?;
    let mut done = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        out.write_all(&chunk).await?;
        done += chunk.len() as u64;
        progress.set(|s| s.downloaded = done);
    }
    out.flush().await?;
    drop(out);
    if total > 0 && done != total {
        bail!("indirme yarım kaldı ({done}/{total} bayt)");
    }
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

#[cfg(windows)]
fn install_file(setup: &Path, port: u16) -> Result<()> {
    // Squirrel kurulumu kullanıcı klasörüne kurar, yönetici izni istemez.
    // Bitince Discord'u (köprüsüz) kendisi açar; uygulama onu köprüyle yeniden başlatır.
    let mut command = std::process::Command::new(setup);
    crate::discord::configure_proxy_env(&mut command, port);
    let status = command.status().context("kurulum başlatılamadı")?;
    if !status.success() {
        bail!("Discord kurulumu başarısız oldu ({status})");
    }
    Ok(())
}

#[cfg(not(windows))]
fn install_file(tarball: &Path, _port: u16) -> Result<()> {
    let dir = linux_install_dir().context("kurulum klasörü bulunamadı")?;
    std::fs::create_dir_all(&dir)?;
    let old = dir.join("Discord");
    if old.exists() {
        std::fs::remove_dir_all(&old)?;
    }
    let status = std::process::Command::new("tar")
        .arg("xzf")
        .arg(tarball)
        .arg("-C")
        .arg(&dir)
        .status()
        .context("tar çalıştırılamadı")?;
    if !status.success() {
        bail!("arşiv açılamadı ({status})");
    }
    Ok(())
}
