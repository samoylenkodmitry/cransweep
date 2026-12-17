//! Sizes on disk, running processes and small file helpers.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The home folder.
pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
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

/// The bytes the files under `path` take on disk and the newest change
/// among them. Hard links count once. The walk stays on the volume of
/// `path` and does not follow symbolic links. APFS clones count in full,
/// as the file system does not say which blocks two clones share.
pub fn measure(path: &Path) -> (u64, Option<SystemTime>) {
    let Ok(root) = fs::symlink_metadata(path) else {
        return (0, None);
    };
    let device = root.dev();
    let mut seen = HashSet::new();
    let mut total = root.blocks() * 512;
    let mut newest = root.modified().ok();
    if !root.is_dir() {
        return (total, newest);
    }
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.dev() != device {
                continue;
            }
            if !meta.is_dir() && meta.nlink() > 1 && !seen.insert(meta.ino()) {
                continue;
            }
            total += meta.blocks() * 512;
            if let Ok(modified) = meta.modified()
                && newest.is_none_or(|known| modified > known)
                && !NOT_A_CHANGE.iter().any(|name| entry.file_name() == *name)
            {
                newest = Some(modified);
            }
            if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    (total, newest)
}

/// The subfolders of `dir`, sorted by name.
pub fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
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

/// A process seen at the start of a scan.
#[derive(Clone, Debug)]
pub struct Process {
    pub started: SystemTime,
    pub command: String,
}

/// The processes of this computer, read from `ps`.
pub fn processes(now: SystemTime) -> Vec<Process> {
    let Some(text) = output("ps", &["-axww", "-o", "etime=,command="]) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (elapsed, command) = line.split_once(' ')?;
            let seconds = elapsed_seconds(elapsed)?;
            Some(Process {
                started: now - Duration::from_secs(seconds),
                command: command.trim().to_owned(),
            })
        })
        .collect()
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

/// The size of the volume that holds the home folder and its free bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Disk {
    pub total: u64,
    pub free: u64,
}

pub fn disk() -> Disk {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = CString::new(home().as_os_str().as_bytes()) else {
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
        _ => format!("{} d ago", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (_, newest) = measure(&dir);
        assert_eq!(newest, Some(old));
        fs::remove_dir_all(&dir).unwrap();
    }
}
