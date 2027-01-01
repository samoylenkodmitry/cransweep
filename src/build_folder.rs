//! What a build folder holds, and the move of what goes out of the way of the
//! programs that build there.
//!
//! The delete of a large folder takes minutes, and agents build in it all day.
//! So what goes moves into one folder inside the build folder first. That takes
//! a moment, and git ignores the place as it ignores the build folder. The
//! lock files of Cargo stay where they are: a build that starts meanwhile waits
//! for the one that runs.

use std::collections::HashSet;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use crate::fsutil;

/// Cargo holds these files locked while it builds. A profile, such as
/// `debug`, has them.
pub(crate) const LOCKS: [&str; 3] = [".cargo-build-lock", ".cargo-artifact-lock", ".cargo-lock"];
/// What goes moves into this folder of the build folder first.
pub(crate) const SET_ASIDE: &str = "cransweep-old-builds";
/// The small files that Cargo and Finder write into a target folder.
const MARKS: [&str; 5] = [
    "CACHEDIR.TAG",
    ".rustc_info.json",
    ".rustdoc_fingerprint.json",
    ".future-incompat-report.json",
    ".DS_Store",
];

/// The entries of a Cargo target folder without the small files.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Parts {
    /// The output of Cargo.
    pub made: Vec<PathBuf>,
    /// What Cargo does not make, such as the results of a test run.
    pub other: Vec<PathBuf>,
}

pub(crate) fn parts(target: &Path) -> io::Result<Parts> {
    let mut entries = fs::read_dir(target)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<PathBuf>>>()?;
    entries.sort();
    let mut parts = Parts::default();
    for path in entries {
        let entry = fsutil::name(&path);
        let made = match entry.as_str() {
            mark if MARKS.contains(&mark) => continue,
            "doc" | "package" | "tmp" | "cargo-timings" | "debug" | "release" => path.is_dir(),
            // The files that the build of a Cranpose app makes, and the rest of
            // a delete that something stopped.
            "cranpose" | SET_ASIDE => path.is_dir(),
            // The folder of a profile, such as `debug`.
            _ if path.join(".cargo-lock").is_file() => true,
            // The folder of a target platform holds profiles.
            _ if path.join("CACHEDIR.TAG").is_file() => {
                let inner = self::parts(&path)?;
                if !inner.other.is_empty() {
                    parts.made.extend(inner.made);
                    parts.other.extend(inner.other);
                    continue;
                }
                true
            }
            _ => false,
        };
        if made {
            parts.made.push(path);
        } else {
            parts.other.push(path);
        }
    }
    Ok(parts)
}

/// What `path` holds outside `folders`: `path` itself when none of them is in
/// it.
pub(crate) fn without(path: &Path, folders: &[&Path]) -> Vec<PathBuf> {
    if folders.contains(&path) {
        return Vec::new();
    }
    if !folders.iter().any(|folder| folder.starts_with(path)) {
        return vec![path.to_path_buf()];
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    entries
        .iter()
        .flat_map(|entry| without(entry, folders))
        .collect()
}

pub(crate) fn is_profile(dir: &Path) -> bool {
    LOCKS.iter().any(|lock| dir.join(lock).is_file())
}

/// `<target>/<profile>` and `<target>/<platform>/<profile>`.
pub(crate) fn profiles(target: &Path) -> Vec<PathBuf> {
    fsutil::subdirs(target)
        .into_iter()
        .flat_map(|dir| match is_profile(&dir) {
            true => vec![dir],
            false => fsutil::subdirs(&dir)
                .into_iter()
                .filter(|dir| is_profile(dir))
                .collect(),
        })
        .collect()
}

/// What a delete of `parts` of the build folder `folder` moves: all of it but
/// the lock files, the small files and the folder with what moved before.
pub(crate) fn output(folder: &Path, parts: &[PathBuf]) -> Vec<PathBuf> {
    let mut output = Vec::new();
    for part in parts {
        if part == folder {
            for entry in inside(folder) {
                open(entry, &mut output);
            }
        } else {
            open(part.clone(), &mut output);
        }
    }
    output
}

// Adds `path` to `output`, or the entries beside the lock files when it holds
// some.
fn open(path: PathBuf, output: &mut Vec<PathBuf>) {
    if is_profile(&path) {
        output.extend(inside(&path));
    } else if fsutil::subdirs(&path).iter().any(|dir| is_profile(dir)) {
        // The folder of a target platform.
        for entry in inside(&path) {
            if is_profile(&entry) {
                output.extend(inside(&entry));
            } else {
                output.push(entry);
            }
        }
    } else {
        output.push(path);
    }
}

// The entries of `dir` that a delete moves, links included.
fn inside(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut entries: Vec<PathBuf> = entries
        .map(|entry| entry.path())
        .filter(|path| {
            let name = fsutil::name(path);
            let name = name.as_str();
            name != SET_ASIDE && !LOCKS.contains(&name) && !MARKS.contains(&name)
        })
        .collect();
    entries.sort();
    entries
}

/// The locks of the profiles of `target` that no build holds, held together
/// with other readers, and whether a build holds one. No build starts while
/// all of them are held.
pub(crate) fn free_locks(target: &Path) -> (Vec<File>, bool) {
    let (mut held, mut running) = (Vec::new(), false);
    for profile in profiles(target) {
        for name in LOCKS {
            if let Ok(file) = File::open(profile.join(name)) {
                match file.try_lock_shared() {
                    Ok(()) => held.push(file),
                    Err(TryLockError::WouldBlock) => running = true,
                    // A file system without locks: Cargo takes none there.
                    Err(TryLockError::Error(_)) => {}
                }
            }
        }
    }
    (held, running)
}

/// The folder inside a build folder for what goes.
pub(crate) struct Aside {
    pub path: PathBuf,
    /// The names in it. The rest of a delete that something stopped is there
    /// already.
    taken: HashSet<String>,
    next: u64,
}

impl Aside {
    pub(crate) fn open(folder: &Path) -> io::Result<Self> {
        let path = folder.join(SET_ASIDE);
        fs::create_dir_all(&path)?;
        let (folders, files) = fsutil::entries(&path);
        let taken = folders.iter().chain(&files).map(|path| fsutil::name(path));
        Ok(Self {
            taken: taken.collect(),
            path,
            next: 0,
        })
    }

    pub(crate) fn take(&mut self, path: &Path) -> io::Result<()> {
        while self.taken.contains(&self.next.to_string()) {
            self.next += 1;
        }
        fs::rename(path, self.path.join(self.next.to_string()))?;
        self.next += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_files_stay_when_the_output_moves() {
        let target = std::env::temp_dir().join(format!("cransweep-output-{}", std::process::id()));
        let _ = fs::remove_dir_all(&target);
        crate::rules::tests::cargo_output(&target);
        let platform = target.join("aarch64-linux-android");
        for folder in ["debug/deps", "aarch64-linux-android/release/deps", "run-1"] {
            fs::create_dir_all(target.join(folder)).unwrap();
        }
        std::os::unix::fs::symlink(&platform, target.join("debug/link")).unwrap();
        let found = parts(&target).unwrap();
        assert_eq!(found.other, [target.join("run-1")]);
        let made = [platform.clone(), target.join("debug"), target.join("tmp")];
        assert_eq!(found.made, made);
        let going = [
            platform.join("release/deps"),
            target.join("debug/deps"),
            target.join("debug/link"),
            target.join("tmp"),
        ];
        assert_eq!(output(&target, &found.made), going);
        let mut all = output(&target, std::slice::from_ref(&target));
        all.retain(|path| *path != target.join("run-1"));
        assert_eq!(all, going);
        // The names of an older delete are not used again.
        let mut aside = Aside::open(&target).unwrap();
        fs::write(aside.path.join("0"), b"old").unwrap();
        let mut again = Aside::open(&target).unwrap();
        again.take(&going[1]).unwrap();
        assert!(again.path.join("1").is_dir());
        assert!(aside.take(&going[1]).is_err());
        assert!(!output(&target, std::slice::from_ref(&target)).contains(&again.path));
        fs::remove_dir_all(&target).unwrap();
    }
}
