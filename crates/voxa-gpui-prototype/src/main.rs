#[cfg(any(test, target_os = "macos", target_os = "windows"))]
mod host;
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
mod process;
mod startup;
// Opt-in lifecycle host. The legacy dictation app remains the default.
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod a11y;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod bridge;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod controls;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod demo;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod desktop;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod feedback;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod history;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod home;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod insights;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod models;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod navigation;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod output;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod overlay;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod preferences;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod preview;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod recording;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod shortcuts;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod system;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod theme;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod windows;
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--prototype-child")) {
        // Exit on EOF if the host disappears without a normal quit.
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        return std::process::ExitCode::SUCCESS;
    }
    desktop::run()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() -> std::process::ExitCode {
    eprintln!("The GPUI lifecycle prototype currently requires macOS or Windows.");
    std::process::ExitCode::FAILURE
}
