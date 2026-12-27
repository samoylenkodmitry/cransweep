//! Linux. The kernel tells the processes and their files in /proc, so no other
//! program has to be there.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::disks::{self, Mount};
use crate::fsutil::Process;

/// What the window calls this computer.
pub const COMPUTER: &str = "computer";
/// The temporary folder that all users of the computer share.
pub const SHARED_TEMP: &str = "/tmp";
// The one whose files stay after a restart.
const LASTING_TEMP: &str = "/var/tmp";
/// The folder below home for the history of Cransweep.
pub const STATE_FOLDER: &str = ".local/state/cransweep";
/// Folders with programs that the desktop does not add to PATH.
pub const TOOL_FOLDERS: &[&str] = &["/usr/local/bin"];
/// What a disk that does not answer can mean.
pub const SILENCE: &str = "does not answer";

/// The temporary folders of this user.
pub fn temp_folders() -> Vec<PathBuf> {
    vec![SHARED_TEMP.into(), LASTING_TEMP.into()]
}

/// Whether `path` is an entry of a temporary folder or below one.
pub fn in_temp(path: &Path) -> bool {
    [SHARED_TEMP, LASTING_TEMP].iter().any(|folder| {
        path.strip_prefix(folder)
            .is_ok_and(|below| below.components().next().is_some())
    })
}

/// Whether the system itself needs the entry `name` of a temporary folder: the
/// sockets and locks of X servers, which no process keeps open.
pub fn reserved_temp(name: &str) -> bool {
    (name.starts_with(".X") && name.ends_with("-lock"))
        || matches!(
            name,
            ".X11-unix" | ".ICE-unix" | ".XIM-unix" | ".font-unix" | ".Test-unix"
        )
        || name.starts_with("systemd-private-")
}

/// Whether the folder `child` of home holds the data of apps. Programs on Linux
/// keep theirs in hidden folders.
pub fn holds_app_data(child: &str) -> bool {
    child.starts_with('.') || matches!(child, "snap" | "Android")
}

/// The line about the folder `folder` that a walk could not read.
pub fn refused(folder: &str) -> String {
    format!("You have no permission to read {folder}, so its files have no row.")
}

/// The line about the disk of `path` when it notes no reads.
pub fn no_reads(disk: &str, path: &Path) -> Option<String> {
    let table = disks::table();
    let mount = table
        .iter()
        .filter(|mount| path.starts_with(&mount.path))
        .max_by_key(|mount| mount.path.components().count())?;
    mount.noatime.then(|| {
        format!(
            "Linux notes no reads on {disk}, as it has the option noatime. A file that a program \
             only reads can look old."
        )
    })
}

/// The processes of this computer. Those of the kernel are left out.
pub fn processes(_now: SystemTime) -> Vec<Process> {
    let mut names = Names::read();
    pids()
        .filter_map(|pid| {
            let folder = PathBuf::from(format!("/proc/{pid}"));
            let command = fs::read(folder.join("cmdline")).ok()?;
            let command = String::from_utf8_lossy(&command)
                .trim_end_matches('\0')
                .replace('\0', " ");
            if command.is_empty() {
                return None;
            }
            let mut names_of = |link: &str| {
                fs::read_link(folder.join(link))
                    .map(|path| names.of(pid, &path))
                    .unwrap_or_default()
            };
            let folders = names_of("cwd");
            let file = names_of("exe").into_iter().next();
            Some(Process {
                pid,
                command,
                folders,
                file,
            })
        })
        .collect()
}

fn pids() -> impl Iterator<Item = u32> {
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
}

/// The open files of all processes in the format of `lsof -F cnR`: a line with
/// `p`, then `R`, `c` and one with `n` for each file. They are the working
/// folder, the program, its libraries and what it opened. The kernel tells them
/// for the processes of this user, also for those in containers without root.
/// Each path is one of this computer, whatever a container calls it. Nothing
/// here asks the disk or the server of a file.
pub fn open_files() -> String {
    let mut names = Names::read();
    let mut text = String::new();
    for pid in pids() {
        let folder = PathBuf::from(format!("/proc/{pid}"));
        let mut files: BTreeSet<PathBuf> = ["cwd", "exe"]
            .iter()
            .filter_map(|link| fs::read_link(folder.join(link)).ok())
            .collect();
        let handles = fs::read_dir(folder.join("fd")).into_iter().flatten();
        files.extend(
            handles
                .flatten()
                .filter_map(|handle| fs::read_link(handle.path()).ok()),
        );
        if let Ok(maps) = fs::read_to_string(folder.join("maps")) {
            files.extend(maps.lines().filter_map(mapped).map(PathBuf::from));
        }
        files.retain(|file| file.is_absolute() && *file != Path::new("/"));
        if files.is_empty() {
            continue;
        }
        let program = fs::read_to_string(folder.join("comm")).unwrap_or_default();
        let parent = fs::read_to_string(folder.join("status"))
            .ok()
            .and_then(|status| {
                let line = status.lines().find_map(|line| line.strip_prefix("PPid:"))?;
                Some(line.trim().to_owned())
            })
            .unwrap_or_default();
        let _ = write!(text, "p{pid}\nR{parent}\nc{}\n", program.trim_end());
        for name in files.iter().flat_map(|file| names.of(pid, file)) {
            let _ = writeln!(text, "n{}", name.display());
        }
    }
    text
}

// The file in a line of `maps`: five fields, then the path after spaces.
fn mapped(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        rest = rest.trim_start().split_once(' ')?.1;
    }
    let path = rest.trim_start();
    path.starts_with('/').then_some(path)
}

// Turns the paths of other processes into paths of this one. A container and a
// bind mount give a file another path.
struct Names {
    ours: Vec<Mount>,
    space: Option<PathBuf>,
    others: HashMap<PathBuf, Vec<Mount>>,
}

impl Names {
    fn read() -> Self {
        Self {
            ours: disks::table(),
            space: fs::read_link("/proc/self/ns/mnt").ok(),
            others: HashMap::new(),
        }
    }

    // The paths of this process for the file that the process `pid` calls
    // `path`. A file that only a container has gives none.
    fn of(&mut self, pid: u32, path: &Path) -> Vec<PathBuf> {
        let space = fs::read_link(format!("/proc/{pid}/ns/mnt")).ok();
        if space.is_none() || space == self.space {
            let mut names = vec![path.to_path_buf()];
            names.extend(
                disks::other_names(path, &self.ours, &self.ours)
                    .into_iter()
                    .filter(|name| name != path),
            );
            return names;
        }
        let theirs = self
            .others
            .entry(space.unwrap_or_default())
            .or_insert_with(|| disks::table_of(&format!("/proc/{pid}/mountinfo")));
        disks::other_names(path, theirs, &self.ours)
    }
}

/// The bytes of a file that no other file shares. Cransweep does not ask Linux
/// for them.
pub fn private_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Whether something is mounted at the folder `path` although it has the
/// device number of the folder around it: a bind mount.
pub fn hidden_mount(path: &Path) -> bool {
    const ROOT: u64 = libc::STATX_ATTR_MOUNT_ROOT as u64;
    match attributes(path) {
        Some((known, set)) if known & ROOT != 0 => set & ROOT != 0,
        // A kernel older than 5.8 tells it only in the table.
        _ => disks::points().contains(path),
    }
}

/// Whether the file `path` has the attribute that lets nobody change it.
pub fn locked(path: &Path, _meta: &fs::Metadata) -> bool {
    const LOCKS: u64 = (libc::STATX_ATTR_IMMUTABLE | libc::STATX_ATTR_APPEND) as u64;
    attributes(path).is_some_and(|(_, set)| set & LOCKS != 0)
}

// The attributes of `path` that its file system knows, and those that it has.
fn attributes(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut answer = std::mem::MaybeUninit::<libc::statx>::zeroed();
    // SAFETY: `path` is a valid C string and `answer` has room for the
    // structure that the call fills.
    let status = unsafe {
        libc::statx(
            libc::AT_FDCWD,
            path.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT,
            0,
            answer.as_mut_ptr(),
        )
    };
    // SAFETY: the structure holds only numbers and was zeroed before the call.
    let answer = unsafe { answer.assume_init() };
    (status == 0).then_some((answer.stx_attributes_mask, answer.stx_attributes))
}

/// Only root can clear the attribute that locks a file, so it stays.
pub fn unlock(_path: &Path) {}

/// The folders of a cloud are mounts on Linux, and no walk enters one.
pub fn leave_the_cloud() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_the_map_names_its_file() {
        let line = "7f0-7f1 r-xp 00001000 103:02 42                         /usr/lib/a b.so";
        assert_eq!(mapped(line), Some("/usr/lib/a b.so"));
        assert_eq!(mapped("7ff-800 rw-p 00000000 00:00 0      [stack]"), None);
        assert_eq!(mapped("7ff-800 rw-p 00000000 00:00 0 "), None);
    }

    #[test]
    fn a_running_program_shows_its_folder_its_file_and_what_it_opened() {
        let dir = std::env::temp_dir().join(format!("cransweep-open-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("open file");
        fs::write(&file, b"x").unwrap();
        let handle = fs::File::open(&file).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&dir)
            .stdin(handle)
            .spawn()
            .unwrap();
        let seen = processes(SystemTime::now())
            .into_iter()
            .find(|process| process.pid == child.id());
        let open = open_files();
        child.kill().unwrap();
        child.wait().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let seen = seen.unwrap();
        assert_eq!(seen.command, "sleep 60");
        assert_eq!(seen.folders.first(), Some(&dir));
        assert!(seen.file.is_some());
        let part = open
            .split_once(&format!("p{}\n", child.id()))
            .map(|(_, rest)| rest.split("\np").next().unwrap())
            .unwrap();
        assert!(
            part.contains(&format!("R{}\n", std::process::id())),
            "{part}"
        );
        assert!(part.contains("csleep\n"), "{part}");
        assert!(part.contains(&format!("n{}", file.display())), "{part}");
        // A library is in the memory of the program and has no open file.
        assert!(part.contains("/libc.so"), "{part}");
    }

    #[test]
    fn the_locks_of_x_servers_stay() {
        for name in [".X0-lock", ".X11-unix", ".ICE-unix", "systemd-private-1-a"] {
            assert!(reserved_temp(name), "{name}");
        }
        for name in [".Xmine", "app-lock", "X0-lock"] {
            assert!(!reserved_temp(name), "{name}");
        }
    }
}
