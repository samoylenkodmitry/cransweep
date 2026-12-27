//! The mounted disks. The kernel lists them from its own memory and asks no
//! disk and no server. A network share that does not answer can't hold up
//! this list, and a scan never touches such a share.

use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::fsutil::{self, output};

/// One line of the mount table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub path: PathBuf,
    /// The device, such as `/dev/disk6s1`, or the address of a server.
    pub source: String,
    /// The type of the file system.
    pub kind: String,
    pub local: bool,
    pub writable: bool,
    /// Finder shows it.
    pub visible: bool,
}

// The file systems of disks, also as the drivers of other makers name them.
// A share or a cloud folder that a FUSE program mounts can call itself local,
// so the type and the device decide too.
const DISK_KINDS: [&str; 9] = [
    "apfs",
    "hfs",
    "exfat",
    "msdos",
    "ntfs",
    "lifs",
    "ufsd_NTFS",
    "ufsd_ExFAT",
    "tuxera_ntfs",
];

impl Mount {
    /// Whether it is a disk that the person attached: a USB disk, a card or
    /// another volume that Finder shows. The system disk is none.
    pub fn attached(&self) -> bool {
        self.local
            && self.writable
            && self.visible
            && self.path != Path::new("/")
            && self.source.starts_with("/dev/disk")
            && DISK_KINDS.contains(&self.kind.as_str())
    }
}

/// The mount table.
pub fn mounts() -> Vec<Mount> {
    // SAFETY: without a buffer the call only counts the mounts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    // Room for disks that come in between the two calls.
    let mut table: Vec<libc::statfs> = Vec::with_capacity(count + 8);
    let bytes = table.capacity() * size_of::<libc::statfs>();
    // SAFETY: the buffer has room for `bytes` bytes. `MNT_NOWAIT` makes the
    // kernel answer from memory.
    let filled = unsafe {
        libc::getfsstat(
            table.as_mut_ptr(),
            i32::try_from(bytes).unwrap_or(0),
            libc::MNT_NOWAIT,
        )
    };
    let filled = usize::try_from(filled).unwrap_or(0).min(table.capacity());
    // SAFETY: the call filled this many entries.
    unsafe { table.set_len(filled) };
    table.iter().map(read).collect()
}

fn read(entry: &libc::statfs) -> Mount {
    // SAFETY: the kernel ends each of these texts with a zero.
    let text = |start: *const libc::c_char| unsafe { CStr::from_ptr(start) }.to_bytes();
    let has = |flag: i32| entry.f_flags & flag as u32 != 0;
    Mount {
        path: PathBuf::from(OsStr::from_bytes(text(entry.f_mntonname.as_ptr()))),
        source: String::from_utf8_lossy(text(entry.f_mntfromname.as_ptr())).into_owned(),
        kind: String::from_utf8_lossy(text(entry.f_fstypename.as_ptr())).into_owned(),
        local: has(libc::MNT_LOCAL),
        writable: !has(libc::MNT_RDONLY),
        visible: !has(libc::MNT_DONTBROWSE),
    }
}

/// The attached disks. A disk image is none: its file can be on a share.
pub fn attached() -> Vec<Mount> {
    mounts()
        .into_iter()
        .filter(|mount| mount.attached() && !is_image(&mount.source))
        .collect()
}

// Without an answer nothing is known about the disk, so it stays out.
fn is_image(device: &str) -> bool {
    output("diskutil", &["info", device]).is_none_or(|text| protocol(&text) == Some("Disk Image"))
}

fn protocol(info: &str) -> Option<&str> {
    info.lines()
        .find_map(|line| line.trim().strip_prefix("Protocol:"))
        .map(str::trim)
}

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

    // A line as `mount` prints it.
    fn mount(line: &str) -> Mount {
        let (source, rest) = line.split_once(" on ").unwrap();
        let (path, flags) = rest.rsplit_once(" (").unwrap();
        let flags: Vec<&str> = flags.trim_end_matches(')').split(", ").collect();
        Mount {
            path: PathBuf::from(path),
            source: source.to_owned(),
            kind: flags[0].to_owned(),
            local: flags.contains(&"local"),
            writable: !flags.contains(&"read-only"),
            visible: !flags.contains(&"nobrowse"),
        }
    }

    #[test]
    fn only_disks_count_and_no_share_does() {
        for line in [
            "/dev/disk6s1 on /Volumes/DevSSD (apfs, local, nodev, nosuid, journaled)",
            "/dev/disk7s1 on /Volumes/My files (apfs, local, nodev, nosuid, journaled)",
            "/dev/disk4s1 on /Volumes/STICK (exfat, local, nodev, nosuid, noowners)",
            "/dev/disk4s1 on /Volumes/CARD (msdos, local, nodev, nosuid, noowners, fskit)",
        ] {
            assert!(mount(line).attached(), "{line}");
        }
        for line in [
            "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)",
            "/dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse)",
            "/dev/disk3s3 on /Volumes/Recovery (apfs, local, journaled, nobrowse)",
            "/dev/disk5s0s2 on /Volumes/CD (hfs, local, nodev, nosuid, read-only, noowners)",
            "http://100.64.0.1:8080/ on /Volumes/100.64.0.1 (webdav, nodev, noexec, nosuid)",
            "http://127.0.0.1:53682/ on /Users/Shared/Vault (webdav, nodev, nobrowse)",
            "//me@nas._smb._tcp.local/share on /Volumes/share (smbfs, nodev, nosuid)",
            "nas:/export on /Volumes/export (nfs, nodev, nosuid)",
            "remote: on /Volumes/cloud (macfuse, local, nodev, nosuid, synchronous)",
            "/dev/macfuse0 on /Volumes/ssh (macfuse, local, nodev, nosuid)",
        ] {
            assert!(!mount(line).attached(), "{line}");
        }
    }

    #[test]
    fn the_table_of_this_mac_has_the_system_disk() {
        let mounts = mounts();
        let root = mounts
            .iter()
            .find(|mount| mount.path == Path::new("/"))
            .unwrap();
        assert!(root.local && !root.attached(), "{root:?}");
        assert!(mounts.iter().all(|mount| !mount.kind.is_empty()));
    }

    #[test]
    fn diskutil_names_the_protocol() {
        let usb = "   Device Node:  /dev/disk6s1\n   Protocol:                  USB\n";
        assert_eq!(protocol(usb), Some("USB"));
        assert_eq!(protocol("   Protocol:  Disk Image\n"), Some("Disk Image"));
        assert_eq!(protocol(""), None);
    }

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
