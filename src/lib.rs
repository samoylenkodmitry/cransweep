//! Cransweep: finds the disk trash that comes back on a Mac or a
//! Linux computer and deletes it when asked. Build folders, caches, old checkouts, agent worktrees, CI
//! caches, old toolchains and browser copies each have a rule; the window shows what
//! each rule found, how its size changed over the scans and what came back
//! after the last delete. It also finds programs that nobody needs any more and
//! those that use too much, and asks them to quit.

pub mod age;
mod build_folder;
pub mod checkout;
pub mod disks;
pub mod files;
pub mod fsutil;
pub mod history;
pub mod icons;
pub mod list;
pub mod model;
pub mod nuke;
mod old_builds;
pub mod patch;
pub mod programs;
pub mod repeats;
pub mod rules;
pub mod store;
pub mod system;
pub mod ui;

// The composable macro names its runtime helpers at the root of the crate.
#[allow(unused_imports)]
use cranpose::*;

pub use ui::App;

/// The window title, the application id and the size the window opens at.
pub const TITLE: &str = "Cransweep";
pub const APPLICATION_ID: &str = "dev.cranpose.cransweep";
pub const WINDOW: (u32, u32) = (1080, 860);

/// Adds the folders of rustup, Homebrew and uv to PATH. An app opened from the
/// desktop gets only the system folders, and the rules run these tools.
/// Call it first in `main`, before any thread starts.
pub fn extend_path() {
    let home = fsutil::home();
    let mut folders = vec![home.join(".cargo/bin"), home.join(".local/bin")];
    folders.extend(system::TOOL_FOLDERS.iter().map(std::path::PathBuf::from));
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
