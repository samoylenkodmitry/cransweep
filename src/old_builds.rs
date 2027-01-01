//! The builds in a Cargo target folder that a newer build replaced, and the
//! state for quick rebuilds that no build used for an hour.
//!
//! Agents build in the same folder all day, so the folder as a whole is never
//! free. Cargo keeps a build of each crate for every change of its
//! dependencies, flags or compiler, in `build/<package>/<hash>` since version
//! 1.100. It removes none of them. Worktrees that share the folder add a build
//! for each copy of the source, and so does each revision of a dependency from
//! git. What a build of the last day links stays in any case. The tool
//! `cargo-seed` prunes by the same limits but leaves builds of other copies to
//! the person, because it runs without a question.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::build_folder::{Aside, LOCKS, SET_ASIDE, profiles};
use crate::fsutil::{self, Process};
use crate::nuke::ParentDate;

const STATE_KEEPS: Duration = Duration::from_secs(3_600);
/// Two builds of the same crate that lie closer together can both be in use,
/// such as those of two feature sets.
const SAME_WORK: Duration = Duration::from_secs(3 * 3_600);
/// Two copies or versions of a source can both be in use for longer.
const OTHER_SOURCE: Duration = Duration::from_secs(24 * 3_600);
/// A build of this age keeps all that it links.
const LIVE: Duration = Duration::from_secs(24 * 3_600);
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

struct Unit {
    path: PathBuf,
    built: SystemTime,
    /// What two builds share when one replaces the other: all that Cargo
    /// records of a build but its dependencies and the compiler.
    keys: Vec<String>,
    /// The same without the place of the source. Builds of another copy or
    /// version of the source share these.
    sources: Vec<String>,
    /// The numbers under which the builds that link this one record it.
    prints: Vec<u64>,
    /// The numbers of the builds that this one links.
    links: Vec<u64>,
}

// The build of `package` at `path`. `profile` keeps the builds of two profiles
// apart.
fn unit(profile: usize, package: &str, path: PathBuf) -> Option<Unit> {
    let records = path.join("fingerprint");
    let built = fs::metadata(&records).ok()?.modified().ok()?;
    let mut unit = Unit {
        path,
        built,
        keys: Vec::new(),
        sources: Vec::new(),
        prints: Vec::new(),
        links: Vec::new(),
    };
    for record in fs::read_dir(&records).ok()?.flatten() {
        // Cargo writes the records of a second build over the first ones.
        unit.built = unit.built.max(record.metadata().ok()?.modified().ok()?);
        let file = record.path();
        if file.extension().is_none_or(|end| end != "json") {
            continue;
        }
        let Ok(serde_json::Value::Object(mut fields)) =
            serde_json::from_slice(&fs::read(&file).ok()?)
        else {
            continue;
        };
        unit.prints.extend(print(&file.with_extension("")));
        // Each is a list that ends with the number.
        if let Some(serde_json::Value::Array(links)) = fields.get("deps") {
            let number = |link: &serde_json::Value| link.as_array()?.last()?.as_u64();
            unit.links.extend(links.iter().filter_map(number));
        }
        for varying in ["rustc", "deps", "local"] {
            fields.remove(varying);
        }
        let key = |fields| {
            let record = fsutil::name(&file);
            format!(
                "{profile}\n{package}\n{record}\n{}",
                serde_json::Value::Object(fields)
            )
        };
        unit.keys.push(key(fields.clone()));
        fields.remove("path");
        unit.sources.push(key(fields));
    }
    Some(unit)
}

// The number in the file `path` of Cargo, which holds its bytes as text.
fn print(path: &Path) -> Option<u64> {
    let text = fs::read_to_string(path).ok()?;
    Some(u64::from_str_radix(text.trim(), 16).ok()?.swap_bytes())
}

fn is_hash(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What no build in the folder `target` needs at the time `now`.
pub(crate) fn find(target: &Path, now: SystemTime) -> Old {
    let mut old = Old::default();
    let mut packages = Vec::new();
    for (index, profile) in profiles(target).iter().enumerate() {
        // rustc renews the folder of a crate at each build of it.
        let states = fsutil::subdirs(&profile.join("incremental"));
        old.paths.extend(states.into_iter().filter(|state| {
            fs::metadata(state)
                .and_then(|meta| meta.modified())
                .is_ok_and(|used| !fsutil::younger(now, used, STATE_KEEPS))
        }));
        let folders = fsutil::subdirs(&profile.join("build"));
        packages.extend(folders.into_iter().map(|folder| (index, folder)));
    }
    let units: Vec<Unit> = fsutil::parallel(&packages, |(profile, package)| {
        fsutil::subdirs(package)
            .into_iter()
            .filter(|path| is_hash(&fsutil::name(path)))
            .filter_map(|path| unit(*profile, &fsutil::name(package), path))
            .collect::<Vec<Unit>>()
    })
    .into_iter()
    .flatten()
    .collect();
    let same = replaced(&units, |unit| &unit.keys, SAME_WORK);
    let other = replaced(&units, |unit| &unit.sources, OTHER_SOURCE);
    let needed = needed(&units, |index| {
        !same[index] && fsutil::younger(now, units[index].built, LIVE)
    });
    for (index, unit) in units.iter().enumerate() {
        if (same[index] || other[index]) && !needed[index] {
            old.paths.push(unit.path.clone());
            old.replaced += 1;
        }
    }
    old
}

// Which of `units` have a newer build with the same key, made later by `gap` or
// more.
fn replaced(units: &[Unit], keys: impl Fn(&Unit) -> &[String], gap: Duration) -> Vec<bool> {
    let mut newest: HashMap<&str, SystemTime> = HashMap::new();
    for unit in units {
        for key in keys(unit) {
            let known = newest.entry(key).or_insert(unit.built);
            *known = (*known).max(unit.built);
        }
    }
    units
        .iter()
        .map(|unit| {
            keys(unit).iter().any(|key| {
                newest[key.as_str()]
                    .duration_since(unit.built)
                    .is_ok_and(|later| later >= gap)
            })
        })
        .collect()
}

// Which of `units` the `live` ones link, directly or through others. A build of
// a platform links some of another profile, such as its macros. The date of a
// build is not that of its last use, so without this a library that stays the
// same for a day would go while its project is at work.
fn needed(units: &[Unit], live: impl Fn(usize) -> bool) -> Vec<bool> {
    let mut by_print: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, unit) in units.iter().enumerate() {
        for print in &unit.prints {
            by_print.entry(*print).or_default().push(index);
        }
    }
    let mut needed: Vec<bool> = (0..units.len()).map(live).collect();
    let mut open: Vec<usize> = (0..units.len()).filter(|index| needed[*index]).collect();
    while let Some(index) = open.pop() {
        for link in &units[index].links {
            for &linked in by_print.get(link).into_iter().flatten() {
                if !std::mem::replace(&mut needed[linked], true) {
                    open.push(linked);
                }
            }
        }
    }
    needed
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
    // The folders around the moved ones keep their dates: a delete is no work
    // in a worktree.
    let _date = ParentDate::keep(&target.join(SET_ASIDE));
    let _locks = wait_for_lock(target, patience)
        .ok_or_else(|| "it stays, a build runs in it all the time".to_owned())?;
    let old = find(target, now);
    let mut aside = Aside::open(target).map_err(failed)?;
    for path in &old.paths {
        if in_use(path, processes) {
            continue;
        }
        let _date = ParentDate::keep(path);
        aside.take(path).map_err(failed)?;
    }
    Ok(aside.path)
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
        let links = [1_000 + hash];
        build_of(profile, package, hash, (features, 1), &links, hours)
    }

    // The same for the source at the place with the number `source`. It links the
    // builds `links`, each by its hash.
    fn build_of(
        profile: &Path,
        package: &str,
        hash: u64,
        (features, source): (&str, u64),
        links: &[u64],
        hours: u64,
    ) -> PathBuf {
        let path = profile.join(format!("build/{package}/{hash:016x}"));
        let records = path.join("fingerprint");
        fs::create_dir_all(&records).unwrap();
        fs::create_dir_all(path.join("out")).unwrap();
        fs::write(path.join("out/lib.rlib"), vec![1; 100_000]).unwrap();
        let links: Vec<String> = links
            .iter()
            .map(|link| format!(r#"[7,"dep",false,{link}]"#))
            .collect();
        let json = format!(
            r#"{{"rustc":{hash},"features":"{features}","deps":[{}],"path":{source}}}"#,
            links.join(",")
        );
        fs::write(records.join("lib-a.json"), json).unwrap();
        fs::write(records.join("lib-a"), format!("{:016x}", hash.swap_bytes())).unwrap();
        fs::write(records.join("invoked.timestamp"), b"").unwrap();
        for file in ["lib-a.json", "lib-a", "invoked.timestamp"] {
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
    fn a_build_of_another_copy_goes_after_a_day() {
        let target = folder("copies");
        crate::rules::tests::cargo_output(&target);
        let debug = target.join("debug");
        let copy = |package: &str, hash: u64, source: u64, links: &[u64], hours: u64| {
            build_of(&debug, package, hash, ("a", source), links, hours)
        };
        let old = [copy("net", 1, 10, &[], 26), copy("ui", 2, 10, &[1], 26)];
        copy("net", 3, 20, &[], 1);
        copy("ui", 4, 20, &[3], 1);
        // Two copies at work on the same day.
        copy("wire", 5, 10, &[], 24);
        copy("wire", 6, 20, &[], 1);
        // Another feature set is not the same crate.
        build_of(&debug, "net", 7, ("b", 10), &[], 80);
        let found = find(&target, SystemTime::now());
        assert_eq!((found.paths, found.replaced), (old.to_vec(), 2));
        fs::remove_dir_all(&target).unwrap();
    }

    #[test]
    fn a_build_that_a_live_one_links_stays() {
        let target = folder("linked");
        crate::rules::tests::cargo_output(&target);
        let debug = target.join("debug");
        let phone = target.join("aarch64-linux-android/release");
        let copy = |profile: &Path, package: &str, hash: u64, source: u64, links: &[u64], hours| {
            build_of(profile, package, hash, ("a", source), links, hours)
        };
        // Two versions of a crate under one program, one through another crate.
        copy(&debug, "flags", 1, 10, &[], 90);
        copy(&debug, "flags", 2, 20, &[], 30);
        copy(&debug, "mid", 3, 10, &[1], 90);
        copy(&debug, "app", 4, 10, &[2, 3], 1);
        // A macro that the build of a phone links from another profile.
        copy(&debug, "macros", 5, 10, &[], 90);
        copy(&debug, "macros", 6, 20, &[], 1);
        copy(&phone, "app", 7, 10, &[5], 2);
        // A replaced build of today links this one. Nothing else does.
        let dead = copy(&debug, "net", 8, 10, &[], 60);
        copy(&debug, "net", 9, 20, &[], 1);
        let replaced = copy(&debug, "tool", 10, 10, &[8], 9);
        copy(&debug, "tool", 11, 10, &[9], 1);
        // The same crate with new dependencies, which a build of today links.
        copy(&debug, "core", 12, 10, &[], 9);
        copy(&debug, "core", 13, 10, &[], 1);
        copy(&debug, "test", 14, 10, &[12], 8);
        let old = find(&target, SystemTime::now());
        assert_eq!(old.paths, [dead, replaced]);
        fs::remove_dir_all(&target).unwrap();
    }

    // Builds the crate `app` of the project `copy` into the folder `target` with the Cargo of this
    // test and returns what Cargo compiled.
    fn compiled(copy: &Path, target: &Path) -> Vec<String> {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let result = std::process::Command::new(cargo)
            .args(["build", "--offline", "--color", "never"])
            .current_dir(copy.join("app"))
            .env("CARGO_TARGET_DIR", target)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&result.stderr).into_owned();
        assert!(result.status.success(), "{text}");
        text.lines()
            .filter_map(|line| line.trim().strip_prefix("Compiling "))
            .filter_map(|line| line.split(' ').next().map(str::to_owned))
            .collect()
    }

    #[test]
    fn cargo_compiles_nothing_again_in_a_live_copy() {
        let root = folder("cargo");
        let target = root.join("target");
        // Cargo records a place outside the workspace in full, so each copy of `low`
        // is another crate.
        let copies = ["live", "other", "idle"].map(|name| root.join(name));
        for copy in &copies {
            for (package, links, code) in [
                ("low", "", "pub fn low() {}"),
                (
                    "app",
                    "low = { path = \"../low\" }",
                    "pub fn app() { low::low() }",
                ),
            ] {
                let package_folder = copy.join(package);
                fs::create_dir_all(package_folder.join("src")).unwrap();
                let text = format!(
                    "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\n\
                     edition = \"2024\"\n[dependencies]\n{links}\n"
                );
                fs::write(package_folder.join("Cargo.toml"), text).unwrap();
                fs::write(package_folder.join("src/lib.rs"), code).unwrap();
                date(&package_folder.join("src/lib.rs"), 50);
            }
        }
        let [live, other, idle] = &copies;
        let all = ["low", "app"];
        let builds = |package: &str| fsutil::subdirs(&target.join("debug/build").join(package));
        let age = |build: &Path| {
            let records = build.join("fingerprint");
            for record in fsutil::entries(&records).1 {
                date(&record, 30);
            }
            date(&records, 30);
        };
        // The idle copy built both crates a day ago. The live one built only
        // the upper one since then.
        assert_eq!(compiled(idle, &target), all);
        let of_idle = all.map(|package| builds(package).remove(0));
        of_idle.iter().for_each(|build| age(build));
        assert_eq!(compiled(live, &target), all);
        let mut of_live = builds("low");
        of_live.retain(|build| *build != of_idle[0]);
        age(&of_live[0]);
        assert_eq!(compiled(other, &target), all);

        let now = SystemTime::now();
        let mut old = find(&target, now).paths;
        old.sort();
        assert_eq!(old, [of_idle[1].clone(), of_idle[0].clone()]);
        let aside = set_aside(&target, &[], now).unwrap();
        fs::remove_dir_all(&aside).unwrap();
        assert!(compiled(live, &target).is_empty());
        assert!(compiled(other, &target).is_empty());
        assert_eq!(compiled(idle, &target), all);
        fs::remove_dir_all(&root).unwrap();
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
