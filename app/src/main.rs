#![windows_subsystem = "windows"]

mod toast;

use sofastdm_core::{bridge, log, manager::*, mcp, share, update};
use serde::Serialize;
use std::os::windows::{ffi::OsStrExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager as _, PhysicalPosition, PhysicalSize, RunEvent, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

type M<'a> = State<'a, Arc<Manager>>;
/// When GitHub was last asked, and the newer version found, waiting for the user to accept it.
#[derive(Default)]
struct Found(Mutex<Option<(Instant, Option<update::Update>)>>);
struct Folder(PathBuf);
/// Where the window was when it closed.
#[derive(Default)]
struct Place(Mutex<Option<Spot>>);
#[derive(Clone, Copy)]
struct Spot {
    at: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    maximized: bool,
}
/// Why the Chrome extension can't reach the app, if it can't.
struct BridgeError(Option<String>);

const EXTENSION_ID: &str = include_str!("../../extension/ID.txt");
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[derive(Serialize)]
struct Added {
    added: usize,
    errors: Vec<String>,
}

#[tauri::command]
fn add(m: M, urls: Vec<String>, start_at: Option<u64>) -> Added {
    let mut r = Added { added: 0, errors: vec![] };
    for url in urls {
        match m.add(Add { url: url.clone(), start_at, ..Default::default() }) {
            Ok(_) => r.added += 1,
            Err(e) => r.errors.push(format!("{url}: {e}")),
        }
    }
    r
}
#[tauri::command]
fn snapshot(m: M) -> Vec<View> {
    m.snapshot()
}
#[tauri::command]
fn pause(m: M, id: u64) {
    m.pause(id)
}
#[tauri::command]
fn resume(m: M, id: u64) {
    m.resume(id)
}
#[tauri::command]
fn remove(m: M, id: u64) {
    m.remove(id)
}
#[tauri::command]
fn pause_all(m: M) {
    m.pause_all()
}
#[tauri::command]
fn resume_all(m: M) {
    m.resume_all()
}
#[tauri::command]
fn clear_done(m: M) {
    m.clear_done()
}

#[derive(Serialize)]
struct AllSettings {
    settings: Settings,
    autostart: bool,
    bridge_error: Option<String>,
}

#[tauri::command]
fn get_settings(m: M, b: State<BridgeError>) -> AllSettings {
    AllSettings { settings: m.settings(), autostart: autostart(), bridge_error: b.0.clone() }
}
#[tauri::command]
fn set_settings(m: M, settings: Settings, autostart: bool) -> Result<(), String> {
    m.set_settings(settings)?;
    set_autostart(autostart).map_err(|e| format!("Could not change the Windows startup setting: {e}"))
}

#[tauri::command]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The settings most AI apps take to connect a tool like this one.
#[tauri::command]
fn ai_setup() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let v = serde_json::json!({ "mcpServers": { "sofastdm": { "command": exe, "args": ["--mcp"] } } });
    serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
}

#[tauri::command]
async fn pick_folder(current: PathBuf) -> Option<PathBuf> {
    rfd::AsyncFileDialog::new().set_directory(current).pick_folder().await.map(|f| f.path().to_path_buf())
}

fn finished(m: &Manager, id: u64) -> Result<PathBuf, String> {
    m.finished_path(id).filter(|p| p.exists()).ok_or_else(|| "The file was moved or deleted.".into())
}

#[tauri::command]
fn open_file(m: M, id: u64) -> Result<(), String> {
    open(&finished(&m, id)?, "Windows has no app to open this file.")
}

/// Opens like a double-click, so Windows' own safety checks still apply.
fn open(p: &Path, problem: &str) -> Result<(), String> {
    let wide = |s: &Path| s.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (verb, path) = (wide(Path::new("open")), wide(p));
    let r = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if r as isize > 32 { Ok(()) } else { Err(problem.into()) }
}
#[tauri::command]
fn show_in_folder(m: M, id: u64) -> Result<(), String> {
    let p = finished(&m, id)?;
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", p.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Moves a finished file to the Recycle Bin and takes it off the list.
#[tauri::command]
async fn delete_file(m: M<'_>, id: u64) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::*;
    // Already gone: only the list entry is left to remove.
    if let Some(p) = m.finished_path(id).filter(|p| p.exists()) {
        // The list of files ends with an empty name, hence two zeros.
        let from: Vec<u16> = p.as_os_str().encode_wide().chain([0, 0]).collect();
        let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
        op.wFunc = FO_DELETE as _;
        op.pFrom = from.as_ptr();
        // Windows still warns if this drive has no Recycle Bin.
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING) as _;
        let r = unsafe { SHFileOperationW(&mut op) };
        if r != 0 || op.fAnyOperationsAborted != 0 || p.exists() {
            return Err(format!("{} could not be deleted. It may be open in another program.", p.file_name().unwrap_or_default().to_string_lossy()));
        }
    }
    m.remove(id);
    Ok(())
}

#[tauri::command]
async fn send_to_phone(m: M<'_>, s: State<'_, Arc<share::Share>>, id: u64) -> Result<share::Link, String> {
    let p = finished(&m, id)?;
    s.offer(p).await
}
#[tauri::command]
fn phone_progress(s: State<Arc<share::Share>>, code: String) -> Option<share::Progress> {
    s.progress(&code)
}

#[tauri::command]
async fn pick_torrent(m: M<'_>) -> Result<Option<u64>, String> {
    match rfd::AsyncFileDialog::new().add_filter("Torrent files", &["torrent"]).pick_file().await {
        Some(f) => m.add_torrent_file(f.path()).map(Some),
        None => Ok(None),
    }
}

#[tauri::command]
fn stop_sending(s: State<Arc<share::Share>>, code: String) {
    s.stop(&code)
}

/// Answers when there is something new to show, so an idle window costs nothing.
#[tauri::command]
async fn changed(m: M<'_>, seen: u64) -> Result<u64, String> {
    Ok(m.wait_change(seen).await)
}

#[tauri::command]
fn log_text() -> String {
    log::tail(500)
}
#[tauri::command]
fn open_logs() -> Result<(), String> {
    open(log::dir().ok_or("There is no log yet.")?, "Windows could not open the folder.")
}

/// The newer version's number, if there is one.
#[tauri::command]
async fn check_update(m: M<'_>, f: State<'_, Found>) -> Result<Option<String>, String> {
    if !m.settings().check_updates {
        return Ok(None);
    }
    // The page asks each time the window opens. GitHub is asked once a day.
    if let Some((at, u)) = &*f.0.lock().unwrap() {
        if at.elapsed() < Duration::from_secs(23 * 3600) {
            return Ok(u.as_ref().map(|u| u.version.clone()));
        }
    }
    let feed = std::env::var("SOFASTDM_UPDATES").unwrap_or_else(|_| update::FEED.into());
    match update::check(m.client(), &feed, env!("CARGO_PKG_VERSION")).await {
        Ok(u) => {
            let v = u.as_ref().map(|u| u.version.clone());
            if let Some(v) = &v {
                log::line(format!("version {v} is available"));
            }
            *f.0.lock().unwrap() = Some((Instant::now(), u));
            Ok(v)
        }
        Err(e) => {
            log::line(format!("could not check for updates: {e}"));
            Ok(None)
        }
    }
}
/// Fetches the new setup and opens it. The setup closes this copy itself, saving running downloads.
#[tauri::command]
async fn install_update(m: M<'_>, f: State<'_, Found>, d: State<'_, Folder>) -> Result<(), String> {
    let u = f.0.lock().unwrap().clone().and_then(|(_, u)| u).ok_or("There is no update to install.")?;
    let p = update::fetch(m.client(), &u, &d.0.join("update")).await?;
    log::line(format!("opening the setup for version {}", u.version));
    open(&p, "The setup could not be opened.")
}

fn autostart() -> bool {
    windows_registry::CURRENT_USER.open(RUN_KEY).and_then(|k| k.get_string("sofastdm")).is_ok()
}
fn set_autostart(on: bool) -> Result<(), Box<dyn std::error::Error>> {
    if on == autostart() {
        return Ok(());
    }
    let k = windows_registry::CURRENT_USER.create(RUN_KEY)?;
    if on {
        k.set_string("sofastdm", format!("\"{}\" --hidden", std::env::current_exe()?.display()))?;
    } else {
        k.remove_value("sofastdm")?;
    }
    Ok(())
}

/// The app was first called fast-dm. Brings its list and startup setting along.
fn adopt_old_name(base: &Path, dir: &Path) {
    let _ = adopt_list(&base.join("fast-dm").join("downloads.json"), &dir.join("downloads.json"));
    if let Ok(k) = windows_registry::CURRENT_USER.options().read().write().open(RUN_KEY) {
        if k.get_string("fast-dm").is_ok() && set_autostart(true).is_ok() {
            let _ = k.remove_value("fast-dm");
        }
    }
}

/// Opens the window, or brings it to the front.
fn show(app: &AppHandle) {
    bring(app, true)
}
/// Brings the window on top without taking the keyboard from what the user is typing in.
fn peek(app: &AppHandle) {
    bring(app, false)
}
/// There is no window while the app only sits by the clock: the page takes about 120 MB.
fn bring(app: &AppHandle, focus: bool) {
    static ONE: Mutex<()> = Mutex::new(());
    let app = app.clone();
    // Building a window from an event on the main thread would never return.
    std::thread::spawn(move || {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = app.get_webview_window("main") {
            return raise(&w, focus);
        }
        if let Err(e) = open_window(&app, focus) {
            log::line(format!("the window could not open: {e}"));
        }
    });
}
fn raise(w: &WebviewWindow, focus: bool) {
    if w.is_minimized().unwrap_or(false) {
        let _ = w.unminimize();
    }
    if !w.is_visible().unwrap_or(false) {
        let _ = w.show();
    }
    if focus {
        let _ = w.set_focus();
    } else {
        let _ = w.set_always_on_top(true);
        let _ = w.set_always_on_top(false);
    }
}
fn open_window(app: &AppHandle, focus: bool) -> tauri::Result<()> {
    let w = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .title("sofastdm")
        .inner_size(960.0, 680.0)
        .min_inner_size(560.0, 420.0)
        .data_directory(app.state::<Folder>().0.join("webview"))
        .focused(focus)
        // Shown once the page is there, so it doesn't flash white
        .visible(false)
        .on_page_load(move |w, e| {
            if e.event() == PageLoadEvent::Finished {
                raise(&w, focus);
            }
        })
        .build()?;
    let spot = *app.state::<Place>().0.lock().unwrap();
    if let Some(s) = spot {
        w.set_size(s.size)?;
        // The screen it was on may have been unplugged
        let on_screen = |m: &tauri::Monitor| {
            let (p, z) = (m.position(), m.size());
            (p.x - 20..p.x + z.width as i32 - 100).contains(&s.at.x) && (p.y - 20..p.y + z.height as i32 - 100).contains(&s.at.y)
        };
        if w.available_monitors()?.iter().any(on_screen) {
            w.set_position(s.at)?;
        }
        if s.maximized {
            w.maximize()?;
        }
    }
    Ok(())
}

fn announce(app: &AppHandle, m: &Manager, e: Event) {
    let s = m.settings();
    if s.popup && matches!(e, Event::Started { .. }) {
        peek(app);
    }
    if s.notify {
        let (title, text, sound) = match e {
            Event::Started { name } => ("Download started", name, false),
            Event::Done { name } => ("Download finished", name, true),
            Event::Failed { name, why } => ("Download failed", format!("{name}: {why}"), true),
        };
        let app = app.clone();
        // Windows can take a moment, and the download shouldn't wait for it.
        std::thread::spawn(move || toast::show(title, &text, sound, move || show(&app)));
    }
}

/// Keeps the laptop awake while something is downloading or going to a phone. The screen may still turn off.
fn stay_awake(m: Arc<Manager>, share: Arc<share::Share>) {
    use windows_sys::Win32::System::Power::*;
    std::thread::spawn(move || {
        let mut on = false;
        loop {
            let want = m.active_count() > 0 || share.sending();
            if want != on {
                unsafe { SetThreadExecutionState(if want { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS }) };
                on = want;
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    });
}

/// `--quit`: closes the running copy and waits until it has saved everything. For the setup program.
fn quit_running(port: u16) {
    if !tauri::async_runtime::block_on(bridge::ask_running(port, "quit")) {
        return;
    }
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            // The port closes just before the program does.
            std::thread::sleep(std::time::Duration::from_millis(500));
            return;
        }
    }
}

fn main() {
    let hidden = std::env::args().any(|a| a == "--hidden");
    // SOFASTDM_PORT and SOFASTDM_DATA let tests run beside the real app, without touching its list.
    let port = std::env::var("SOFASTDM_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(bridge::PORT);
    if std::env::args().any(|a| a == "--quit") {
        return quit_running(port);
    }
    if std::env::args().any(|a| a == "--mcp") {
        let rt = tauri::async_runtime::block_on(async { tokio::runtime::Handle::current() });
        return mcp::serve(port, &rt, || {
            use std::process::Stdio;
            if let Ok(exe) = std::env::current_exe() {
                // Kept apart from this process's streams, which carry the AI app's messages.
                let _ = std::process::Command::new(exe).arg("--hidden").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            }
        });
    }
    // A magnet link or .torrent file that Windows asked this app to open.
    let what = std::env::args().skip(1).find(|a| !a.starts_with("--"));
    if let Some(w) = &what {
        if tauri::async_runtime::block_on(bridge::ask_to_open(port, w)) {
            return;
        }
    }
    let listener = tauri::async_runtime::block_on(tokio::net::TcpListener::bind(("127.0.0.1", port)));
    if listener.is_err() && tauri::async_runtime::block_on(bridge::ask_running(port, "show")) {
        return; // Already running: that copy is now in front.
    }
    let dir = std::env::var_os("SOFASTDM_DATA").map(PathBuf::from).unwrap_or_else(|| {
        let base = dirs::data_local_dir().expect("no local app data folder");
        let dir = base.join("sofastdm");
        adopt_old_name(&base, &dir);
        dir
    });

    log::start(dir.join("logs"));
    log::line(format!("sofastdm {} opened", env!("CARGO_PKG_VERSION")));

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            add, snapshot, pause, resume, remove, pause_all, resume_all, clear_done, get_settings, set_settings, pick_folder,
            open_file, show_in_folder, send_to_phone, phone_progress, delete_file, ai_setup, version, stop_sending, pick_torrent, changed, log_text, open_logs, check_update, install_update
        ])
        .setup(move |app| {
            let rt = tauri::async_runtime::block_on(async { tokio::runtime::Handle::current() });
            let m = Manager::open(dir.join("downloads.json"), rt);
            let sharing = Arc::new(share::Share::default());
            stay_awake(m.clone(), sharing.clone());
            app.manage(m.clone());
            app.manage(sharing);
            app.manage(Found::default());
            app.manage(Place::default());
            app.manage(Folder(dir.clone()));
            toast::register(&dir);
            let (h, weak) = (app.handle().clone(), Arc::downgrade(&m));
            m.listen(move |e| {
                if let Some(m) = weak.upgrade() {
                    announce(&h, &m, e);
                }
            });

            if let Some(Err(e)) = what.map(|w| bridge::open_link(&m, &w)) {
                log::line(e);
            }
            let error = match listener {
                Ok(l) => {
                    let (h, q) = (app.handle().clone(), app.handle().clone());
                    tauri::async_runtime::spawn(async move {
                        bridge::serve(l, m, EXTENSION_ID.trim(), Arc::new(move || show(&h)), Arc::new(move || q.exit(0))).await
                    });
                    None
                }
                Err(e) => Some(format!("Port {port} is in use by another program: {e}")),
            };
            if let Some(e) = &error {
                log::line(e);
            }
            app.manage(BridgeError(error));

            if !hidden {
                show(app.handle());
            }

            let open = MenuItem::with_id(app, "open", "Open sofastdm", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            TrayIconBuilder::new()
                .icon(app.default_window_icon().expect("icon").clone())
                .tooltip("sofastdm")
                .menu(&Menu::with_items(app, &[&open, &quit])?)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "open" => show(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|t, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show(t.app_handle())
                    }
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|w, e| {
            if let WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = e {
                for p in paths.iter().filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("torrent"))) {
                    if let Err(e) = w.state::<Arc<Manager>>().add_torrent_file(p) {
                        log::line(e);
                    }
                }
            }
            // Closing the window keeps downloads going. Quit from the tray icon.
            if let WindowEvent::CloseRequested { .. } = e {
                if let (Ok(at), Ok(size), Ok(maximized), Ok(false)) = (w.outer_position(), w.inner_size(), w.is_maximized(), w.is_minimized()) {
                    let place = w.state::<Place>();
                    let mut p = place.0.lock().unwrap();
                    // Maximized, those are the screen's. Keep the ones from before.
                    *p = Some(match *p {
                        Some(old) if maximized => Spot { maximized, ..old },
                        _ if maximized => return,
                        _ => Spot { at, size, maximized },
                    });
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("could not start sofastdm");

    app.run(|app, e| match e {
        // The last window closed, which isn't quitting. Quitting has a code.
        RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        RunEvent::Exit => {
            app.state::<Arc<Manager>>().shutdown();
            log::line("closed");
        }
        _ => {}
    });
}
