//! Windows notifications.
use std::path::Path;
use tauri_winrt_notification::{Sound, Toast};

const ID: &str = "sofastdm";

/// Tells Windows the name and icon to show on the app's notifications.
pub fn register(dir: &Path) {
    let icon = dir.join("notification.png");
    let _ = std::fs::write(&icon, include_bytes!("../ui/logo.png"));
    if let Ok(k) = windows_registry::CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{ID}")) {
        let _ = k.set_string("DisplayName", ID);
        let _ = k.set_string("IconUri", icon.display().to_string());
    }
}

/// Shows a notification. Clicking it runs `click`.
pub fn show(title: &str, text: &str, sound: bool, click: impl Fn() + Send + 'static) {
    let t = Toast::new(ID).title(title).text1(text).sound(sound.then_some(Sound::Default)).on_activated(move |_| {
        click();
        Ok(())
    });
    if let Err(e) = t.show() {
        sofastdm_core::log::line(format!("a notification could not be shown: {e}"));
    }
}
