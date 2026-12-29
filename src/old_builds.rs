//! The builds in a Cargo target folder that a newer build replaced, and the
//! state for quick rebuilds that no build used for an hour.
//!
//! Agents build in the same folder all day, so the folder as a whole is never
//! free. Cargo keeps a build of each crate for every change of its
//! dependencies, flags or compiler, in `build/<package>/<hash>` since version
//! 1.100. It removes none of them. The tool `cargo-seed` prunes by the same
//! limits.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::fsutil::{self, Process};
use crate::nuke::ParentDate;

/// Cargo holds these files locked while it builds. A profile, such as
/// `debug`, has them.
const LOCKS: [&str; 3] = [".cargo-build-lock", ".cargo-artifact-lock", ".cargo-lock"];
/// What goes is renamed into this folder of the target first. A build that
/// starts then waits for the renames and not for the delete.
pub(crate) const SET_ASIDE: &str = "cransweep-old-builds";

const STATE_KEEPS: Duration = Duration::from_secs(3_600);
/// Two builds of the same crate that lie closer together can both be in use,
/// such as those of two feature sets.
const SAME_WORK: Duration = Duration::from_secs(3 * 3_600);
const PATIENCE: Duration = Duration::from_secs(60);

/// What a build folder holds that no build needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Old {
    pub paths: Vec<PathBuf>,
    /// The builds among them that a newer one replaced.
    pub replaced: usize,
}

/// Whether `folder` is a target folder where Cargo built something.
pub(crate) fn is_target(folder: &Path) -> bool {
    !profiles(folder).is_empty()
}

fn is_profile(dir: &Path) -> bool {
    LOCKS.iter().any(|lock| dir.join(lock).is_file())
}

// `<target>/<profile>` and `<target>/<platform>/<profile>`.
fn profiles(target: &Path) -> Vec<PathBuf> {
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

struct Unit {
    path: PathBuf,
    built: SystemTime,
    /// What two builds share when one replaces the other: all that Cargo
    /// records of a build but its dependencies and the compiler.
    keys: Vec<String>,
}

fn unit(package: &str, path: PathBuf) -> Option<Unit> {
    let records = path.join("fingerprint");
    let mut built = fs::metadata(&records).ok()?.modified().ok()?;
    let mut keys = Vec::new();
    for record in fs::read_dir(&records).ok()?.flatten() {
        // Cargo writes the records of a second build over the first ones.
        built = built.max(record.metadata().ok()?.modified().ok()?);
        let file = record.path();
        if file.extension().is_none_or(|end| end != "json") {
            continue;
        }
        let Ok(serde_json::Value::Object(mut fields)) =
            serde_json::from_slice(&fs::read(&file).ok()?)
        else {
            continue;
        };
        for varying in ["rustc", "deps", "local"] {
            fields.remove(varying);
        }
        keys.push(format!(
            "{package}\n{}\n{}",
            fsutil::name(&file),
            serde_json::Value::Object(fields)
        ));
    }
    Some(Unit { path, built, keys })
}

fn is_hash(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What no build in the folder `target` needs at the time `now`.
pub(crate) fn find(target: &Path, now: SystemTime) -> Old {
    let mut old = Old::default();
    for profile in profiles(target) {
        // rustc renews the folder of a crate at each build of it.
        let states = fsutil::subdirs(&profile.join("incremental"));
        old.paths.extend(states.into_iter().filter(|state| {
            fs::metadata(state)
                .and_then(|meta| meta.modified())
                .is_ok_and(|used| !fsutil::younger(now, used, STATE_KEEPS))
        }));
        let packages = fsutil::subdirs(&profile.join("build"));
        let units: Vec<Unit> = fsutil::parallel(&packages, |package| {
            fsutil::subdirs(package)
                .into_iter()
                .filter(|path| is_hash(&fsutil::name(path)))
                .filter_map(|path| unit(&fsutil::name(package), path))
                .collect::<Vec<Unit>>()
        })
        .into_iter()
        .flatten()
        .collect();
        let mut newest: HashMap<&str, SystemTime> = HashMap::new();
        for unit in &units {
            for key in &unit.keys {
                let known = newest.entry(key).or_insert(unit.built);
                *known = (*known).max(unit.built);
            }
        }
        for unit in &units {
            let replaced = unit.keys.iter().any(|key| {
                newest[key.as_str()]
                    .duration_since(unit.built)
                    .is_ok_and(|later| later >= SAME_WORK)
            });
            if replaced {
                old.paths.push(unit.path.clone());
                old.replaced += 1;
            }
        }
    }
    old
}

/// Whether one of `processes` runs from the folder `path` or names it.
fn in_use(path: &Path, processes: &[Process]) -> bool {
    let text = path.to_string_lossy();
    processes.iter().any(|process| {
        process
            .folders
            .iter()
            .chain(&process.file)
            .any(|used| used.starts_with(path))
            || process.command.contains(text.as_ref())
    })
}

// The locks of all profiles of `target`, held together with other readers. No
// build runs while they are held. `None` while one runs.
fn lock(target: &Path) -> Option<Vec<File>> {
    let mut held = Vec::new();
    for profile in profiles(target) {
        for name in LOCKS {
            if let Ok(file) = File::open(profile.join(name)) {
                file.try_lock_shared().ok()?;
                held.push(file);
            }
        }
    }
    Some(held)
}

fn wait_for_lock(target: &Path, patience: Duration) -> Option<Vec<File>> {
    let start = Instant::now();
    loop {
        if let Some(held) = lock(target) {
            return Some(held);
        }
        if start.elapsed() >= patience {
            return None;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Moves what no build in `target` needs now into one folder of `target` and
/// returns that folder for the delete. A build that runs gets a minute to end.
pub(crate) fn set_aside(
    target: &Path,
    processes: &[Process],
    now: SystemTime,
) -> Result<PathBuf, String> {
    set_aside_within(target, processes, now, PATIENCE)
}

fn set_aside_within(
    target: &Path,
    processes: &[Process],
    now: SystemTime,
    patience: Duration,
) -> Result<PathBuf, String> {
    let failed = |error: io::Error| format!("{}: {error}", fsutil::tilde(target));
    let aside = target.join(SET_ASIDE);
    // The folders around the moved ones keep their dates: a delete is no work
    // in a worktree.
    let _date = ParentDate::keep(&aside);
    let _locks = wait_for_lock(target, patience)
        .ok_or_else(|| "it stays, a build runs in it all the time".to_owned())?;
    let old = find(target, now);
    // The rest of a delete that something stopped is there already.
    fs::create_dir_all(&aside).map_err(failed)?;
    let taken: HashSet<String> = fsutil::subdirs(&aside)
        .iter()
        .map(|path| fsutil::name(path))
        .collect();
    let mut names = (0u64..)
        .map(|at| at.to_string())
        .filter(|name| !taken.contains(name));
    for path in &old.paths {
        if in_use(path, processes) {
            continue;
        }
        let _date = ParentDate::keep(path);
        let name = names.next().unwrap_or_default();
        fs::rename(path, aside.join(name)).map_err(failed)?;
    }
    Ok(aside)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const HOUR: u64 = 3_600;

    fn date(path: &Path, hours: u64) {
        let then = SystemTime::now() - Duration::from_secs(hours * HOUR);
        File::open(path).unwrap().set_modified(then).unwrap();
    }

    // A build of `package` in `profile` with these dependencies, features and
    // age in hours.
    fn build(profile: &Path, package: &str, hash: u64, features: &str, hours: u64) -> PathBuf {
        let path = profile.join(format!("build/{package}/{hash:016x}"));
        let records = path.join("fingerprint");
        fs::create_dir_all(&records).unwrap();
        fs::create_dir_all(path.join("out")).unwrap();
        fs::write(path.join("out/lib.rlib"), vec![1; 100_000]).unwrap();
        let json =
            format!(r#"{{"rustc":{hash},"features":"{features}","deps":[{hash}],"path":1}}"#);
        fs::write(records.join("lib-a.json"), json).unwrap();
        fs::write(records.join("invoked.timestamp"), b"").unwrap();
        for file in ["lib-a.json", "invoked.timestamp"] {
            date(&records.join(file), hours);
        }
        date(&records, hours);
        path
    }

    /// A target folder where one build and one state are old. Returns the two.
    pub(crate) fn busy_target(target: &Path) -> [PathBuf; 2] {
        crate::rules::tests::cargo_output(target);
        let debug = target.join("debug");
        fs::write(debug.join(".cargo-build-lock"), b"").unwrap();
        let replaced = build(&debug, "ui", 1, "a", 9);
        build(&debug, "ui", 2, "a", 0);
        for (name, hours) in [("ui-1", 2), ("ui-2", 0)] {
            let state = debug.join("incremental").join(name);
            fs::create_dir_all(state.join("s-1")).unwrap();
            fs::write(state.join("s-1/dep-graph.bin"), vec![1; 50_000]).unwrap();
            date(&state, hours);
        }
        [debug.join("incremental/ui-1"), replaced]
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "cransweep-old-builds-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn only_a_newer_build_of_the_same_crate_replaces_one() {
        let target = folder("replace");
        let expected = busy_target(&target);
        let debug = target.join("debug");
        // Other features, a build of the same work, and a dependency that
        // nothing built again for a month.
        build(&debug, "ui", 3, "b", 48);
        build(&debug, "ui", 4, "a", 2);
        build(&debug, "serde", 5, "a", 720);
        // The same build of another platform is another one.
        build(
            &target.join("aarch64-linux-android/release"),
            "ui",
            6,
            "a",
            48,
        );
        // A second build under the old hash.
        let again = build(&debug, "net", 7, "a", 48);
        fs::write(again.join("fingerprint/invoked.timestamp"), b"").unwrap();
        build(&debug, "net", 8, "a", 1);
        let old = find(&target, SystemTime::now());
        assert_eq!(old.paths, expected);
        assert_eq!(old.replaced, 1);
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn old_builds_move_only_between_two_builds_and_leave_the_dates() {
        let target = folder("aside");
        let expected = busy_target(&target);
        let package = target.join("debug/build/ui");
        for dir in [&package, &target] {
            date(dir, 30);
        }
        let now = SystemTime::now();
        let running = File::create(target.join("debug/.cargo-build-lock")).unwrap();
        running.lock().unwrap();
        let answer = set_aside_within(&target, &[], now, Duration::ZERO);
        assert!(answer.unwrap_err().contains("a build runs"));
        assert!(expected.iter().all(|path| path.exists()));
        drop(running);
        // A test beside this one that starts a program holds the lock too, for
        // the moment before the program runs.
        let soon = Duration::from_secs(10);
        // A program that runs from an old build keeps it.
        let mut runs = crate::rules::tests::process("ui", None);
        runs.file = Some(expected[1].join("out/ui"));
        let aside = set_aside_within(&target, &[runs], now, soon).unwrap();
        assert!(!expected[0].exists() && expected[1].exists());
        // The next delete finds the rest of this one.
        assert_eq!(set_aside_within(&target, &[], now, soon), Ok(aside.clone()));
        assert!(!expected[1].exists());
        assert_eq!(fsutil::subdirs(&aside).len(), 2);
        assert!(package.join(format!("{:016x}", 2)).exists());
        for dir in [&package, &target] {
            let age = fs::metadata(dir).unwrap().modified().unwrap().elapsed();
            assert!(age.unwrap() > Duration::from_secs(29 * HOUR), "{dir:?}");
        }
        fs::remove_dir_all(&target).unwrap();
    }
}
