//! Discord'u bulma, köprüyle başlatma, durumunu okuma ve kapatma.
//!
//! Discord bir Electron uygulaması: `--proxy-server=socks5://...` ile
//! başlatılınca tüm web/gateway trafiği köprüden geçer. Güncelleyici bu
//! ayarı görmediği için ona `HTTPS_PROXY` ortam değişkeni verilir.
//! Ses (UDP) proxy'den geçmez; doğrudan gider, engellenmiyor.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

#[cfg(windows)]
const PROCESS_NAMES: &[&str] = &["Discord.exe", "DiscordPTB.exe", "DiscordCanary.exe"];
#[cfg(not(windows))]
const PROCESS_NAMES: &[&str] = &["Discord", "DiscordPTB", "DiscordCanary"];

#[derive(Debug, Clone)]
#[cfg_attr(windows, allow(dead_code))]
enum Launcher {
    /// Doğrudan çalıştırılabilir dosya ya da başlatıcı betik (Linux)
    Exec(PathBuf),
    /// `flatpak run <id>`
    Flatpak(&'static str),
    /// Squirrel: `Update.exe --processStart <exe>` (Windows)
    #[cfg_attr(not(windows), allow(dead_code))]
    Squirrel { update: PathBuf, exe: &'static str },
}

#[derive(Debug, Clone)]
pub struct Install {
    pub kind: String,
    launcher: Launcher,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscordState {
    /// Kurulum türü; bulunamadıysa None
    pub installed: Option<String>,
    pub running: bool,
    /// Ana süreç bu köprünün adresiyle mi başlatılmış
    pub proxied: bool,
}

pub fn proxy_arg(port: u16) -> String {
    format!("--proxy-server=socks5://127.0.0.1:{port}")
}

fn http_proxy(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// Bilgisayardaki Discord kurulumunu bulur.
pub fn find() -> Option<Install> {
    #[cfg(windows)]
    {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        for (dir, exe, kind) in [
            ("Discord", "Discord.exe", "Discord"),
            ("DiscordPTB", "DiscordPTB.exe", "Discord PTB"),
            ("DiscordCanary", "DiscordCanary.exe", "Discord Canary"),
        ] {
            let update = base.join(dir).join("Update.exe");
            if update.is_file() {
                return Some(Install { kind: kind.into(), launcher: Launcher::Squirrel { update, exe } });
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        for name in ["discord", "discord-ptb", "discord-canary"] {
            if let Some(p) = which(name) {
                let kind = if p.starts_with("/snap") { "Discord (Snap)" } else { "Discord" };
                return Some(Install { kind: kind.into(), launcher: Launcher::Exec(p) });
            }
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        for root in [PathBuf::from("/var/lib/flatpak"), home.join(".local/share/flatpak")] {
            if root.join("app/com.discordapp.Discord").is_dir() {
                return Some(Install {
                    kind: "Discord (Flatpak)".into(),
                    launcher: Launcher::Flatpak("com.discordapp.Discord"),
                });
            }
        }
        // Köprü'nün kendisinin kurduğu tar.gz sürümü
        if let Some(p) = crate::install::linux_launcher().filter(|p| is_executable(p)) {
            return Some(Install { kind: "Discord".into(), launcher: Launcher::Exec(p) });
        }
        for p in [
            PathBuf::from("/opt/discord/Discord"),
            PathBuf::from("/opt/Discord/Discord"),
            PathBuf::from("/usr/share/discord/Discord"),
            PathBuf::from("/usr/lib/discord/Discord"),
            home.join(".local/share/discord/Discord"),
            home.join("Discord/Discord"),
        ] {
            if is_executable(&p) {
                return Some(Install { kind: "Discord".into(), launcher: Launcher::Exec(p) });
            }
        }
        None
    }
}

#[cfg(not(windows))]
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| is_executable(p))
}

#[cfg(not(windows))]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

#[cfg(windows)]
#[allow(dead_code)]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// Discord'u köprüyle başlatır. Zaten açıksa Discord kendi tek-kopya
/// kilidiyle var olan pencereyi öne getirir.
pub fn launch(inst: &Install, port: u16) -> Result<()> {
    let arg = proxy_arg(port);
    let hp = http_proxy(port);
    let mut cmd = match &inst.launcher {
        Launcher::Exec(p) => {
            let mut c = Command::new(p);
            c.arg(&arg);
            c
        }
        Launcher::Flatpak(id) => {
            let mut c = Command::new("flatpak");
            c.arg("run")
                .arg(format!("--env=HTTPS_PROXY={hp}"))
                .arg(format!("--env=https_proxy={hp}"))
                .arg("--env=NO_PROXY=localhost,127.0.0.1")
                .arg(id)
                .arg(&arg);
            c
        }
        Launcher::Squirrel { update, exe } => {
            let mut c = Command::new(update);
            c.arg("--processStart").arg(exe).arg("--process-start-args").arg(&arg);
            c
        }
    };
    cmd.env("HTTPS_PROXY", &hp)
        .env("https_proxy", &hp)
        .env("NO_PROXY", "localhost,127.0.0.1")
        .env("no_proxy", "localhost,127.0.0.1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut cmd);
    cmd.spawn().with_context(|| format!("Discord başlatılamadı ({})", inst.kind))?;
    Ok(())
}

#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // Kendi süreç grubunda çalışsın: köprü kapanınca sinyal almasın.
    cmd.process_group(0);
}

#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

struct Proc {
    pid: Pid,
    main: bool,
    /// Komut satırı argümanları. Chromium argv'yi tek metin olarak yeniden
    /// yazabildiği için hepsi birleştirilip boşluktan bölünür.
    args: Vec<String>,
}

fn discord_processes(sys: &mut System) -> Vec<Proc> {
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_user(UpdateKind::OnlyIfNotSet),
    );
    let me = sysinfo::get_current_pid().ok();
    let my_uid = me.and_then(|p| sys.process(p)).and_then(|p| p.user_id()).cloned();
    sys.processes()
        .iter()
        // Linux'ta thread'ler de listeleniyor; yalnızca gerçek süreçler
        .filter(|(_, p)| p.thread_kind().is_none())
        .filter(|(_, p)| PROCESS_NAMES.iter().any(|n| p.name() == *n))
        .filter(|(_, p)| my_uid.is_none() || p.user_id() == my_uid.as_ref())
        .map(|(pid, p)| {
            let args: Vec<String> = p
                .cmd()
                .iter()
                .flat_map(|a| a.to_string_lossy().split_whitespace().map(str::to_owned).collect::<Vec<_>>())
                .collect();
            Proc { pid: *pid, main: !args.iter().any(|a| a.starts_with("--type=")), args }
        })
        .collect()
}

pub fn state(port: u16) -> DiscordState {
    let installed = find().map(|i| i.kind);
    let Ok(mut sys) = System::new() else {
        return DiscordState { installed, running: false, proxied: false };
    };
    let procs = discord_processes(&mut sys);
    let arg = proxy_arg(port);
    let proxied = procs
        .iter()
        .filter(|p| p.main)
        .any(|p| p.args.iter().any(|a| *a == arg));
    DiscordState { installed, running: !procs.is_empty(), proxied }
}

/// Discord'u kapatır (önce nazikçe, olmazsa zorla). Kapanan süreç sayısını döndürür.
pub fn close() -> Result<usize> {
    let mut sys = System::new().context("süreç listesi okunamadı")?;
    let procs = discord_processes(&mut sys);
    if procs.is_empty() {
        return Ok(0);
    }
    for p in procs.iter().filter(|p| p.main) {
        if let Some(proc_) = sys.process(p.pid) {
            // Windows'ta SIGTERM yok: kill_with None döner, aşağıda zorla kapatılır.
            let _ = proc_.kill_with(Signal::Term);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = discord_processes(&mut sys);
        if left.is_empty() {
            return Ok(procs.len());
        }
        if Instant::now() > deadline || cfg!(windows) {
            for p in &left {
                if let Some(proc_) = sys.process(p.pid) {
                    proc_.kill();
                }
            }
            std::thread::sleep(Duration::from_millis(800));
            if discord_processes(&mut sys).is_empty() {
                return Ok(procs.len());
            }
            bail!("Discord kapatılamadı");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
