//! The mount table of Linux.

use std::path::{Path, PathBuf};

/// One line of the mount table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub path: PathBuf,
    /// The folder of the file system that `path` shows: `/`, or another one for
    /// a bind mount.
    pub root: PathBuf,
    /// The number of the device, such as `8:1`. It tells the file system.
    pub device: String,
    /// The device file, such as `/dev/sda1`, or the name of a server.
    pub source: String,
    /// The type of the file system.
    pub kind: String,
    pub writable: bool,
    /// Reads do not move the access dates.
    pub noatime: bool,
}

// The file systems of disks. `fuseblk` is NTFS by the driver ntfs-3g. A share
// or a cloud folder has another type, such as `fuse.rclone`, `cifs` or `nfs4`.
const DISK_KINDS: [&str; 17] = [
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "bcachefs", "jfs", "reiserfs", "vfat", "msdos",
    "exfat", "ntfs", "ntfs3", "fuseblk", "hfs", "hfsplus",
];
// Where desktops and people mount the disks that they attach.
const SHOWN: [&str; 3] = ["/media", "/run/media", "/mnt"];
// The type of a folder where the system mounts a disk when somebody reads it.
const AUTOMOUNT: &str = "autofs";

/// The lines of a `mountinfo` file, in the order of the kernel.
pub fn parse(mountinfo: &str) -> Vec<Mount> {
    mountinfo.lines().filter_map(line).collect()
}

// 36 35 98:0 /root /mnt/disk rw,noatime master:1 - ext4 /dev/sda1 rw,errors=x
fn line(line: &str) -> Option<Mount> {
    let (mount, system) = line.split_once(" - ")?;
    let mount: Vec<&str> = mount.split(' ').collect();
    let [_, _, device, root, path, options, ..] = mount[..] else {
        return None;
    };
    let mut system = system.split(' ');
    let (kind, source) = (system.next()?, system.next()?);
    let more = system.next().unwrap_or_default();
    let has = |options: &str, wanted: &str| options.split(',').any(|option| option == wanted);
    Some(Mount {
        path: unescaped(path).into(),
        root: unescaped(root).into(),
        device: device.to_owned(),
        source: unescaped(source),
        kind: kind.to_owned(),
        writable: !has(options, "ro") && !has(more, "ro"),
        noatime: has(options, "noatime"),
    })
}

// The kernel writes a space, a tab, a line end and a backslash as \040 and so on.
fn unescaped(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut plain = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = bytes
            .get(at + 1..at + 4)
            .filter(|_| bytes[at] == b'\\')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        plain.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 4 } else { 1 };
    }
    String::from_utf8_lossy(&plain).into_owned()
}

fn shown(path: &Path) -> bool {
    SHOWN
        .iter()
        .any(|folder| path.starts_with(folder) && path != Path::new(folder))
}

// The mount that shows `path`. A later one hides an earlier one.
fn mount_of<'a>(path: &Path, table: &'a [Mount]) -> Option<&'a Mount> {
    table
        .iter()
        .filter(|mount| path.starts_with(&mount.path))
        .max_by_key(|mount| mount.path.components().count())
}

/// The attached disks in `table`: whole file systems on a disk of this computer
/// in one of the folders for such disks. The disks of the system and of `home`
/// are none, whatever other folder shows them. A disk with several folders
/// counts once. `real` tells whether a device file is a disk of this computer.
pub fn choose(table: &[Mount], home: &Path, real: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let own: Vec<&str> = [Path::new("/"), home]
        .iter()
        .filter_map(|path| Some(mount_of(path, table)?.device.as_str()))
        .collect();
    let mut seen = Vec::new();
    let mut found = Vec::new();
    for mount in table {
        // A Btrfs disk can show one of its subvolumes.
        let whole = mount.root == Path::new("/") || mount.kind == "btrfs";
        if shown(&mount.path)
            && whole
            && mount.writable
            && DISK_KINDS.contains(&mount.kind.as_str())
            && !own.contains(&mount.device.as_str())
            && !seen.contains(&mount.device)
            && mount_of(&mount.path, table) == Some(mount)
            && real(&mount.source)
        {
            seen.push(mount.device.clone());
            found.push(mount.path.clone());
        }
    }
    found
}

/// The disks that `fstab` names and whose folder in `table` waits for the first
/// read, with their device files.
pub fn asleep(table: &[Mount], fstab: &str) -> Vec<(PathBuf, PathBuf)> {
    fstab
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let source = device_file(fields.next()?)?;
            let path = PathBuf::from(unescaped(fields.next()?));
            let waits = mount_of(&path, table)
                .is_some_and(|mount| mount.path == path && mount.kind == AUTOMOUNT);
            (shown(&path) && waits).then_some((path, source))
        })
        .collect()
}

// The device file of the first field in a line of `fstab`. A server has none.
fn device_file(source: &str) -> Option<PathBuf> {
    if source.starts_with("/dev/") {
        return Some(source.into());
    }
    let (kind, value) = source.split_once('=')?;
    let folder = match kind {
        "UUID" => "by-uuid",
        "PARTUUID" => "by-partuuid",
        "LABEL" => "by-label",
        "PARTLABEL" => "by-partlabel",
        _ => return None,
    };
    let value = value.trim_matches('"');
    (!value.is_empty() && !value.contains('/'))
        .then(|| Path::new("/dev/disk").join(folder).join(value))
}

/// The paths in the table `ours` for what the table `theirs` calls `path`. A bind
/// mount and a container give one file several paths.
pub fn other_names(path: &Path, theirs: &[Mount], ours: &[Mount]) -> Vec<PathBuf> {
    let Some(mount) = mount_of(path, theirs) else {
        return Vec::new();
    };
    let Ok(below) = path.strip_prefix(&mount.path) else {
        return Vec::new();
    };
    let inside = joined(&mount.root, below);
    ours.iter()
        .filter(|ours| ours.device == mount.device)
        .filter_map(|ours| Some(joined(&ours.path, inside.strip_prefix(&ours.root).ok()?)))
        .collect()
}

// `join` with an empty path would add a slash.
fn joined(folder: &Path, below: &Path) -> PathBuf {
    if below.as_os_str().is_empty() {
        folder.to_path_buf()
    } else {
        folder.join(below)
    }
}

#[cfg(target_os = "linux")]
pub use live::*;

#[cfg(target_os = "linux")]
mod live {
    use std::collections::HashSet;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::{Mount, asleep, choose, parse};
    use crate::fsutil::home;

    // A disk that is off needs some seconds to start.
    const WAKES_IN: Duration = Duration::from_secs(60);

    /// The mount table of this process.
    pub fn table() -> Vec<Mount> {
        table_of("/proc/self/mountinfo")
    }

    /// The mount table in the file `mountinfo` of a process.
    pub fn table_of(mountinfo: &str) -> Vec<Mount> {
        fs::read(mountinfo)
            .map(|text| parse(&String::from_utf8_lossy(&text)))
            .unwrap_or_default()
    }

    /// The folders where something is mounted.
    pub fn points() -> HashSet<PathBuf> {
        table().into_iter().map(|mount| mount.path).collect()
    }

    /// The attached disks.
    pub fn attached() -> Vec<PathBuf> {
        wake(|_| true);
        choose(&table(), &home(), &is_local)
    }

    /// The attached disk that holds `path`, or none.
    pub fn holding(path: &Path) -> Vec<PathBuf> {
        wake(|disk| path.starts_with(disk));
        let mut disks = choose(&table(), &home(), &is_local);
        disks.retain(|disk| path.starts_with(disk));
        disks
    }

    // The system can take a disk away when nobody reads it for a while, and
    // mount it again at the next read. Reads the folders of those `wanted` whose
    // device is there. A share in `fstab` has no device, so nothing waits for a
    // server.
    fn wake(wanted: impl Fn(&Path) -> bool) {
        let fstab = fs::read_to_string("/etc/fstab").unwrap_or_default();
        let waits: Vec<_> = asleep(&table(), &fstab)
            .into_iter()
            .filter(|(path, device)| {
                wanted(path)
                    && fs::canonicalize(device)
                        .is_ok_and(|device| is_local(&device.to_string_lossy()))
            })
            .map(|(path, _)| {
                let (sender, awake) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = fs::read_dir(path).map(|mut entries| entries.next().is_some());
                    let _ = sender.send(());
                });
                awake
            })
            .collect();
        for awake in waits {
            let _ = awake.recv_timeout(WAKES_IN);
        }
    }

    // Whether the device file `source` is a disk of this computer. A disk image
    // is none, as its file can be on a share. Nor is a disk of a server.
    fn is_local(source: &str) -> bool {
        if !source.starts_with("/dev/") {
            return false;
        }
        let Ok(meta) = fs::metadata(source) else {
            return false;
        };
        let device = meta.rdev();
        let (major, minor) = (libc::major(device), libc::minor(device));
        on_this_computer(Path::new(&format!("/sys/dev/block/{major}:{minor}")))
    }

    // `block` is the folder of the device in /sys. An encrypted disk and a RAID
    // are virtual and name the disks below them.
    fn on_this_computer(block: &Path) -> bool {
        let Ok(place) = block.canonicalize() else {
            return false;
        };
        let text = place.to_string_lossy();
        if text.contains("/nvme-subsystem/") {
            return entries_of(place.parent().unwrap_or(&place))
                .iter()
                .any(|controller| {
                    fs::read_to_string(controller.join("transport"))
                        .is_ok_and(|transport| transport.trim() == "pcie")
                });
        }
        if text.contains("/virtual/") {
            let below = entries_of(&place.join("slaves"));
            return !below.is_empty() && below.iter().all(|disk| on_this_computer(disk));
        }
        // A disk that a server lends over iSCSI.
        !text.contains("/session")
    }

    fn entries_of(folder: &Path) -> Vec<PathBuf> {
        fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::fsutil::name;

        #[test]
        fn the_table_of_this_computer_has_the_system() {
            let table = table();
            let root = table.iter().find(|mount| mount.path == Path::new("/"));
            assert!(root.is_some(), "{table:?}");
            assert!(points().contains(Path::new("/proc")));
            assert!(!attached().contains(&PathBuf::from("/")));
        }

        #[test]
        fn a_disk_image_and_memory_are_no_disks() {
            let is = |name: &str| on_this_computer(&Path::new("/sys/class/block").join(name));
            for disk in entries_of(Path::new("/sys/class/block")) {
                let disk = name(&disk);
                if disk.starts_with("loop") || disk.starts_with("zram") || disk.starts_with("nbd") {
                    assert!(!is(&disk), "{disk}");
                }
            }
            assert!(!is("no-such-disk") && !is_local("remote:") && !is_local("/dev/null"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
31 33 0:28 / /run rw,nosuid,nodev,relatime shared:12 - tmpfs run rw,mode=755
33 2 259:2 / / rw,noatime shared:1 - ext4 /dev/nvme0n1p2 rw
150 33 259:2 /home/me /srv/web rw,noatime master:1 - ext4 /dev/nvme0n1p2 rw
151 33 259:2 /srv/disk /mnt/again rw,noatime - ext4 /dev/nvme0n1p2 rw
48 33 0:39 / /boot/efi rw,relatime shared:21 - autofs systemd-1 rw,fd=71
71 48 259:1 / /boot/efi rw,relatime shared:110 - vfat /dev/nvme0n1p1 rw,utf8
112 33 0:43 / /media/huge rw,relatime shared:22 - autofs systemd-1 rw,fd=74
113 33 0:44 / /media/films rw,relatime shared:23 - autofs systemd-1 rw,fd=75
114 113 259:4 / /media/films rw,relatime shared:9 - fuseblk /dev/nvme1n1p3 rw
115 33 0:45 / /media/nas rw,relatime shared:24 - autofs systemd-1 rw,fd=76
285 33 8:2 / /srv/files rw,noatime shared:180 - ext4 /dev/sda2 rw
286 33 8:2 / /media/data rw,noatime shared:180 - ext4 /dev/sda2 rw
287 33 8:3 / /run/media/me/My\\040stick rw,relatime - exfat /dev/sdb1 rw
288 33 8:4 / /media/card rw,relatime - vfat /dev/sdc1 ro
289 33 7:1 / /mnt/image rw,relatime - ext4 /dev/loop1 rw
290 33 8:5 /films /mnt/part rw,relatime - ext4 /dev/sdd1 rw
291 33 0:69 / /mnt/cloud rw,relatime - fuse.rclone remote: rw,user_id=1000
292 33 0:70 / /mnt/export rw,relatime - nfs4 nas:/export rw
293 33 0:71 / /mnt/share rw,relatime - cifs //nas/share rw
294 33 0:72 / /home/me/vault rw,relatime - fuse.rclone vault: rw
295 33 8:6 / /mnt/hidden rw,relatime - ext4 /dev/sde1 rw
296 295 0:73 / /mnt/hidden rw,relatime - fuse.sshfs me@host: rw
297 33 0:74 /@ /mnt/tree rw,relatime - btrfs /dev/sdf1 rw,subvol=/@
";

    fn chosen(home: &str) -> Vec<PathBuf> {
        choose(&parse(TABLE), Path::new(home), &|source| {
            !source.starts_with("/dev/loop")
        })
    }

    #[test]
    fn only_disks_count_and_no_share_does() {
        assert_eq!(
            chosen("/home/me"),
            [
                "/media/films",
                "/media/data",
                "/run/media/me/My stick",
                "/mnt/tree"
            ]
            .map(PathBuf::from)
        );
        // The disk of the home folder has rules of its own.
        assert!(!chosen("/media/data/me").contains(&PathBuf::from("/media/data")));
    }

    #[test]
    fn a_line_tells_its_options() {
        let table = parse(TABLE);
        let at = |path: &str| table.iter().rfind(|m| m.path == Path::new(path)).unwrap();
        assert!(at("/").noatime && at("/").writable);
        assert!(!at("/media/films").noatime);
        assert!(!at("/media/card").writable);
        assert_eq!(at("/srv/web").root, Path::new("/home/me"));
        assert_eq!(parse("nonsense\n1 2 3 - x\n"), []);
        assert_eq!(unescaped("a\\134b\\011c\\04"), "a\\b\tc\\04");
    }

    #[test]
    fn a_disk_that_sleeps_is_known_from_fstab() {
        let fstab = "\
# UUID=0 /media/huge ext4 defaults 0 0
UUID=1b-2c  /media/huge  ext4  noauto,x-systemd.automount 0 2
PARTUUID=77 /media/films ntfs-3g x-systemd.automount 0 0
nas:/export /media/nas nfs x-systemd.automount 0 0
//nas/share /media/nas cifs x-systemd.automount 0 0
UUID=9 /boot/efi vfat x-systemd.automount 0 0
/swapfile none swap defaults 0 0
";
        assert_eq!(
            asleep(&parse(TABLE), fstab),
            [(
                PathBuf::from("/media/huge"),
                PathBuf::from("/dev/disk/by-uuid/1b-2c")
            )]
        );
        assert_eq!(device_file("/dev/sda1"), Some("/dev/sda1".into()));
        assert_eq!(
            device_file("LABEL=\"Films\""),
            Some("/dev/disk/by-label/Films".into())
        );
        assert_eq!(device_file("UUID=../../x"), None);
    }

    #[test]
    fn a_container_and_a_bind_mount_give_other_names() {
        let ours = parse(TABLE);
        let names = |path: &str, theirs: &[Mount]| {
            other_names(Path::new(path), theirs, &ours)
                .into_iter()
                .map(|name| name.display().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names("/srv/web/app/target", &ours),
            ["/home/me/app/target", "/srv/web/app/target"]
        );
        assert_eq!(
            names("/media/data/film.mkv", &ours),
            ["/srv/files/film.mkv", "/media/data/film.mkv"]
        );
        let container = parse(
            "1 0 0:99 / / rw - overlay overlay rw\n\
             2 1 8:2 /films /data rw - ext4 /dev/sda2 rw\n\
             3 1 259:2 /home/me/app /app rw - ext4 /dev/nvme0n1p2 rw\n",
        );
        assert_eq!(
            names("/data/a.mkv", &container),
            ["/srv/files/films/a.mkv", "/media/data/films/a.mkv"]
        );
        assert_eq!(names("/app", &container), ["/home/me/app", "/srv/web/app"]);
        assert!(names("/etc/passwd", &container).is_empty());
    }
}
