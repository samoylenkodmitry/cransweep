//! Sizes on disk, running processes and small file helpers.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The home folder.
pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// The temporary folder that all users of the Mac share.
pub const SHARED_TEMP: &str = "/private/tmp";

/// The folder where Claude Code keeps the scratch files of its sessions.
pub fn claude_scratch() -> PathBuf {
    // SAFETY: `getuid` has no arguments and can't fail.
    let user = unsafe { libc::getuid() };
    Path::new(SHARED_TEMP).join(format!("claude-{user}"))
}

/// Whether the entry `name` of the scratch folder of Claude Code holds one
/// folder for each session: the entry of a project, whose name is its path
/// with dashes, and those named `s` or after the home folder.
pub fn holds_sessions(entry: &str, home: &Path) -> bool {
    entry.starts_with('-') || entry == "s" || entry == name(home)
}

/// `path` with the home folder written as `~`.
pub fn tilde(path: &Path) -> String {
    let home = home();
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

// Files that a tool rewrites without a build: Cargo rewrites
// `target/.rustc_info.json` each time it runs in the project, even for
// `cargo metadata`. A change of them does not put a folder in use.
const NOT_A_CHANGE: [&str; 1] = [".rustc_info.json"];

// What `git status` writes in a `.git` folder: the index with new times and
// the files of the monitor daemon. A commit, a checkout or a fetch also
// writes other files there.
const NOT_A_CHANGE_IN_GIT: [&str; 4] = ["index", MONITOR_FOLDER, "cookies", MONITOR_SOCKET];
// The dates in this folder of `.git` say nothing about work. Git renews the
// date of an object that it would write once more, and it packs objects by
// itself. A commit, a fetch or a stash also writes a ref or a log.
const GIT_OBJECTS: &str = "objects";
const MONITOR_FOLDER: &str = "fsmonitor--daemon";
/// The socket of the daemon that git starts for a checkout when
/// `core.fsmonitor` is set. The daemon runs for weeks and ends when its
/// checkout goes.
const MONITOR_SOCKET: &str = "fsmonitor--daemon.ipc";

/// What one walk of a folder finds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Size {
    /// The bytes the files take on disk.
    pub bytes: u64,
    /// The newest change among them.
    pub newest: Option<SystemTime>,
    /// The folders with a `.git` entry and the bare repositories, the
    /// folder itself included.
    pub repositories: Vec<PathBuf>,
    /// A folder where another disk is mounted. Its files do not count.
    pub mount: Option<PathBuf>,
    /// A program can listen on a socket among the files.
    pub socket: bool,
}

impl Size {
    pub fn add(&mut self, other: Size) {
        self.bytes += other.bytes;
        self.newest = self.newest.max(other.newest);
        self.repositories.extend(other.repositories);
        self.mount = self.mount.take().or(other.mount);
        self.socket |= other.socket;
    }
}

/// Measures the files under `path`. Each name of a file with several names
/// counts its part of the blocks, as the last name that goes frees them. The
/// walk stays on the volume of `path` and does not follow symbolic links. APFS clones count
/// in full, as the file system does not say which blocks two clones share.
pub fn measure(path: &Path) -> Size {
    measure_with(path, &|_| None)
}

/// `measure` that asks `known` for the size of each folder below `path`
/// before it walks into the folder.
pub fn measure_with(path: &Path, known: &dyn Fn(&Path) -> Option<Size>) -> Size {
    let Ok(root) = fs::symlink_metadata(path) else {
        return Size::default();
    };
    let device = root.dev();
    let mut size = Size {
        bytes: root.blocks() * 512,
        newest: root.modified().ok(),
        ..Size::default()
    };
    if !root.is_dir() {
        return size;
    }
    if is_mount(path, &root) {
        size.mount = Some(path.to_path_buf());
    }
    let mut stack = vec![(path.to_path_buf(), false, false)];
    while let Some((dir, in_git, in_objects)) = stack.pop() {
        let is_git = in_git && dir.ends_with(".git");
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        // A bare repository has these three entries.
        let mut bare = 0;
        let mut has_git = false;
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let entry_name = entry.file_name();
            if meta.dev() != device {
                size.mount.get_or_insert_with(|| entry.path());
                continue;
            }
            has_git |= entry_name == ".git";
            size.socket |= meta.file_type().is_socket() && entry_name != MONITOR_SOCKET;
            if entry_name == "HEAD" || entry_name == "objects" || entry_name == "refs" {
                bare += 1;
            }
            if meta.is_dir()
                && !in_git
                && let Some(part) = known(&entry.path())
            {
                size.add(part);
                continue;
            }
            let names = if meta.is_dir() {
                1
            } else {
                meta.nlink().max(1)
            };
            size.bytes += meta.blocks() * 512 / names;
            let object = in_objects || (is_git && entry_name == GIT_OBJECTS);
            let by_tool = object
                || NOT_A_CHANGE.iter().any(|name| entry_name == *name)
                || (entry_name == ".git" && meta.is_dir())
                || (in_git && NOT_A_CHANGE_IN_GIT.iter().any(|name| entry_name == *name));
            if let Ok(modified) = meta.modified()
                && size.newest.is_none_or(|known| modified > known)
                && !by_tool
            {
                size.newest = Some(modified);
            }
            if meta.is_dir() {
                stack.push((entry.path(), in_git || entry_name == ".git", object));
            }
        }
        if !in_git && (has_git || bare == 3) {
            size.repositories.push(dir);
        }
    }
    size.repositories.sort();
    size
}

/// The bytes that a delete of the file `path` with `meta` gives back to the
/// disk. Blocks that an APFS clone or a snapshot shares stay in use. A file
/// with a second name keeps all its blocks.
pub fn freed_by_delete(path: &Path, meta: &fs::Metadata) -> u64 {
    let blocks = meta.blocks() * 512;
    if meta.is_dir() || blocks == 0 {
        return blocks;
    }
    if meta.nlink() > 1 {
        return 0;
    }
    private_bytes(path).map_or(blocks, |private| private.min(blocks))
}

// The bytes of a file that no other file and no snapshot shares. `None` on a
// disk that does not tell them.
fn private_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // The kernel packs the answer to 4 bytes.
    #[repr(C, packed(4))]
    struct Answer {
        length: u32,
        returned: libc::attribute_set_t,
        private: i64,
    }
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        // With the option for extended attributes the call reads them from
        // the fork group.
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE,
    };
    let mut answer = std::mem::MaybeUninit::<Answer>::zeroed();
    // SAFETY: `path` is a valid C string, and the call writes at most the
    // size of `Answer` into `answer`.
    let status = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut wanted).cast(),
            answer.as_mut_ptr().cast(),
            size_of::<Answer>(),
            libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED,
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: the structure holds only numbers and was zeroed before the call.
    let answer = unsafe { answer.assume_init() };
    let returned = answer.returned;
    if returned.forkattr & libc::ATTR_CMNEXT_PRIVATESIZE == 0 {
        return None;
    }
    let private = answer.private;
    u64::try_from(private).ok()
}

/// Whether the person may add and delete entries in the folder `path`.
pub fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|path| {
        // SAFETY: `path` is a valid C string.
        unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
    })
}

/// Whether another disk is mounted at the folder `path` with `meta`.
pub fn is_mount(path: &Path, meta: &fs::Metadata) -> bool {
    path.parent()
        .and_then(|parent| fs::metadata(parent).ok())
        .is_some_and(|parent| parent.dev() != meta.dev())
}

/// The subfolders of `dir`, sorted by name.
pub fn subdirs(dir: &Path) -> Vec<PathBuf> {
    entries(dir).0
}

/// The subfolders and the files of `dir`, both sorted by name. Symbolic
/// links are neither.
pub fn entries(dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folders.push(entry.path()),
            Ok(kind) if kind.is_file() => files.push(entry.path()),
            _ => {}
        }
    }
    folders.sort();
    files.sort();
    (folders, files)
}

/// Runs `work` on each of `items` on a few threads and keeps their order.
pub fn parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .clamp(1, 6);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..workers.min(items.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(item) = items.get(index) else {
                            return done;
                        };
                        done.push((index, work(item)));
                    }
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|thread| match thread.join() {
                Ok(done) => done,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    });
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// The last part of `path` as text.
pub fn name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The standard output of a program, or `None` when it fails to start or
/// exits with an error.
pub fn output(program: &str, args: &[&str]) -> Option<String> {
    let result = Command::new(program).args(args).output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).into_owned())
}

/// The open files of all processes, as `lsof` writes them: a line with `c`
/// and the name of a program, then a line with `n` and the path of each of
/// its files. An app can hold a file open for days. `lsof` fails for the
/// processes of other users and still tells the rest. The programs that
/// Cransweep runs are left out: its other rules ask git about the same
/// folders at this moment. So are the programs that watch checkouts. `-b`
/// keeps `lsof` from calls that wait for a network share without an answer.
pub fn open_files(processes: &[Process]) -> String {
    let monitors: &HashSet<String> = &processes
        .iter()
        .filter(|process| process.watches_git())
        .map(|process| format!("p{}", process.pid))
        .collect();
    Command::new("lsof")
        .args(["-b", "-w", "-n", "-P", "-F", "cnR"])
        // An app opened from Finder has no language. `lsof` then writes the
        // letters outside ASCII as codes, and no path matches.
        .env("LC_ALL", "en_US.UTF-8")
        .output()
        .map(|result| {
            without_helpers(
                &String::from_utf8_lossy(&result.stdout),
                std::process::id(),
                monitors,
            )
        })
        .unwrap_or_default()
}

// The part of the `lsof` text `open` that is not about the process `parent`,
// its children and the `monitors`. A process starts with a line `p` and its
// number. The line `R` with the number of its parent follows.
fn without_helpers(open: &str, parent: u32, monitors: &HashSet<String>) -> String {
    let (own, child) = (format!("p{parent}"), format!("R{parent}"));
    let mut kept = String::new();
    let mut process: Vec<&str> = Vec::new();
    let mut lines = open.lines().peekable();
    while let Some(line) = lines.next() {
        process.push(line);
        if lines.peek().is_none_or(|next| next.starts_with('p')) {
            if process[0] != own
                && !process.contains(&child.as_str())
                && !monitors.contains(process[0])
            {
                kept.extend(process.iter().flat_map(|line| [line, "\n"]));
            }
            process.clear();
        }
    }
    kept
}

/// A process seen at the start of a scan.
#[derive(Clone, Debug)]
pub struct Process {
    pub pid: u32,
    pub started: SystemTime,
    pub command: String,
    /// The folder the process works in, when macOS tells it.
    pub folder: Option<PathBuf>,
}

impl Process {
    /// Whether the process only tells the status of checkouts. It keeps open
    /// each checkout that somebody ever asked for: the monitor daemon of git
    /// and `gitstatusd`, which serves the prompt of a shell. A shell that is
    /// in a checkout counts itself, by its working folder.
    pub fn watches_git(&self) -> bool {
        self.command.contains("fsmonitor--daemon run") || self.program().starts_with("gitstatusd")
    }

    /// The name of the program that runs.
    pub fn program(&self) -> &str {
        let program = self.command.split(' ').next().unwrap_or_default();
        program.rsplit('/').next().unwrap_or(program)
    }
}

/// The processes of this computer, read from `ps`.
pub fn processes(now: SystemTime) -> Vec<Process> {
    let Some(text) = output("ps", &["-axww", "-o", "pid=,etime=,command="]) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let (pid, line) = line.trim_start().split_once(' ')?;
            let (elapsed, command) = line.trim_start().split_once(' ')?;
            let seconds = elapsed_seconds(elapsed)?;
            Some(Process {
                pid: pid.parse().ok()?,
                started: now - Duration::from_secs(seconds),
                command: command.trim().to_owned(),
                folder: pid.parse().ok().and_then(working_folder),
            })
        })
        .collect()
}

// The working folder of a process. macOS tells it for processes of this
// user only.
fn working_folder(pid: libc::pid_t) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: `info` has room for the `size` bytes that the call may fill.
    let filled = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if filled != size {
        return None;
    }
    // SAFETY: the call filled the whole structure, which holds only numbers.
    let info = unsafe { info.assume_init() };
    let bytes: Vec<u8> = info
        .pvi_cdir
        .vip_path
        .iter()
        .flatten()
        .map(|byte| *byte as u8)
        .take_while(|byte| *byte != 0)
        .collect();
    (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

// `ps` writes elapsed time as [[dd-]hh:]mm:ss.
fn elapsed_seconds(text: &str) -> Option<u64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut seconds = 0u64;
    for part in clock.split(':') {
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    Some(days * 86_400 + seconds)
}

/// The size of a volume and its free bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Disk {
    pub total: u64,
    pub free: u64,
}

/// The volume that holds the home folder.
pub fn disk() -> Disk {
    disk_of(&home())
}

/// The size of the volume that holds `path` and its free bytes.
pub fn disk_of(path: &Path) -> Disk {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return Disk::default();
    };
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `path` is a valid C string and `stats` has room for the
    // structure `statfs` fills.
    let status = unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) };
    if status != 0 {
        return Disk::default();
    }
    // SAFETY: `statfs` returned success, so it filled the structure.
    let stats = unsafe { stats.assume_init() };
    let block = stats.f_bsize as u64;
    Disk {
        total: stats.f_blocks * block,
        free: stats.f_bavail * block,
    }
}

/// Whether `time` is less than `limit` before `now`. A time after `now` is.
pub fn younger(now: SystemTime, time: SystemTime, limit: Duration) -> bool {
    now.duration_since(time).map_or(true, |age| age < limit)
}

/// The time that `text` such as `2026-05-04T14:14:43Z` names.
pub fn utc_time(text: &str) -> Option<SystemTime> {
    let mut parts = text.strip_suffix('Z')?.split(['-', 'T', ':']);
    let mut next = || parts.next()?.split('.').next()?.parse::<u64>().ok();
    let (year, month, day) = (next()?, next()?, next()?);
    let (hour, minute, second) = (next()?, next()?, next()?);
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1 March of year 0: a leap day is the last day of its year.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    const DAYS_TO_1970: u64 = 719_468;
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day - 1;
    let seconds = (days - DAYS_TO_1970) * 86_400 + hour * 3_600 + minute * 60 + second;
    Some(UNIX_EPOCH + Duration::from_secs(seconds))
}

/// Seconds since 1970.
pub fn unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// `bytes` in the decimal units Finder shows.
pub fn bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// How long ago `time` was, in the largest whole unit.
pub fn ago(now: SystemTime, time: SystemTime) -> String {
    let seconds = now.duration_since(time).map_or(0, |since| since.as_secs());
    match seconds {
        0..60 => "just now".to_owned(),
        60..3_600 => format!("{} min ago", seconds / 60),
        3_600..86_400 => format!("{} h ago", seconds / 3_600),
        86_400..5_184_000 => format!("{} d ago", seconds / 86_400),
        5_184_000..63_072_000 => format!("{} months ago", seconds / 2_592_000),
        _ => format!("{} years ago", seconds / 31_536_000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_time_reads_the_dates_of_simctl() {
        let seconds = |text: &str| utc_time(text).map(unix);
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds("2024-02-29T12:30:05Z"), Some(1_709_209_805));
        assert_eq!(seconds("2026-05-04T14:14:43.5Z"), Some(1_777_904_083));
        assert_eq!(seconds("2026-05-04"), None);
        assert_eq!(seconds("2026-13-04T14:14:43Z"), None);
    }

    #[test]
    fn processes_tell_their_working_folder() {
        let here = std::env::current_dir().unwrap();
        let folder = working_folder(std::process::id() as libc::pid_t);
        assert_eq!(folder, Some(here));
        assert!(
            processes(SystemTime::now())
                .iter()
                .any(|process| process.folder.is_some())
        );
    }

    #[test]
    fn git_status_is_not_a_change() {
        let dir = std::env::temp_dir().join(format!("cransweep-status-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let git = dir.join("app/.git");
        fs::create_dir_all(git.join("fsmonitor--daemon/cookies")).unwrap();
        fs::create_dir_all(git.join("objects/1b")).unwrap();
        fs::write(git.join("objects/1b/7f"), b"x").unwrap();
        for file in ["index", "HEAD"] {
            fs::write(git.join(file), b"x").unwrap();
        }
        fs::write(dir.join("app/main.rs"), b"x").unwrap();
        // The path of a socket has room for 104 bytes only.
        let socket = std::env::temp_dir().join(format!("cs-git-{}", std::process::id()));
        let _daemon = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        fs::rename(&socket, git.join(MONITOR_SOCKET)).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3_600);
        let age = |path: PathBuf| fs::File::open(path).unwrap().set_modified(old).unwrap();
        for path in ["app/main.rs", "app/.git/HEAD", "app", ""] {
            age(dir.join(path));
        }
        let size = measure(&dir);
        assert_eq!(size.newest, Some(old));
        assert!(!size.socket);
        // A commit writes more than the index.
        fs::create_dir_all(git.join("logs")).unwrap();
        fs::write(git.join("logs/HEAD"), b"x").unwrap();
        assert!(measure(&dir).newest > Some(old));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn programs_that_only_watch_git_are_known() {
        let watches = |command: &str| {
            let command = command.to_owned();
            Process {
                pid: 1,
                started: SystemTime::now(),
                command,
                folder: None,
            }
            .watches_git()
        };
        assert!(watches(
            "/opt/git/libexec/git-core/git fsmonitor--daemon run --detach --ipc-threads=8"
        ));
        assert!(watches(
            "/Users/me/.cache/gitstatus/gitstatusd-darwin-arm64 -G v1.5.4 -s 1"
        ));
        assert!(!watches("git -C /Users/me/app rebase main"));
        assert!(!watches("vim gitstatusd.c"));
    }

    #[test]
    fn own_programs_do_not_use_a_folder() {
        let open = "p10\nR1\nczsh\nfcwd\nn/a\np20\nR10\ncgit\nn/b\np30\nR2\ncgit\nn/c\n";
        assert_eq!(
            without_helpers(open, 10, &HashSet::new()),
            "p30\nR2\ncgit\nn/c\n",
            "the process and its child are left out"
        );
        assert_eq!(without_helpers(open, 99, &HashSet::new()), open);
        let monitors = HashSet::from(["p40".to_owned()]);
        let daemon = format!("p40\nR1\ncgit\nn/b\n{open}");
        assert_eq!(without_helpers(&daemon, 99, &monitors), open);
        // A child of this test that waits in a folder.
        let folder = std::env::temp_dir().canonicalize().unwrap();
        let mut child = Command::new("sleep")
            .arg("60")
            .current_dir(&folder)
            .spawn()
            .unwrap();
        let all = output("lsof", &["-p", &child.id().to_string(), "-F", "cnR"]).unwrap();
        let left = without_helpers(&all, std::process::id(), &HashSet::new());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(all.contains(&format!("n{}", folder.display())), "{all}");
        assert_eq!(left, "");
    }

    #[test]
    fn parallel_keeps_the_order() {
        let items: Vec<usize> = (0..100).collect();
        let doubled = parallel(&items, |item| item * 2);
        assert_eq!(doubled, (0..200).step_by(2).collect::<Vec<_>>());
        assert!(parallel(&[] as &[usize], |item| *item).is_empty());
    }

    #[test]
    fn cargo_info_file_is_not_a_change() {
        let dir = std::env::temp_dir().join(format!("cransweep-measure-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("debug")).unwrap();
        fs::write(dir.join("debug/app"), b"binary").unwrap();
        fs::write(dir.join(".rustc_info.json"), b"{}").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3_600);
        for path in [dir.join("debug/app"), dir.join("debug"), dir.clone()] {
            fs::File::open(&path).unwrap().set_modified(old).unwrap();
        }
        fs::create_dir_all(dir.join("debug/tree")).unwrap();
        fs::write(dir.join("debug/tree/.git"), b"gitdir: x").unwrap();
        for path in [
            dir.join("debug/tree"),
            dir.join("debug/tree/.git"),
            dir.join("debug"),
        ] {
            fs::File::open(&path).unwrap().set_modified(old).unwrap();
        }
        let size = measure(&dir);
        assert_eq!(size.newest, Some(old));
        assert_eq!(size.repositories, vec![dir.join("debug/tree")]);
        assert_eq!(size.mount, None);
        let debug = dir.join("debug");
        let known = |path: &Path| (path == debug).then(|| measure(path));
        assert_eq!(measure_with(&dir, &known), size);
        fs::remove_dir_all(&dir).unwrap();
    }
}
