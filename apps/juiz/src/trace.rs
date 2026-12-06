//! Timing for finding slow steps at launch and in operations such as connecting, opening a table or running SQL:
//! with `JUIZ_TRACE=1` set, each step prints the time since launch to standard error.

use std::sync::OnceLock;
use std::time::Instant;

use gpui_kit::{AnyWindowHandle, App, Window};

static START: OnceLock<Instant> = OnceLock::new();
static ENABLED: OnceLock<bool> = OnceLock::new();

fn enabled() -> bool {
    *ENABLED.get_or_init(|| std::env::var_os("JUIZ_TRACE").is_some())
}

/// Starts the clock the steps are measured from.
pub fn start() {
    START.get_or_init(Instant::now);
}

/// Prints `step` with the milliseconds since [`start`].
pub fn mark(step: &str) {
    if !enabled() {
        return;
    }
    let elapsed = START.get().map_or(0., |start| start.elapsed().as_secs_f64() * 1_000.);
    eprintln!("juiz-trace {elapsed:>8.1} ms  {step}");
}

/// Prints `step` once `window` has drawn its next frame, the one that shows what changed before this call.
/// `<step>: frame started` comes first, when GPUI starts that frame; `step` follows once the frame is laid out,
/// painted and handed to the screen.
pub fn mark_next_frame(window: AnyWindowHandle, step: &'static str, cx: &mut App) {
    if !enabled() {
        return;
    }
    if window.update(cx, |_, window, _| watch_next_frame(window, step)).is_err() {
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| watch_next_frame(window, step));
        });
    }
}

/// Marks the start of `window`'s next frame, and `step` on the main thread's next turn, which comes after the frame.
fn watch_next_frame(window: &mut Window, step: &'static str) {
    window.on_next_frame(move |_, cx| {
        mark(&format!("{step}: frame started"));
        cx.foreground_executor().spawn(async move { mark(step) }).detach();
    });
}
