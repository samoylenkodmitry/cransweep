//! Cransweep: finds the disk trash that comes back on this Mac and deletes
//! it when asked. Build folders, caches, agent worktrees, CI caches, old
//! toolchains and browser copies each have a rule; the window shows what
//! each rule found, how its size changed over the scans and what came back
//! after the last delete.

pub mod fsutil;
pub mod history;
pub mod icons;
pub mod list;
pub mod model;
pub mod nuke;
pub mod rules;
pub mod store;
pub mod ui;

// The composable macro names its runtime helpers at the root of the crate.
#[allow(unused_imports)]
use cranpose::*;

pub use ui::App;

/// The window title, the application id and the size the window opens at.
pub const TITLE: &str = "Cransweep";
pub const APPLICATION_ID: &str = "dev.cranpose.cransweep";
pub const WINDOW: (u32, u32) = (1080, 860);

/// Turns off Cranpose's pipeline disk cache. In the headless robot runs at
/// Cranpose f5a7b54 on macOS 27 its writer thread crashed in
/// `dispatch_retain` on the Metal binary archive queue a few seconds after
/// launch; the window app was not tested with the cache on. Without the
/// cache each launch compiles its pipelines again.
/// Call it first in `main`, before any thread starts.
pub fn avoid_pipeline_cache_crash() {
    // SAFETY: called at the start of `main`, while no other thread runs and
    // reads the environment.
    unsafe { std::env::set_var("CRANPOSE_PIPELINE_DISK_CACHE", "0") };
}

/// Adds the folders of rustup, Homebrew and uv to PATH. An app opened from
/// Finder gets only the system folders, and the rules run these tools.
/// Call it first in `main`, before any thread starts.
pub fn extend_path() {
    let home = fsutil::home();
    let mut folders: Vec<std::path::PathBuf> = vec![
        home.join(".cargo/bin"),
        home.join(".local/bin"),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
    ];
    if let Some(current) = std::env::var_os("PATH") {
        folders.extend(std::env::split_paths(&current));
    }
    let mut seen = std::collections::HashSet::new();
    folders.retain(|folder| seen.insert(folder.clone()));
    if let Ok(path) = std::env::join_paths(folders) {
        // SAFETY: called at the start of `main`, while no other thread runs
        // and reads the environment.
        unsafe { std::env::set_var("PATH", path) };
    }
}
