use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::i18n::trf;
use crate::settings::Settings;

/// Notifies that work in a workspace finished, when it took long enough and the workspace is not on screen.
/// Notifications name the connection and give counts and durations only; they never include SQL or values,
/// because they appear in the notification center and on the lock screen.
pub fn finished(workspace_id: u64, title: String, details: Vec<String>, started_at: Instant, cx: &App) {
    let settings = Settings::get(cx);
    if !settings.notifies_on_completion {
        return;
    }
    let elapsed = started_at.elapsed();
    if elapsed < Duration::from_secs(u64::from(settings.notify_after_seconds)) {
        return;
    }
    if crate::shell::is_workspace_on_screen(workspace_id, cx) {
        return;
    }
    let body = details.into_iter().chain(std::iter::once(duration_text(elapsed))).collect::<Vec<_>>().join(" · ");
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        let _ = notify_rust::set_application("local.juiz.app");
        let mut notification = notify_rust::Notification::new();
        notification.summary(&title).body(&body).sound_name("default");
        if let Err(error) = notification.show() {
            eprintln!("Could not show a notification: {error}");
        }
    });
}

/// A duration such as "42 s" or "1 min 5 s".
pub fn duration_text(elapsed: Duration) -> String {
    let total = elapsed.as_secs_f64().round() as u64;
    let (hours, minutes, seconds) = (total / 3_600, total / 60 % 60, total % 60);
    if hours > 0 {
        trf("%lld h %lld min %lld s", &[&hours, &minutes, &seconds]).to_string()
    } else if minutes > 0 {
        trf("%lld min %lld s", &[&minutes, &seconds]).to_string()
    } else {
        trf("%lld s", &[&seconds]).to_string()
    }
}

/// The Dock badge for work running this long, such as 1:05 or 1:02:03.
pub fn badge_text(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds >= 3_600 { format!("{}:{:02}:{:02}", seconds / 3_600, seconds / 60 % 60, seconds % 60) } else { format!("{}:{:02}", seconds / 60, seconds % 60) }
}

/// Shows how long the oldest running query or transfer has been running on the Dock icon, once a second.
/// A tick that comes much later than a second means the computer slept, so the connections are checked.
pub fn start(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut shown: Option<String> = None;
        let mut last_tick = std::time::SystemTime::now();
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let now = std::time::SystemTime::now();
            if now.duration_since(last_tick).is_ok_and(|gap| gap > Duration::from_secs(30)) {
                cx.update(crate::shell::did_wake);
            }
            last_tick = now;
            let label = cx.update(|cx| crate::shell::running_since(cx)).map(|since| since.elapsed()).filter(|elapsed| *elapsed >= Duration::from_secs(1)).map(badge_text);
            if label != shown {
                set_badge(label.as_deref());
                shown = label;
            }
        }
    })
    .detach();
}

#[cfg(target_os = "macos")]
fn set_badge(label: Option<&str>) {
    let Some(marker) = objc2::MainThreadMarker::new() else {
        return;
    };
    let tile = objc2_app_kit::NSApplication::sharedApplication(marker).dockTile();
    let text = label.map(objc2_foundation::NSString::from_str);
    tile.setBadgeLabel(text.as_deref());
}

#[cfg(not(target_os = "macos"))]
fn set_badge(_: Option<&str>) {}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{badge_text, duration_text};

    #[test]
    fn formats_badges_and_durations() {
        assert_eq!(badge_text(Duration::from_secs(65)), "1:05");
        assert_eq!(badge_text(Duration::from_secs(3_723)), "1:02:03");
        assert_eq!(duration_text(Duration::from_secs(42)), "42 s");
        assert_eq!(duration_text(Duration::from_secs(65)), "1 min 5 s");
    }
}
