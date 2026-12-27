//! The mounted disks. The kernel lists them from its own memory and asks no
//! disk and no server. A network share that does not answer can't hold up
//! this list, and a scan never touches such a share.

use std::path::Path;

use crate::fsutil;

// The parsers of the Linux files have tests on each system.
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;

/// Whether Time Machine keeps its backups on the disk at `root`.
pub fn holds_backups(root: &Path) -> bool {
    let (folders, files) = fsutil::entries(root);
    files
        .iter()
        .any(|file| fsutil::name(file) == "backup_manifest.plist")
        || folders.iter().any(|folder| {
            let name = fsutil::name(folder);
            name == "Backups.backupdb" || name.ends_with(".backupbundle")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_disk_is_known_by_its_entries() {
        let root = std::env::temp_dir().join(format!("cransweep-backups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("2026-11-20-132046.previous")).unwrap();
        assert!(!holds_backups(&root));
        std::fs::write(root.join("backup_manifest.plist"), b"x").unwrap();
        assert!(holds_backups(&root));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
