//! Linux. The kernel tells the processes and their files in /proc, so no other
//! program has to be there.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::disks::{self, Mount};
use crate::fsutil::Process;
use crate::programs::{Program, Swap};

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

/// The programs that run now. Those of the kernel are left out.
pub fn programs() -> Vec<Program> {
    // SAFETY: both calls only return a number.
    let (me, ticks) = unsafe { (libc::geteuid(), libc::sysconf(libc::_SC_CLK_TCK)) };
    let ticks = u64::try_from(ticks).ok().filter(|ticks| *ticks > 0);
    let (Some(ticks), Some(up)) = (ticks, uptime()) else {
        return Vec::new();
    };
    let seconds = |count: u64| Duration::from_millis(count * 1_000 / ticks);
    let space = fs::read_link("/proc/self/ns/mnt").ok();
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
            let stat = Stat::read(pid)?;
            let status = fs::read_to_string(folder.join("status")).ok()?;
            let field = |name: &str| {
                let line = status.lines().find_map(|line| line.strip_prefix(name))?;
                line.split_whitespace().next()?.parse::<u64>().ok()
            };
            let own = field("Uid:") == Some(u64::from(me));
            let memory = match (field("RssAnon:"), field("VmSwap:")) {
                (Some(own), swap) => own + swap.unwrap_or_default(),
                (None, _) => field("VmRSS:").unwrap_or_default(),
            };
            let file = fs::read_link(folder.join("exe")).ok();
            let (file, gone) = match &file {
                Some(file) => match file
                    .to_str()
                    .and_then(|file| file.strip_suffix(" (deleted)"))
                {
                    Some(old) => (Some(PathBuf::from(old)), true),
                    None => (Some(file.clone()), false),
                },
                None => (None, false),
            };
            // An update puts the new file at the same path, and the program is
            // still installed then. A program in a container has other paths,
            // and one from memory never had a file.
            let file_gone = gone
                && fs::read_link(folder.join("ns/mnt")).ok() == space
                && file
                    .as_ref()
                    .is_some_and(|file| !file.starts_with("/memfd:") && !file.exists());
            let name = file
                .as_deref()
                .map_or_else(|| stat.name.clone(), crate::fsutil::name);
            let group = group(pid).unwrap_or_default();
            let system = pid == 1
                || SESSION.contains(&name.as_str())
                || group.contains("/session.slice/")
                || group.ends_with("/init.scope");
            Some(Program {
                pid,
                parent: stat.parent,
                started: Some(stat.started),
                runs: up.saturating_sub(seconds(stat.started)),
                cpu: seconds(stat.used),
                memory: memory * 1024,
                name,
                command,
                own,
                system,
                file_gone,
            })
        })
        .collect()
}

// Programs whose end takes the session of the person with it.
const SESSION: &[&str] = &[
    "systemd",
    "gnome-shell",
    "gnome-session-binary",
    "plasmashell",
    "kwin_wayland",
    "kwin_x11",
    "sway",
    "Hyprland",
    "Xorg",
    "Xwayland",
    "dbus-daemon",
    "dbus-broker",
    "sshd",
    "sshd-session",
];

/// When the program `pid` started, in clock ticks since the start of the
/// computer, while it runs.
pub fn started(pid: u32) -> Option<u64> {
    Stat::read(pid).map(|stat| stat.started)
}

/// The main program of each service of systemd: the oldest of its group.
pub fn services() -> Option<HashSet<u32>> {
    let mut oldest = HashMap::<String, (u64, u32)>::new();
    for pid in pids() {
        let Some(group) = group(pid).filter(|group| group.ends_with(".service")) else {
            continue;
        };
        let Some(started) = started(pid) else {
            continue;
        };
        let first = oldest.entry(group).or_insert((started, pid));
        *first = (*first).min((started, pid));
    }
    Some(oldest.into_values().map(|(_, pid)| pid).collect())
}

// The control group of systemd in which the program `pid` runs.
fn group(pid: u32) -> Option<String> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let line = text
        .lines()
        .find(|line| line.starts_with("0::") || line.contains(":name=systemd:"))?;
    Some(line.splitn(3, ':').nth(2)?.to_owned())
}

/// The memory of this computer.
pub fn memory() -> u64 {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            let line = text
                .lines()
                .find_map(|line| line.strip_prefix("MemTotal:"))?;
            line.split_whitespace().next()?.parse::<u64>().ok()
        })
        .unwrap_or_default()
        * 1024
}

/// Swap on Linux is a partition, memory or a file of a fixed size. A restart
/// gives no disk space back.
pub fn swap(_now: SystemTime) -> Option<Swap> {
    None
}

/// How the person gets rid of the load of a program of the system.
pub fn fresh_start(_name: &str) -> Option<&'static str> {
    None
}

fn uptime() -> Option<Duration> {
    let text = fs::read_to_string("/proc/uptime").ok()?;
    let seconds = text.split_whitespace().next()?.parse().ok()?;
    Duration::try_from_secs_f64(seconds).ok()
}

// What the kernel tells of a process in `stat`. The times are in clock ticks.
#[derive(Debug, PartialEq)]
struct Stat {
    name: String,
    parent: u32,
    used: u64,
    started: u64,
}

impl Stat {
    fn read(pid: u32) -> Option<Self> {
        Self::parse(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    // The name is in brackets and can hold spaces and brackets itself. An
    // ended process that its parent did not ask about yet counts as gone.
    fn parse(text: &str) -> Option<Self> {
        let (start, rest) = text.rsplit_once(')')?;
        let (_, name) = start.split_once('(')?;
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if matches!(*fields.first()?, "Z" | "X") {
            return None;
        }
        let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
        Some(Self {
            name: name.to_owned(),
            parent: fields.get(1)?.parse().ok()?,
            used: number(11)? + number(12)?,
            started: number(19)?,
        })
    }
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
    fn a_line_of_stat_tells_the_parent_and_the_times() {
        let line = "42 (a b) c) S 7 42 42 0 -1 4194304 90 0 0 0 150 50 0 0 20 0 1 0 9000 1 2";
        assert_eq!(
            Stat::parse(line),
            Some(Stat {
                name: "a b) c".to_owned(),
                parent: 7,
                used: 200,
                started: 9000,
            })
        );
        assert_eq!(Stat::parse(&line.replace(") S ", ") Z ")), None);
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
