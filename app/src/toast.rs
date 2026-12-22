//! Windows notifications.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri_winrt_notification::{IconCrop, Sound, Toast};

const ID: &str = "sofastdm";
static ICON: OnceLock<PathBuf> = OnceLock::new();

/// Tells Windows the name and icon to show on the app's notifications. A test copy, with its own data folder,
/// leaves that alone: it is shared with the real app.
pub fn register(dir: &Path) {
    let icon = dir.join("notification.png");
    let _ = std::fs::write(&icon, include_bytes!("../icons/icon.png"));
    let _ = ICON.set(icon.clone());
    if std::env::var_os("SOFASTDM_DATA").is_some() {
        return;
    }
    if let Ok(k) = windows_registry::CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{ID}")) {
        let _ = k.set_string("DisplayName", ID);
        let _ = k.set_string("IconUri", icon.display().to_string());
    }
}

/// Shows a notification. Clicking it runs `click`.
pub fn show(title: &str, text: &str, sound: bool, click: impl Fn() + Send + 'static) {
    let mut t = Toast::new(ID).title(title).text1(text).sound(sound.then_some(Sound::Default)).on_activated(move |_| {
        click();
        Ok(())
    });
    // Also in the notification itself, since Windows can hold on to an old icon for the app.
    if let Some(icon) = ICON.get().filter(|i| i.exists()) {
        t = t.icon(icon, IconCrop::Square, "");
    }
    if let Err(e) = t.show() {
        sofastdm_core::log::line(format!("a notification could not be shown: {e}"));
    }
}
