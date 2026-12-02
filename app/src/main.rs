// Windows'ta sürüm derlemesinde konsol penceresi açılmasın.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod settings;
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
}

impl Shared {
    fn log(&self, level: &'static str, msg: impl Into<String>) {
        self.proxy.stats.log(level, msg);
    }
}

#[derive(Serialize)]
struct Status {
    version: &'static str,
    port: u16,
    active: u64,
    total: u64,
    failed: u64,
    last_ok: u64,
    doh: &'static str,
    discord: DiscordState,
    settings: Settings,
    start_with_system: bool,
    install: InstallState,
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
        port: s.proxy.port,
        active: st.active.load(Relaxed),
        total: st.total.load(Relaxed),
        failed: st.failed.load(Relaxed),
        last_ok: st.last_ok.load(Relaxed),
        doh: s.proxy.doh.provider_name(),
        discord: s.discord.lock().unwrap().clone(),
        settings: s.settings.lock().unwrap().clone(),
        start_with_system: autostart::is_enabled(),
        install: s.install.get(),
        log: st.recent_log(60),
    }
}

fn launch_discord(s: &Shared) -> Result<(), String> {
    let inst = discord::find().ok_or("Discord kurulu değil. Paneldeki “Discord'u indir ve kur” düğmesini kullan.")?;
    discord::launch(&inst, s.proxy.port).map_err(|e| format!("{e:#}"))?;
    s.log("info", format!("{} köprüyle başlatıldı", inst.kind));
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
fn recover_stale_discord(s: &Shared) {
    use std::sync::atomic::Ordering::Relaxed;
    std::thread::sleep(STALE_WAIT);
    let auto_fix = s.settings.lock().unwrap().auto_fix;
    let st = refresh_discord_state(s);
    if auto_fix && st.running && st.proxied && s.proxy.stats.total.load(Relaxed) == 0 {
        s.log("warn", "Discord önceki köprüye takılı kalmış; yeniden başlatılıyor");
        if let Err(e) = restart_discord_blocking(s) {
            s.log("error", e);
        }
    }
}

fn refresh_discord_state(s: &Shared) -> DiscordState {
    let st = discord::state(s.proxy.port);
    *s.discord.lock().unwrap() = st.clone();
    st
}

#[tauri::command]
async fn open_discord(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let s = app.state::<Shared>();
        launch_discord(&s)?;
        refresh_discord_state(&s);
        Ok(())
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn restart_discord(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let s = app.state::<Shared>();
        let r = restart_discord_blocking(&s);
        refresh_discord_state(&s);
        r
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn close_discord(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let s = app.state::<Shared>();
        let r = discord::close().map_err(|e| format!("{e:#}"));
        if matches!(r, Ok(n) if n > 0) {
            s.log("info", "Discord kapatıldı");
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
    if s.install.busy() {
        return Err("Kurulum zaten sürüyor".into());
    }
    s.log("info", "Discord köprü üzerinden indiriliyor");
    if let Err(e) = install::install(s.proxy.port, &s.install).await {
        let msg = format!("Discord kurulamadı: {e:#}");
        s.log("error", msg.clone());
        return Err(msg);
    }
    s.log("info", "Discord kuruldu");
    #[cfg(not(windows))]
    if let Err(e) = shortcut::write_discord_entry() {
        s.log("warn", format!("Menü kısayolu eklenemedi: {e:#}"));
    }
    // Windows kurulumu Discord'u köprüsüz açar; köprüyle yeniden başlatılır.
    let a = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let s = a.state::<Shared>();
        let r = restart_discord_blocking(&s);
        refresh_discord_state(&s);
        r
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn run_test(app: AppHandle) -> Result<TestReport, String> {
    let proxy = app.state::<Shared>().proxy.clone();
    let r = self_test(&proxy).await;
    let s = app.state::<Shared>();
    match (&r.error, r.https_ok) {
        (_, true) => s.log("info", format!("Test başarılı: Discord API {} ms", r.https_ms)),
        (Some(e), false) => s.log("error", format!("Test başarısız: {e}")),
        (None, false) => s.log("error", "Test başarısız"),
    }
    for provider in &r.providers {
        s.log(
            if provider.ok { "info" } else { "warn" },
            format!("DNS {} · {} ms · {}", provider.name, provider.ms, provider.detail),
        );
    }
    Ok(r)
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
    tauri::async_runtime::spawn_blocking(move || {
        let s = app.state::<Shared>();
        if s.settings.lock().unwrap().close_discord_on_exit {
            let _ = discord::close();
        }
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
        // Kurulum sürerken Windows kurulumu Discord'u köprüsüz açar; karışma.
        let auto_fix = s.settings.lock().unwrap().auto_fix && !s.install.busy();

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
                    let a = app.clone();
                    let r = tauri::async_runtime::spawn_blocking(move || {
                        restart_discord_blocking(&a.state::<Shared>())
                    })
                    .await;
                    if let Ok(Err(e)) = r {
                        s.log("error", e);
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
                "open" => {
                    tauri::async_runtime::spawn_blocking(move || {
                        let s = app.state::<Shared>();
                        if let Err(e) = launch_discord(&s) {
                            s.log("error", e);
                        }
                    });
                }
                "restart" => {
                    tauri::async_runtime::spawn_blocking(move || {
                        let s = app.state::<Shared>();
                        if let Err(e) = restart_discord_blocking(&s) {
                            s.log("error", e);
                        }
                    });
                }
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
                let app = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let s = app.state::<Shared>();
                    if let Err(e) = launch_discord(&s) {
                        s.log("error", e);
                        show_main(&app);
                    }
                });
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
            app.manage(Shared {
                proxy,
                settings: Mutex::new(settings),
                settings_path,
                discord: Mutex::new(DiscordState { installed: None, running: false, proxied: false }),
                install: InstallProgress::default(),
            });

            build_tray(app)?;
            if !tray_mode {
                show_main(app.handle());
            }

            let handle = app.handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                let s = handle.state::<Shared>();
                let st = refresh_discord_state(&s);
                if st.installed.is_none() {
                    // Kurulum düğmesini görsün
                    s.log("info", "Discord kurulu değil");
                    show_main(&handle);
                } else if (launch_on_start || open_flag) && !st.running {
                    if let Err(e) = launch_discord(&s) {
                        s.log("error", e);
                    }
                } else if st.running && st.proxied {
                    if open_flag {
                        let _ = launch_discord(&s); // pencereyi öne getirir
                    }
                    recover_stale_discord(&s);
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
