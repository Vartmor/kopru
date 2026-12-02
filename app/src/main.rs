// Windows'ta sürüm derlemesinde konsol penceresi açılmasın.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod settings;
#[cfg(windows)]
mod updater;
#[cfg(not(windows))]
mod shortcut;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kopru_core::discord::{self, DiscordState};
use kopru_core::install::{self, InstallProgress, InstallState};
use kopru_core::proxy::{LogLine, Proxy, DEFAULT_PORT};
use kopru_core::{init_crypto, self_test, TestReport};
use serde::Serialize;
use settings::Settings;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WindowEvent};

/// Köprüsüz açılan Discord'un düzeltilmeden önce ne kadar beklendiği.
const AUTO_FIX_GRACE: Duration = Duration::from_secs(4);
/// Döngüye girmemek için: bu süre içinde art arda en fazla bu kadar başarısız
/// otomatik düzeltme (Discord köprüyle açılınca sayaç sıfırlanır).
const AUTO_FIX_WINDOW: Duration = Duration::from_secs(600);
const AUTO_FIX_MAX: usize = 2;
/// Açılışta, eski köprüye takılı Discord'dan bağlantı beklenen süre.
const STALE_WAIT: Duration = Duration::from_secs(20);

struct Shared {
    proxy: Arc<Proxy>,
    settings: Mutex<Settings>,
    settings_path: PathBuf,
    discord: Mutex<DiscordState>,
    install: InstallProgress,
    action: tokio::sync::Mutex<()>,
    test: tokio::sync::Mutex<()>,
    report: Mutex<Option<TestReport>>,
    #[cfg(windows)]
    updater: updater::Updater,
}

impl Shared {
    fn log(&self, level: &'static str, msg: impl Into<String>) {
        self.proxy.stats.log(level, msg);
    }
}

#[derive(Serialize)]
struct Status {
    version: &'static str,
    windows: bool,
    port: u16,
    total: u64,
    failed: u64,
    doh: &'static str,
    discord: DiscordState,
    settings: Settings,
    start_with_system: bool,
    install: InstallState,
    working: bool,
    checking: bool,
    report: Option<TestReport>,
    log: Vec<LogLine>,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
fn get_status(s: State<'_, Shared>) -> Status {
    use std::sync::atomic::Ordering::Relaxed;
    let st = &s.proxy.stats;
    Status {
        version: env!("CARGO_PKG_VERSION"),
        windows: cfg!(windows),
        port: s.proxy.port,
        total: st.total.load(Relaxed),
        failed: st.failed.load(Relaxed),
        doh: s.proxy.doh.provider_name(),
        discord: s.discord.lock().unwrap().clone(),
        settings: s.settings.lock().unwrap().clone(),
        start_with_system: autostart::is_enabled(),
        install: s.install.get(),
        working: s.action.try_lock().is_err(),
        checking: s.test.try_lock().is_err(),
        report: s.report.lock().unwrap().clone(),
        log: st.recent_log(160),
    }
}

fn launch_discord(s: &Shared) -> Result<(), String> {
    let inst = discord::find().ok_or("Discord kurulu değil. Paneldeki “Discord'u indir ve kur” düğmesini kullan.")?;
    #[cfg(windows)]
    {
        s.updater.activate(inst.update_profile()).map_err(|e| format!("{e:#}"))?;
        s.log("info", "Discord güncellemeleri bu oturumda Köprü üzerinden aktarılacak");
    }
    if let Err(error) = discord::launch(&inst, s.proxy.port, s.proxy.stats.clone()) {
        #[cfg(windows)]
        if let Err(restore) = s.updater.restore(inst.update_profile()) {
            s.log("warn", format!("{restore:#}"));
        }
        return Err(format!("{error:#}"));
    }
    s.log("info", format!("{} başlatma isteği köprü üzerinden gönderildi", inst.kind));
    Ok(())
}

/// Kapat + köprüyle aç. Uzun sürebilir: async komutlardan spawn_blocking ile çağrılır.
fn restart_discord_blocking(s: &Shared) -> Result<(), String> {
    match discord::close() {
        Ok(n) if n > 0 => {
            s.log("info", "Discord kapatıldı");
            std::thread::sleep(Duration::from_millis(1200));
        }
        Ok(_) => {}
        Err(e) => return Err(format!("{e:#}")),
    }
    launch_discord(s)
}

/// Köprü açıldığında Discord zaten bu köprünün adresiyle çalışıyorsa önceki
/// köprü kapanmış/çökmüş demektir. Chromium ulaşamadığı proxy'yi birkaç
/// dakika "kötü" sayıp denemeyi bıraktığı için Discord takılı kalabilir:
/// kısa süre içinde hiç bağlantı gelmezse yeniden başlatılır.
async fn recover_stale_discord(app: AppHandle) {
    use std::sync::atomic::Ordering::Relaxed;
    tokio::time::sleep(STALE_WAIT).await;
    let s = app.state::<Shared>();
    let auto_fix = s.settings.lock().unwrap().auto_fix;
    let st = s.discord.lock().unwrap().clone();
    if auto_fix && st.running && st.proxied && s.proxy.stats.total.load(Relaxed) == 0 {
        s.log("warn", "Discord önceki köprüde kalmış olabilir");
        launch_from_background(app.clone(), true).await;
    }
}

fn refresh_discord_state(s: &Shared) -> DiscordState {
    let st = discord::state(s.proxy.port);
    *s.discord.lock().unwrap() = st.clone();
    st
}

async fn require_connection(s: &Shared) -> Result<(), String> {
    let report = check_connection(s).await?;
    if report.ok() {
        return Ok(());
    }
    Err(report.error.unwrap_or_else(|| "Bağlantı testi başarısız".into()))
}

async fn start_after_check(app: &AppHandle, restart: bool) -> Result<(), String> {
    require_connection(&app.state::<Shared>()).await?;
    start_blocking(app.clone(), restart).await
}

async fn start_blocking(app: AppHandle, restart: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let s = app.state::<Shared>();
        let result = if restart { restart_discord_blocking(&s) } else { launch_discord(&s) };
        refresh_discord_state(&s);
        result
    })
    .await
    .map_err(err)?
}

async fn launch_checked(app: &AppHandle, restart: bool) -> Result<(), String> {
    let s = app.state::<Shared>();
    let _action = s.action.try_lock().map_err(|_| "Discord işlemi sürüyor")?;
    start_after_check(app, restart).await
}

async fn launch_from_background(app: AppHandle, restart: bool) {
    if let Err(error) = launch_checked(&app, restart).await {
        app.state::<Shared>().log("warn", format!("Discord açılmadı: {error}"));
        show_main(&app);
    }
}

fn launch_from_tray(app: AppHandle, restart: bool) {
    tauri::async_runtime::spawn(launch_from_background(app, restart));
}

#[tauri::command]
async fn open_discord(app: AppHandle) -> Result<(), String> {
    launch_checked(&app, false).await
}

#[tauri::command]
async fn restart_discord(app: AppHandle) -> Result<(), String> {
    launch_checked(&app, true).await
}

#[tauri::command]
async fn close_discord(app: AppHandle) -> Result<(), String> {
    let s = app.state::<Shared>();
    let _action = s.action.try_lock().map_err(|_| "Discord işlemi sürüyor")?;
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let s = handle.state::<Shared>();
        let r = discord::close().map_err(|e| format!("{e:#}"));
        if matches!(r, Ok(n) if n > 0) {
            s.log("info", "Discord kapatıldı");
        }
        #[cfg(windows)]
        if r.is_ok() {
            s.updater.restore_all(&s.proxy);
        }
        refresh_discord_state(&s);
        r.map(|_| ())
    })
    .await
    .map_err(err)?
}

/// Discord'u köprü üzerinden indirip kurar, sonra köprüyle açar.
#[tauri::command]
async fn install_discord(app: AppHandle) -> Result<(), String> {
    let s = app.state::<Shared>();
    let _action = s.action.try_lock().map_err(|_| "Discord işlemi sürüyor")?;
    require_connection(&s).await?;
    #[cfg(windows)]
    s.updater.activate("discord").map_err(|e| format!("{e:#}"))?;
    s.log("info", "Discord köprü üzerinden indiriliyor");
    if let Err(e) = install::install(s.proxy.port, &s.install).await {
        #[cfg(windows)]
        s.updater.restore_all(&s.proxy);
        let msg = format!("Discord kurulamadı: {e:#}");
        s.log("error", msg.clone());
        return Err(msg);
    }
    s.log("info", "Discord kuruldu");
    #[cfg(not(windows))]
    if let Err(e) = shortcut::write_discord_entry() {
        s.log("warn", format!("Menü kısayolu eklenemedi: {e:#}"));
    }
    start_after_check(&app, true).await
}

#[tauri::command]
async fn run_test(app: AppHandle) -> Result<TestReport, String> {
    check_connection(&app.state::<Shared>()).await
}

async fn check_connection(s: &Shared) -> Result<TestReport, String> {
    let _test = s.test.lock().await;
    let report = match self_test(&s.proxy).await {
        Ok(report) => report,
        Err(error) => {
            *s.report.lock().unwrap() = None;
            s.log("error", format!("Bağlantı testi başlatılamadı: {error:#}"));
            return Err(format!("Bağlantı testi başlatılamadı: {error:#}"));
        }
    };
    if report.ok() {
        let updates = report.updates.as_ref().map_or(String::new(), |c| format!(" · güncelleme {} ms", c.ms));
        s.log("info", format!("Test başarılı: Discord API {} ms{updates}", report.gateway.ms));
    } else if let Some(error) = &report.error {
        for line in error.lines() {
            s.log("error", line);
        }
    }
    for provider in &report.providers {
        s.log(
            if provider.ok { "info" } else { "warn" },
            format!("DNS {} · {} ms · {}", provider.name, provider.ms, provider.detail),
        );
    }
    *s.report.lock().unwrap() = Some(report.clone());
    Ok(report)
}

#[tauri::command]
fn set_setting(s: State<'_, Shared>, key: String, value: bool) -> Result<(), String> {
    if key == "start_with_system" {
        return autostart::set(value).map_err(|e| format!("{e:#}"));
    }
    let mut cfg = s.settings.lock().unwrap();
    if !cfg.set(&key, value) {
        return Err(format!("bilinmeyen ayar: {key}"));
    }
    cfg.save(&s.settings_path).map_err(err)
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    quit(app);
}

fn quit(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let s = app.state::<Shared>();
        let _action = s.action.lock().await;
        let handle = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let s = handle.state::<Shared>();
            if s.settings.lock().unwrap().close_discord_on_exit {
                let _ = discord::close();
            }
            #[cfg(windows)]
            s.updater.restore_all(&s.proxy);
        }).await;
        app.exit(0);
    });
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Discord'un durumunu takip eder; ayar açıksa köprüsüz açılmış Discord'u
/// köprüyle yeniden başlatır (sınırlı sayıda, döngüye girmeden).
async fn watch_discord(app: AppHandle) {
    let mut unproxied_since: Option<Instant> = None;
    let mut fixes: VecDeque<Instant> = VecDeque::new();
    let mut gave_up = false;
    loop {
        let a = app.clone();
        let st = tauri::async_runtime::spawn_blocking(move || refresh_discord_state(&a.state::<Shared>()))
            .await;
        let Ok(st) = st else { continue };
        let s = app.state::<Shared>();
        let auto_fix = s.settings.lock().unwrap().auto_fix && s.action.try_lock().is_ok();

        if st.running && st.proxied {
            // Köprüyle açıldı: önceki düzeltmeler başarılı sayılır.
            fixes.clear();
            gave_up = false;
        }
        if st.running && !st.proxied && auto_fix {
            let since = *unproxied_since.get_or_insert_with(Instant::now);
            fixes.retain(|t| t.elapsed() < AUTO_FIX_WINDOW);
            if since.elapsed() >= AUTO_FIX_GRACE {
                if fixes.len() < AUTO_FIX_MAX {
                    fixes.push_back(Instant::now());
                    s.log("warn", "Discord köprüsüz açılmış; köprüyle yeniden başlatılıyor");
                    if let Err(error) = launch_checked(&app, true).await {
                        s.log("warn", format!("Otomatik yeniden başlatma yapılmadı: {error}"));
                    }
                    unproxied_since = None;
                } else if !gave_up {
                    gave_up = true;
                    s.log(
                        "error",
                        "Discord köprüyle açılmıyor gibi görünüyor; otomatik düzeltme bir süre durduruldu",
                    );
                }
            }
        } else {
            unproxied_since = None;
            if fixes.is_empty() {
                gave_up = false;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Paneli göster", true, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Discord'u aç", true, None::<&str>)?;
    let restart = MenuItem::with_id(app, "restart", "Discord'u yeniden başlat", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&show, &open, &restart, &sep, &quit_item])?;

    TrayIconBuilder::with_id("main")
        .icon(app.default_window_icon().cloned().expect("uygulama simgesi yok"))
        .tooltip("Köprü")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let app = app.clone();
            match event.id.as_ref() {
                "show" => show_main(&app),
                "open" => launch_from_tray(app, false),
                "restart" => launch_from_tray(app, true),
                "quit" => quit(app),
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

fn main() {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        // Bazı ekran kartı sürücülerinde WebKitGTK boş pencere çiziyor.
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    init_crypto();
    let args: Vec<String> = std::env::args().collect();
    // --open-discord: menüdeki "Discord" kısayolu; paneli açmadan Discord'u köprüyle açar.
    let open_flag = args.iter().any(|a| a == "--open-discord");
    let tray_mode = open_flag || args.iter().any(|a| a == "--tray");

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if argv.iter().any(|a| a == "--open-discord") {
                launch_from_tray(app.clone(), false);
            } else {
                show_main(app);
            }
        }))
        .invoke_handler(tauri::generate_handler![
            get_status,
            open_discord,
            restart_discord,
            close_discord,
            run_test,
            install_discord,
            set_setting,
            quit_app
        ])
        .setup(move |app| {
            let config_dir = app.path().app_config_dir()?;
            let settings_path = Settings::path(&config_dir);
            let settings = Settings::load(&settings_path);
            let launch_on_start = settings.launch_on_start;

            let proxy = tauri::async_runtime::block_on(Proxy::start(DEFAULT_PORT))
                .map_err(|e| format!("köprü başlatılamadı: {e:#}"))?;
            #[cfg(windows)]
            let updater = tauri::async_runtime::block_on(updater::Updater::start(&proxy, &config_dir))?;
            #[cfg(windows)]
            let restored = updater.restore_all(&proxy);
            #[cfg(not(windows))]
            let restored = false;
            let auto_fix = settings.auto_fix;
            app.manage(Shared {
                proxy,
                settings: Mutex::new(settings),
                settings_path,
                discord: Mutex::new(DiscordState { installed: None, running: false, proxied: false }),
                install: InstallProgress::default(),
                action: Default::default(),
                test: Default::default(),
                report: Default::default(),
                #[cfg(windows)]
                updater,
            });

            build_tray(app)?;
            if !tray_mode {
                show_main(app.handle());
            }

            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let probe = handle.clone();
                let result = tauri::async_runtime::spawn_blocking(move || {
                    refresh_discord_state(&probe.state::<Shared>())
                }).await;
                let Ok(st) = result else { return };
                if st.installed.is_none() {
                    handle.state::<Shared>().log("info", "Discord kurulu değil");
                    show_main(&handle);
                } else if restored && st.running && st.proxied && auto_fix {
                    launch_from_background(handle, true).await;
                } else if open_flag || (launch_on_start && !st.running) {
                    launch_from_background(handle, st.running && !st.proxied).await;
                } else if st.running && st.proxied {
                    recover_stale_discord(handle).await;
                }
            });
            tauri::async_runtime::spawn(watch_discord(app.handle().clone()));
            Ok(())
        })
        .on_window_event(|window, event| {
            // Kapat düğmesi uygulamayı kapatmaz, tepsiye gizler.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("Köprü başlatılamadı");
}
