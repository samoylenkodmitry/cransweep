//! What macOS and Linux do in different ways: the folders where programs keep
//! things, the list of processes and open files, locks and clones. Both files
//! have the same functions.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
