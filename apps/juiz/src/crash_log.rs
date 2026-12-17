//! Keeps the message and backtrace of every panic in a log file, so a crash can be read after the app is gone.

use std::backtrace::Backtrace;
use std::io::Write as _;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};

use juiz_store::{create_private_directory, open_private_for_append};

/// Where crash logs go: `~/Library/Logs/Juiz` on macOS, a `logs` folder in the data directory elsewhere.
pub fn log_directory() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Logs/Juiz"))
    } else {
        Some(juiz_store::application_support_directory().join("logs"))
    }
}

/// Appends each panic to `panic-<local time>.log` in [`log_directory`], then runs the default hook, which prints it.
/// Appending keeps a panic that aborts while unwinding, which follows its cause within the same second.
pub fn install() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(directory) = log_directory()
            && let Err(error) = write(&directory, info)
        {
            eprintln!("juiz: could not write the crash log to {}: {error}", directory.display());
        }
        default(info);
    }));
}

fn write(directory: &Path, info: &PanicHookInfo) -> std::io::Result<()> {
    create_private_directory(directory)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let path = directory.join(format!("panic-{stamp}.log"));
    let mut file = open_private_for_append(&path)?;
    let thread = std::thread::current();
    writeln!(file, "thread '{}' {info}", thread.name().unwrap_or("<unnamed>"))?;
    writeln!(file, "version {}", env!("CARGO_PKG_VERSION"))?;
    writeln!(file, "{}", Backtrace::force_capture())?;
    eprintln!("juiz: crash log written to {}", path.display());
    Ok(())
}
