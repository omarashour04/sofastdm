#![windows_subsystem = "windows"]

use sofastdm_core::{bridge, manager::*, mcp, share};
use serde::Serialize;
use std::os::windows::{ffi::OsStrExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager as _, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};

type M<'a> = State<'a, Arc<Manager>>;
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
    // Opens like a double-click, so Windows' own safety checks still apply.
    let wide = |s: &Path| s.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (verb, path) = (wide(Path::new("open")), wide(&finished(&m, id)?));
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
    if r as isize > 32 { Ok(()) } else { Err("Windows has no app to open this file.".into()) }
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
async fn send_to_phone(m: M<'_>, s: State<'_, share::Share>, id: u64) -> Result<share::Link, String> {
    let p = finished(&m, id)?;
    s.offer(p).await
}
#[tauri::command]
fn phone_progress(s: State<share::Share>, code: String) -> Option<share::Progress> {
    s.progress(&code)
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

fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Keeps the laptop awake while something is downloading. The screen may still turn off.
fn stay_awake(m: Arc<Manager>) {
    use windows_sys::Win32::System::Power::*;
    std::thread::spawn(move || {
        let mut on = false;
        loop {
            let want = m.active_count() > 0;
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

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            add, snapshot, pause, resume, remove, pause_all, resume_all, clear_done, get_settings, set_settings, pick_folder,
            open_file, show_in_folder, send_to_phone, phone_progress, delete_file, ai_setup, version
        ])
        .setup(move |app| {
            let rt = tauri::async_runtime::block_on(async { tokio::runtime::Handle::current() });
            let m = Manager::open(dir.join("downloads.json"), rt);
            stay_awake(m.clone());
            app.manage(m.clone());
            app.manage(share::Share::default());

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
            app.manage(BridgeError(error));

            WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title("sofastdm")
                .inner_size(960.0, 680.0)
                .min_inner_size(560.0, 420.0)
                .data_directory(dir.join("webview"))
                .visible(!hidden)
                .build()?;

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
            // Closing the window keeps downloads going. Quit from the tray icon.
            if let WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("could not start sofastdm");

    app.run(|app, e| {
        if let RunEvent::Exit = e {
            app.state::<Arc<Manager>>().shutdown();
        }
    });
}
