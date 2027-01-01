//! Deletes items. A delete goes on past an entry it can't remove: it
//! removes all it can, then names what stayed.

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::build_folder::{self, Aside};
use crate::checkout::{self, Kind};
use crate::disks;
use crate::files;
use crate::fsutil;
use crate::model::{Action, Item, Stamp};
use crate::old_builds;
use crate::patch;
use crate::rules;
use crate::system;

/// What a delete did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    /// The bytes that the disk got back.
    pub freed: u64,
    /// The items that are gone in full.
    pub deleted: usize,
    /// One line for each item that is not gone in full.
    pub errors: Vec<String>,
    /// The patches with the work of the deleted checkouts.
    pub saved: Vec<PathBuf>,
}

/// Where a running delete is, for the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// The item that is being deleted, counted from 1.
    pub item: usize,
    pub items: usize,
    pub label: String,
    /// The bytes freed so far, the items before this one included.
    pub freed: u64,
    /// The bytes of the files removed so far, counted as the scan counts
    /// them: APFS clones in full. `passed` of `total` is done.
    pub passed: u64,
    /// The bytes of all items, as the last scan measured them.
    pub total: u64,
    /// The files and folders removed so far.
    pub entries: u64,
}

/// Deletes `items` one after another. An item that fails leaves an error
/// and the next item still runs. Work without a copy goes to the folder
/// `patches` first. `report` hears of each removed entry.
pub fn nuke(items: &[Item], patches: &Path, report: &mut dyn FnMut(&Progress)) -> Outcome {
    let mut outcome = Outcome::default();
    let mut progress = Progress {
        items: items.len(),
        total: items.iter().map(|item| item.bytes).sum(),
        ..Progress::default()
    };
    for (index, item) in items.iter().enumerate() {
        progress.item = index + 1;
        progress.label = item.label.clone();
        report(&progress);
        let before = progress.freed;
        let failures = run(item, patches, &mut outcome.saved, &mut progress, report);
        if matches!(item.action, Action::Run(_) | Action::Stop { .. }) && failures.is_empty() {
            progress.freed += item.bytes;
            progress.passed += item.bytes;
        }
        outcome.freed += progress.freed - before;
        if failures.is_empty() {
            outcome.deleted += 1;
        } else {
            outcome.errors.push(describe(&item.label, &failures));
        }
        report(&progress);
    }
    outcome
}

// One line for an item with `failures`: the first failure in full and how
// many more there are.
fn describe(label: &str, failures: &[String]) -> String {
    match failures {
        [] => format!("{label}: no error"),
        [only] => format!("{label}: {only}"),
        [first, rest @ ..] => format!("{label}: {first}, and {} more", rest.len()),
    }
}

// Runs the action of `item` and returns what failed. Every path of the
// action is tried. The new patches in the folder `patches` join `saved`.
fn run(
    item: &Item,
    patches: &Path,
    saved: &mut Vec<PathBuf>,
    progress: &mut Progress,
    report: &mut dyn FnMut(&Progress),
) -> Vec<String> {
    let mut failures = Vec::new();
    let action = &item.action;
    match action {
        Action::Remove(paths) => {
            for path in paths {
                remove(path, progress, report, &mut failures);
            }
        }
        Action::RemoveWorktree { path } | Action::RemoveClone { path, .. } => {
            let kept = match action {
                Action::RemoveClone { kept, .. } => Some(kept.as_path()),
                _ => None,
            };
            if let Some(kept) = kept
                && !still_there(kept, path.join(".git").exists())
            {
                failures.push(format!("{} is gone", fsutil::tilde(kept)));
                return failures;
            }
            // Other deletes can run for minutes between the scan and here.
            let repositories = fsutil::measure(path).repositories;
            let review = checkout::review(path, &repositories, kept);
            if let Some(reason) = &review.blocker {
                failures.push(format!("it stays, {reason}"));
                return failures;
            }
            // The guard comes before the patches: no patch of a folder that
            // can't go.
            if let Err(error) = guard(path) {
                failures.push(error);
                return failures;
            }
            if !review.unsaved.is_empty() {
                // The person did not see this work in the window.
                if !item.saves {
                    failures.push(format!("it stays, {}", review.reasons()));
                    return failures;
                }
                match patch::save(path, &review.unsaved, patches) {
                    Ok(files) => saved.extend(files),
                    Err(error) => {
                        failures.push(format!("it stays, {error}"));
                        return failures;
                    }
                }
                if checkout::review(path, &repositories, kept) != review {
                    failures.push("it stays, it changed during the save".to_owned());
                    return failures;
                }
            }
            let trees: Vec<(PathBuf, PathBuf)> = repositories
                .into_iter()
                .filter_map(|tree| match checkout::kind(&tree)? {
                    Kind::Worktree { repo, .. } => Some((tree, repo)),
                    Kind::Clone | Kind::Bare => None,
                })
                .collect();
            remove(path, progress, report, &mut failures);
            // Only the records of the worktrees that went. `git worktree
            // prune` would also drop those on a disk that is not mounted.
            for (tree, repo) in trees {
                if tree.exists() || !repo.exists() {
                    continue;
                }
                let folder = tree.to_string_lossy();
                if checkout::git(&repo, &["worktree", "remove", &folder]).is_none() {
                    log::warn!("cransweep: git keeps the record of {folder}");
                }
            }
        }
        Action::RemoveBuild { folder, .. } | Action::RemoveBeside { folder, .. } => {
            remove_build(item, folder, progress, report, &mut failures);
        }
        Action::RemoveOldBuilds { path } => {
            // It can go as a whole between the scan and here.
            if fs::symlink_metadata(path).is_err() {
                return failures;
            }
            // The folder can be another one now.
            let aside = guard(path).and_then(|()| {
                if !old_builds::is_target(path) {
                    return Err("it stays, it is no build folder of Cargo".to_owned());
                }
                let now = SystemTime::now();
                old_builds::set_aside(path, &system::processes(now), now)
            });
            match aside {
                Ok(aside) => clear(&aside, progress, report, &mut failures),
                Err(error) => failures.push(error),
            }
        }
        Action::RemoveFile { path, seen } => {
            let result = guard_file(path).and_then(|()| remove_file(path, seen, progress, report));
            failures.extend(result.err());
        }
        Action::Stop { pid, started } => failures.extend(stop(*pid, *started).err()),
        Action::Run(command) => {
            let Some((program, args)) = command.split_first() else {
                failures.push("empty command".to_owned());
                return failures;
            };
            match Command::new(program).args(args).output() {
                Ok(result) if result.status.success() => {}
                Ok(result) => {
                    let stderr = String::from_utf8_lossy(&result.stderr);
                    failures.push(format!(
                        "{} failed: {}",
                        command.join(" "),
                        stderr.lines().last().unwrap_or("no message")
                    ));
                }
                Err(error) => failures.push(format!("{program} did not start: {error}")),
            }
        }
    }
    failures
}

// How long a program can take to quit: it can save its work first.
const QUIT_TAKES: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });

// Asks the program `pid` to quit and waits until it is gone. Its start tells
// it from a later program with the same number. Nothing forces it: a program
// that does not quit can still save what it holds.
fn stop(pid: u32, started: u64) -> Result<(), String> {
    let runs = || system::started(pid) == Some(started);
    let number = libc::pid_t::try_from(pid)
        .ok()
        .filter(|number| *number > 1 && pid != std::process::id())
        .ok_or("it stays, Cransweep does not stop it")?;
    if !runs() {
        return Ok(());
    }
    // SAFETY: the call takes two numbers. A positive one names one process.
    if unsafe { libc::kill(number, libc::SIGTERM) } != 0 {
        let error = io::Error::last_os_error();
        return if runs() {
            Err(format!("it did not quit: {error}"))
        } else {
            Ok(())
        };
    }
    let asked = Instant::now();
    while runs() {
        if asked.elapsed() >= QUIT_TAKES {
            return Err(format!(
                "it did not quit. In a terminal, kill -9 {pid} ends it without a save"
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

// How long a build that started after the scan can keep its folder.
const BUILD_ENDS: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
// How often the delete of a folder starts again when a program makes new files
// in it.
const TRIES: usize = 5;

// Deletes the output in the build folder `folder`, or an entry beside it. What
// goes moves aside first, so a build that starts meanwhile finds an empty folder
// and not half of the old one. When the person forced the delete, it does not
// wait for a build that runs.
fn remove_build(
    item: &Item,
    folder: &Path,
    progress: &mut Progress,
    report: &mut dyn FnMut(&Progress),
    failures: &mut Vec<String>,
) {
    // It can go as a whole between the scan and here.
    if fs::symlink_metadata(folder).is_err() {
        return;
    }
    if let Err(error) = guard(folder).or_else(|_| guard_build(folder)) {
        failures.push(error);
        return;
    }
    if rules::build_output(folder).is_none() {
        failures.push("it stays, it is no build folder any more".to_owned());
        return;
    }
    let output = matches!(item.action, Action::RemoveBuild { .. });
    let forced = item.in_use.is_some();
    let start = Instant::now();
    let locks = loop {
        // A build has nothing to do with what lies beside its output.
        if !output {
            break Vec::new();
        }
        let (locks, running) = build_folder::free_locks(folder);
        if !running || forced {
            break locks;
        }
        drop(locks);
        if start.elapsed() >= BUILD_ENDS {
            failures.push("it stays, a build runs in it".to_owned());
            return;
        }
        thread::sleep(Duration::from_millis(100));
    };
    make_writable(folder);
    let (going, whole) = match &item.action {
        Action::RemoveBuild { parts, .. } => (
            build_folder::output(folder, parts),
            parts.iter().any(|part| part == folder),
        ),
        Action::RemoveBeside { paths, .. } => (paths.clone(), false),
        _ => return,
    };
    // A folder that stays keeps its date.
    let _date = ParentDate::keep(&folder.join(build_folder::SET_ASIDE));
    let mut stuck = Vec::new();
    // Without a place inside the folder, such as on a full disk, each entry goes
    // where it is.
    let aside = Aside::open(folder).ok().map(|mut aside| {
        for path in &going {
            let moved = fix_and_retry(path, folder, || {
                aside.take(path).inspect_err(|_| make_writable(path))
            });
            if moved.is_err() {
                stuck.push(path.clone());
            }
        }
        aside.path
    });
    drop(locks);
    if aside.is_none() {
        stuck = going;
    }
    for path in stuck.iter().chain(&aside) {
        clear_all(path, progress, report, failures);
    }
    // Only the lock files and the small files are left. A build that runs still
    // needs the first ones, and a new build can have put its output there.
    let (_locks, running) = build_folder::free_locks(folder);
    if whole && !running && build_folder::output(folder, &[folder.to_path_buf()]).is_empty() {
        clear(folder, progress, report, failures);
    }
}

// `clear`, also when a program that works below `root` makes new files there.
fn clear_all(
    root: &Path,
    progress: &mut Progress,
    report: &mut dyn FnMut(&Progress),
    failures: &mut Vec<String>,
) {
    let before = failures.len();
    for _ in 0..TRIES {
        clear(root, progress, report, failures);
        if failures.len() > before || fs::symlink_metadata(root).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
    failures.push(format!("a program still writes to {}", fsutil::tilde(root)));
}

// Deletes the file `path` of the person when it is the one that `seen`
// describes. A lock, such as that of Finder, says that the file must stay, so
// it stays.
fn remove_file(
    path: &Path,
    seen: &Stamp,
    progress: &mut Progress,
    report: &mut dyn FnMut(&Progress),
) -> Result<(), String> {
    let failed = |error: io::Error| format!("{}: {error}", fsutil::tilde(path));
    let meta = fs::symlink_metadata(path).map_err(failed)?;
    if !meta.is_file() || Stamp::of(&meta) != *seen {
        return Err("it stays, it changed after the scan".to_owned());
    }
    let freed = fsutil::freed_by_delete(path, &meta);
    let _date = ParentDate::keep(path);
    fs::remove_file(path).map_err(failed)?;
    progress.freed += freed;
    progress.passed += meta.blocks() * 512;
    progress.entries += 1;
    report(progress);
    Ok(())
}

// Deletes `root` with everything under it, after the guard below.
fn remove(
    root: &Path,
    progress: &mut Progress,
    report: &mut dyn FnMut(&Progress),
    failures: &mut Vec<String>,
) {
    if let Err(error) = guard(root) {
        failures.push(error);
        return;
    }
    clear(root, progress, report, failures);
}

// Deletes `root` with everything under it. The caller asked a guard. An entry
// that can't be removed goes into `failures` and the rest still goes. A
// folder without write or read permission inside `root` gets it first; a
// file locked by its owner gets unlocked. The files of a
// disk that is mounted at `root` or inside it stay.
fn clear(
    root: &Path,
    progress: &mut Progress,
    report: &mut dyn FnMut(&Progress),
    failures: &mut Vec<String>,
) {
    let meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            failures.push(format!("{}: {error}", fsutil::tilde(root)));
            return;
        }
    };
    let _date = ParentDate::keep(root);
    let mut removed = |meta: &fs::Metadata, freed: u64, progress: &mut Progress| {
        progress.freed += freed;
        // The last name of a file with several counts.
        if meta.is_dir() || meta.nlink() == 1 {
            progress.passed += meta.blocks() * 512;
        }
        progress.entries += 1;
        report(progress);
    };
    if !meta.is_dir() {
        let freed = fsutil::freed_by_delete(root, &meta);
        match fix_and_retry(root, root, || fs::remove_file(root)) {
            Ok(()) => removed(&meta, freed, progress),
            Err(error) => failures.push(format!("{}: {error}", fsutil::tilde(root))),
        }
        return;
    }
    // Folders are removed after their contents: a folder goes back on the
    // stack, marked, before its subfolders.
    if fsutil::is_mount(root, &meta) {
        failures.push(mounted(root));
        return;
    }
    let device = meta.dev();
    let mut stack = vec![(root.to_path_buf(), meta, false)];
    while let Some((dir, dir_meta, emptied)) = stack.pop() {
        if emptied {
            match fix_and_retry(&dir, root, || fs::remove_dir(&dir)) {
                Ok(()) => removed(&dir_meta, dir_meta.blocks() * 512, progress),
                // A folder with an entry that stayed: that entry is the error.
                Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                Err(error) => failures.push(format!("{}: {error}", fsutil::tilde(&dir))),
            }
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                make_writable(&dir);
                match fs::read_dir(&dir) {
                    Ok(entries) => entries,
                    Err(error) => {
                        failures.push(format!("{}: {error}", fsutil::tilde(&dir)));
                        continue;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                failures.push(format!("{}: {error}", fsutil::tilde(&dir)));
                continue;
            }
        };
        stack.push((dir.clone(), dir_meta, true));
        // Cargo trusts an unpacked crate that has this marker. It goes
        // first, so Cargo unpacks the crate again when part of it stays.
        let marker = dir.join(CARGO_MARKER);
        if let Ok(meta) = fs::symlink_metadata(&marker) {
            let freed = fsutil::freed_by_delete(&marker, &meta);
            match fix_and_retry(&marker, root, || fs::remove_file(&marker)) {
                Ok(()) => removed(&meta, freed, progress),
                Err(error) => failures.push(format!("{}: {error}", fsutil::tilde(&marker))),
            }
        }
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    failures.push(format!("{}: {error}", fsutil::tilde(&dir)));
                    continue;
                }
            };
            let path = entry.path();
            if entry.file_name() == CARGO_MARKER {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.dev() != device || (meta.is_dir() && system::hidden_mount(&path)) {
                failures.push(mounted(&path));
                continue;
            }
            if meta.is_dir() {
                stack.push((path, meta, false));
                continue;
            }
            let freed = fsutil::freed_by_delete(&path, &meta);
            match fix_and_retry(&path, root, || fs::remove_file(&path)) {
                Ok(()) => removed(&meta, freed, progress),
                Err(error) => failures.push(format!("{}: {error}", fsutil::tilde(&path))),
            }
        }
    }
}

// A delete changes the date of the folder around the deleted one. That is no
// work in the folder: a worktree whose build folder went must not look new.
// Gives the folder its date back at the end of the delete.
pub(crate) struct ParentDate {
    folder: PathBuf,
    modified: SystemTime,
}

impl ParentDate {
    pub(crate) fn keep(path: &Path) -> Option<Self> {
        let folder = path.parent()?.to_path_buf();
        let modified = fs::metadata(&folder).ok()?.modified().ok()?;
        Some(Self { folder, modified })
    }
}

impl Drop for ParentDate {
    fn drop(&mut self) {
        let _ = fs::File::open(&self.folder).and_then(|folder| folder.set_modified(self.modified));
    }
}

fn mounted(path: &Path) -> String {
    format!("another disk is mounted at {}", fsutil::tilde(path))
}

const CARGO_MARKER: &str = ".cargo-ok";

// Runs `op` on `path`. When the system refuses it, the folder that holds
// `path` gets write permission and `path` loses the lock of its owner,
// then `op` runs once more. Folders outside `root` are never changed. An
// entry that is already gone counts as removed.
fn fix_and_retry(
    path: &Path,
    root: &Path,
    mut op: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let error = match op() {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => error,
    };
    if error.kind() != io::ErrorKind::PermissionDenied {
        return Err(error);
    }
    if let Some(parent) = path.parent()
        && parent.starts_with(root)
    {
        make_writable(parent);
        system::unlock(parent);
    }
    system::unlock(path);
    match op() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

// Gives the owner read, write and search permission on `dir`.
fn make_writable(dir: &Path) {
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.is_dir()
        && meta.permissions().mode() & 0o700 != 0o700
    {
        let mut permissions = meta.permissions();
        permissions.set_mode(meta.permissions().mode() | 0o700);
        let _ = fs::set_permissions(dir, permissions);
    }
}

// Whether the other clone or copy is where the scan saw it.
fn still_there(kept: &Path, clone: bool) -> bool {
    if clone {
        kept.join(".git").is_dir()
    } else {
        fs::read_dir(kept).is_ok_and(|mut entries| entries.next().is_some())
    }
}

/// Refuses a path that is not deep inside the home folder or the per-user
/// temporary folders, so a wrong rule can't delete a whole folder tree:
/// three levels below home, two inside a hidden folder of home, the entries of
/// the shared temporary folder and those of the scratch folder of Claude Code
/// in it. On a Mac that is also four levels below /private/var/folders. The scratch folder itself and the folders in
/// it that hold sessions never go whole. The folder with the patches never
/// goes, nor does a part of it.
pub fn guard(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    if path.components().any(|part| part.as_os_str() == "..") {
        return Err(format!("{} has a parent step", path.display()));
    }
    if path.starts_with(patch::folder()) {
        return Err(format!(
            "{} holds saved work",
            fsutil::tilde(&patch::folder())
        ));
    }
    let home = fsutil::home();
    let depth = |base: &Path| {
        path.strip_prefix(base)
            .map(|rest| rest.components().count())
    };
    let allowed = match depth(&home) {
        // Two levels down only inside a hidden tool folder such as ~/.npm;
        // ~/Library/Caches, ~/.cache or ~/develop/projects never go whole.
        Ok(2) => path
            .strip_prefix(&home)
            .ok()
            .and_then(|rest| rest.components().next())
            .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('.')),
        Ok(below_home) => below_home >= 3,
        Err(_) => match depth(&fsutil::claude_scratch()) {
            Ok(1) => !fsutil::holds_sessions(&fsutil::name(path), &home),
            Ok(below) => below >= 2,
            Err(_) => system::in_temp(path),
        },
    };
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "{} is outside the folders Cransweep cleans",
            path.display()
        ))
    }
}

/// Refuses a path that no walk for big files could have found: one outside
/// the home folder and the attached disks, in the data of an app, in a git
/// repository or in the folder with the patches. A link on the way to the
/// file could lead anywhere, so it is refused too.
pub fn guard_file(path: &Path) -> Result<(), String> {
    let home = fsutil::home();
    let disks = if path.starts_with(&home) {
        Vec::new()
    } else {
        disks::holding(path)
    };
    let plain = path.is_absolute() && path.components().all(|part| part.as_os_str() != "..");
    if plain && files::in_reach(path, &home, &disks) {
        Ok(())
    } else {
        Err(format!(
            "{} is outside the folders where Cransweep looks for big files",
            path.display()
        ))
    }
}

/// Refuses a path that is no build folder on an attached disk now. A folder on
/// a disk goes only this way: `guard` allows none.
pub fn guard_build(path: &Path) -> Result<(), String> {
    let plain = path.is_absolute() && path.components().all(|part| part.as_os_str() != "..");
    if plain && files::build_in_reach(path, &fsutil::home(), &disks::holding(path)) {
        Ok(())
    } else {
        Err(format!(
            "{} is no build folder on an attached disk",
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // No test here has work to save, so nothing reaches this folder.
    fn nuke(items: &[Item], report: &mut dyn FnMut(&Progress)) -> Outcome {
        let patches = Path::new("/private/var/empty/unmerged");
        let outcome = super::nuke(items, patches, report);
        assert_eq!(outcome.saved, Vec::<PathBuf>::new());
        outcome
    }

    #[test]
    fn guard_refuses_shallow_and_outside_paths() {
        let home = fsutil::home();
        assert!(guard(&home).is_err());
        assert!(guard(&home.join("develop")).is_err());
        assert!(guard(Path::new("/")).is_err());
        assert!(guard(Path::new("/Applications/Xcode.app")).is_err());
        assert!(guard(&home.join("develop/projects/x/target")).is_ok());
        assert!(guard(&home.join("develop/projects")).is_err());
        assert!(guard(&home.join("Library/Caches")).is_err());
        assert!(guard(&home.join("Library/Caches/JetBrains")).is_ok());
        assert!(guard(&home.join(".cache")).is_err());
        assert!(guard(&home.join(".npm/_cacache")).is_ok());
        assert!(guard(&home.join("actions-runner-app/_work")).is_err());
        assert!(guard(&home.join("actions-runner-app/_work/app")).is_ok());
        assert!(guard(&home.join("develop/../develop/x")).is_err());
        assert!(guard(&home.join("unmerged/app/copy")).is_err());
        let scratch = fsutil::claude_scratch();
        assert!(guard(&scratch.join("s/123")).is_ok());
        assert!(guard(&scratch.join("tabin")).is_ok());
        assert!(guard(&scratch.join("s")).is_err());
        assert!(guard(&scratch.join(fsutil::name(&home))).is_err());
        assert!(guard(&scratch.join("-Users-me-projects-app")).is_err());
        assert!(guard(&scratch).is_err());
        assert!(guard(&Path::new(system::SHARED_TEMP).join("other")).is_ok());
        assert!(guard(Path::new(system::SHARED_TEMP)).is_err());
        assert!(guard(Path::new("/tmp")).is_err());
        let of_this_system = [
            (
                "/private/var/folders/lk/abc/X/com.google.Chrome.code_sign_clone/c1",
                "macos",
            ),
            ("/private/tmp/other", "macos"),
            ("/tmp/other", "linux"),
            ("/var/tmp/other", "linux"),
            ("/private/var/folders/lk/abc", "none"),
            ("/var/tmp", "none"),
            ("/var/log/journal/x", "none"),
            ("/media/Stick/code/app/target", "none"),
        ];
        for (path, system) in of_this_system {
            let allowed = system == std::env::consts::OS;
            assert_eq!(guard(Path::new(path)).is_ok(), allowed, "{path}");
        }
    }

    // A fresh folder under the per-user temporary folder, which the guard
    // allows.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cransweep-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn item(action: Action) -> Item {
        Item::new("test", "key", "test item", action)
    }

    #[test]
    fn the_guard_of_files_refuses_the_data_of_apps_and_links() {
        let home = fsutil::home();
        assert!(guard_file(&home.join("film.mov")).is_ok());
        assert!(guard_file(&home).is_err());
        let of_apps = if cfg!(target_os = "macos") {
            "Library/film.mov"
        } else {
            ".config/film.mov"
        };
        assert!(guard_file(&home.join(of_apps)).is_err());
        assert!(guard_file(&home.join("../film.mov")).is_err());
        assert!(guard_file(Path::new("film.mov")).is_err());
        assert!(guard_file(Path::new("/Applications/film.mov")).is_err());
        assert!(guard_file(Path::new("/private/tmp/film.mov")).is_err());
        let dir = scratch("guard-link");
        std::os::unix::fs::symlink(&home, dir.join("home")).unwrap();
        assert!(guard_file(&dir.join("home/film.mov")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_the_file_that_the_scan_saw_goes() {
        let dir = scratch("one-file");
        let file = dir.join("film.mov");
        fs::write(&file, vec![1; 100_000]).unwrap();
        let mut progress = Progress::default();
        let mut remove = |seen: &Stamp| super::remove_file(&file, seen, &mut progress, &mut |_| {});
        let seen = Stamp::of(&fs::metadata(&file).unwrap());
        // Another file came to the same path.
        fs::rename(&file, dir.join("first.mov")).unwrap();
        fs::write(&file, vec![2; 100_000]).unwrap();
        let stays = Err("it stays, it changed after the scan".to_owned());
        assert_eq!(remove(&seen), stays);
        // A lock of Finder holds. Only root can lock a file on Linux.
        if cfg!(target_os = "macos") {
            let lock = |flag: &str| {
                let status = Command::new("chflags").arg(flag).arg(&file).status();
                assert!(status.unwrap().success());
            };
            lock("uchg");
            let now = Stamp::of(&fs::metadata(&file).unwrap());
            assert!(remove(&now).unwrap_err().contains("not permitted"));
            assert!(file.exists());
            lock("nouchg");
        }
        let now = Stamp::of(&fs::metadata(&file).unwrap());
        assert_eq!(remove(&now), Ok(()));
        assert!(!file.exists() && dir.join("first.mov").exists());
        // A link is no file of the scan.
        std::os::unix::fs::symlink(dir.join("first.mov"), &file).unwrap();
        let target = Stamp::of(&fs::metadata(&file).unwrap());
        assert_eq!(remove(&target), stays);
        assert_eq!((progress.freed, progress.entries), (102_400, 1));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_deletes_folders_and_files() {
        let dir = scratch("remove");
        let folder = dir.join("target/debug");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("app"), b"binary").unwrap();
        let file = dir.join("cache.bin");
        fs::write(&file, b"cache").unwrap();
        let outcome = nuke(
            &[item(Action::Remove(vec![dir.join("target"), file.clone()]))],
            &mut |_| {},
        );
        assert_eq!(outcome.deleted, 1, "{:?}", outcome.errors);
        assert!(!dir.join("target").exists());
        assert!(!file.exists());
        assert!(dir.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_worktree_removes_its_record_only() {
        let dir = scratch("worktree");
        let repo = dir.join("repo");
        let tree = dir.join("tree");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(["-c", "core.fsmonitor=false"])
                .args(["-c", "commit.gpgsign=false", "-C"])
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(status.status.success(), "git {args:?}: {status:?}");
            String::from_utf8_lossy(&status.stdout).into_owned()
        };
        fs::create_dir_all(&repo).unwrap();
        git(&["init", "-q"]);
        fs::write(repo.join("a.txt"), b"a").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "a"]);
        git(&["worktree", "add", "-q", tree.to_str().unwrap()]);
        // A worktree on a disk that is not mounted has no folder now.
        let away = dir.join("away");
        git(&["worktree", "add", "-q", away.to_str().unwrap()]);
        fs::rename(&away, dir.join("unmounted")).unwrap();
        assert_eq!(git(&["worktree", "list"]).lines().count(), 3);
        let outcome = nuke(
            &[item(Action::RemoveWorktree { path: tree.clone() })],
            &mut |_| {},
        );
        assert_eq!(outcome.deleted, 1, "{:?}", outcome.errors);
        assert!(!tree.exists());
        let left = git(&["worktree", "list"]);
        assert_eq!(left.lines().count(), 2, "{left}");
        assert!(left.contains("away"), "{left}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_worktree_with_new_work_stays() {
        let fixture = checkout::tests::Fixture::new("nuke-worktree");
        let tree = fixture.worktree("late");
        fs::write(tree.join("late.rs"), b"written after the scan").unwrap();
        let outcome = nuke(
            &[item(Action::RemoveWorktree { path: tree.clone() })],
            &mut |_| {},
        );
        assert_eq!(outcome.deleted, 0);
        assert_eq!(outcome.freed, 0);
        assert!(outcome.errors[0].contains("1 file is not committed"));
        assert!(tree.join("late.rs").exists());
    }

    #[test]
    fn a_clone_goes_only_while_the_other_one_exists() {
        let fixture = checkout::tests::Fixture::new("nuke-clone");
        let copy = fixture.root.join("code/copy");
        let origin = fixture.root.join("origin.git");
        checkout::tests::run(
            &fixture.root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                copy.to_str().unwrap(),
            ],
        );
        let delete = |kept: &Path| {
            nuke(
                &[item(Action::RemoveClone {
                    path: copy.clone(),
                    kept: kept.to_path_buf(),
                })],
                &mut |_| {},
            )
        };
        assert_eq!(delete(&fixture.root.join("code/none")).deleted, 0);
        assert!(copy.exists());
        let outcome = delete(&fixture.repo);
        assert_eq!(outcome.deleted, 1, "{:?}", outcome.errors);
        assert!(!copy.exists());
        assert!(fixture.repo.join("Cargo.toml").exists());
    }

    #[test]
    fn a_copy_goes_only_while_the_other_one_exists() {
        let dir = scratch("copy");
        let (copy, kept) = (dir.join("out/copy"), dir.join("out/kept"));
        fs::create_dir_all(&copy).unwrap();
        fs::write(copy.join("main.rs"), b"fn main() {}").unwrap();
        let delete = || {
            nuke(
                &[item(Action::RemoveClone {
                    path: copy.clone(),
                    kept: kept.clone(),
                })],
                &mut |_| {},
            )
        };
        assert_eq!(delete().deleted, 0);
        fs::create_dir_all(&kept).unwrap();
        assert_eq!(delete().deleted, 0);
        assert!(copy.join("main.rs").exists());
        fs::write(kept.join("main.rs"), b"fn main() {}").unwrap();
        assert_eq!(delete().deleted, 1);
        assert!(!copy.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    // A bind mount keeps the device number, so only its folder tells it. The
    // test starts itself again in a namespace where it may mount.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mounted_folder_keeps_its_files() {
        const DIR: &str = "CRANSWEEP_TEST_MOUNT";
        const SCRIPT: &str = "mount --bind \"$1\" \"$2\" && exec \"$3\" --exact \
                              nuke::tests::a_mounted_folder_keeps_its_files";
        if let Some(dir) = std::env::var_os(DIR).map(PathBuf::from) {
            let folder = dir.join("session");
            let volume = folder.join("deep/volume");
            assert_eq!(
                fs::metadata(&volume).unwrap().dev(),
                fs::metadata(&folder).unwrap().dev()
            );
            assert_eq!(fsutil::measure(&folder).mount, Some(volume.clone()));
            let paths = vec![folder.clone(), volume.clone()];
            let outcome = nuke(&[item(Action::Remove(paths))], &mut |_| {});
            assert!(volume.join("photo").exists(), "the delete went into it");
            assert!(!folder.join("file").exists());
            assert_eq!(outcome.deleted, 0);
            assert!(outcome.errors[0].contains("another disk is mounted"));
            return;
        }
        let dir = scratch("mounted");
        let (photos, volume) = (dir.join("photos"), dir.join("session/deep/volume"));
        fs::create_dir_all(&photos).unwrap();
        fs::create_dir_all(&volume).unwrap();
        fs::write(photos.join("photo"), b"stays").unwrap();
        fs::write(dir.join("session/file"), b"goes").unwrap();
        let result = Command::new("unshare")
            .args(["-Urm", "sh", "-c", SCRIPT, "sh"])
            .args([&photos, &volume, &std::env::current_exe().unwrap()])
            .env(DIR, &dir)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success(), "{result:?}");
        assert!(text.contains("1 passed"), "{text}");
        assert!(photos.join("photo").exists());
        assert!(!dir.join("session/file").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mounted_disk_keeps_its_files() {
        let dir = scratch("mounted");
        let folder = dir.join("session");
        let volume = folder.join("volume");
        let image = dir.join("disk.dmg");
        fs::create_dir_all(&volume).unwrap();
        fs::write(folder.join("file"), b"goes").unwrap();
        let hdiutil = |args: &[&str]| {
            let result = Command::new("hdiutil").args(args).output().unwrap();
            assert!(result.status.success(), "hdiutil {args:?}: {result:?}");
        };
        let (image, mount) = (image.to_str().unwrap(), volume.to_str().unwrap());
        hdiutil(&[
            "create", "-size", "2m", "-fs", "HFS+", "-volname", "t", image,
        ]);
        hdiutil(&["attach", "-nobrowse", "-mountpoint", mount, image]);
        fs::write(volume.join("photo"), b"stays").unwrap();
        let found = fsutil::measure(&folder).mount;
        let outcome = nuke(
            &[item(Action::Remove(vec![folder.clone(), volume.clone()]))],
            &mut |_| {},
        );
        let kept = volume.join("photo").exists();
        hdiutil(&["detach", "-force", mount]);
        assert_eq!(found, Some(volume.clone()));
        assert!(kept, "the delete went into the mounted disk");
        assert!(!folder.join("file").exists());
        assert_eq!(outcome.deleted, 0);
        assert!(outcome.errors[0].contains("another disk is mounted"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn old_builds_go_and_the_folder_stays() {
        let root = scratch("replaced");
        let target = root.join("target");
        let old = old_builds::tests::busy_target(&target);
        let action = |path: &Path| Action::RemoveOldBuilds {
            path: path.to_path_buf(),
        };
        let outcome = nuke(&[item(action(&target))], &mut |_| {});
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(outcome.deleted, 1);
        assert!(
            (150_000..250_000).contains(&outcome.freed),
            "{}",
            outcome.freed
        );
        assert!(old.iter().all(|path| !path.exists()));
        assert_eq!(fsutil::subdirs(&target.join("debug/build/ui")).len(), 1);
        assert!(!target.join(build_folder::SET_ASIDE).exists());
        // The whole folder goes first when both rows have a tick.
        fs::write(root.join("Cargo.toml"), b"[package]").unwrap();
        let outcome = nuke(&[item(whole(&target)), item(action(&target))], &mut |_| {});
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert!(!target.exists());
        // A folder without a profile of Cargo.
        fs::create_dir_all(root.join("notes/debug/incremental/a")).unwrap();
        let outcome = nuke(&[item(action(&root.join("notes")))], &mut |_| {});
        assert!(outcome.errors[0].contains("no build folder"), "{outcome:?}");
        assert!(root.join("notes/debug/incremental/a").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_build_folder_goes_only_from_an_attached_disk() {
        let dir = scratch("disk-build");
        fs::create_dir_all(dir.join("target/debug")).unwrap();
        let folder = dir.join("target");
        let error = guard_build(&folder).unwrap_err();
        assert!(error.contains("no build folder on an attached disk"));
        // The other deletes reach no disk.
        assert!(guard(Path::new("/Volumes/Stick/code/app/target")).is_err());
        // Without its project the folder is no build output any more.
        let outcome = nuke(&[item(whole(&folder))], &mut |_| {});
        assert_eq!((outcome.deleted, outcome.freed), (0, 0));
        assert!(outcome.errors[0].contains("no build folder any more"));
        assert!(folder.join("debug").exists());
        fs::write(dir.join("Cargo.toml"), b"[package]").unwrap();
        let outcome = nuke(&[item(whole(&folder))], &mut |_| {});
        assert_eq!((outcome.deleted, outcome.errors.len()), (1, 0));
        assert!(!folder.exists());
        // Another delete took it.
        let outcome = nuke(&[item(whole(&folder))], &mut |_| {});
        assert_eq!((outcome.deleted, outcome.errors.len()), (1, 0));
        fs::remove_dir_all(&dir).unwrap();
    }

    fn whole(folder: &Path) -> Action {
        Action::RemoveBuild {
            folder: folder.to_path_buf(),
            parts: vec![folder.to_path_buf()],
        }
    }

    #[test]
    fn a_forced_delete_takes_a_folder_in_which_a_build_runs() {
        let dir = scratch("forced");
        let target = dir.join("target");
        crate::rules::tests::cargo_output(&target);
        fs::write(dir.join("Cargo.toml"), b"[package]").unwrap();
        let deps = target.join("debug/deps");
        for number in 0..2_000 {
            let part = deps.join((number / 100).to_string());
            fs::create_dir_all(&part).unwrap();
            fs::write(part.join(format!("old-{number}.o")), b"old").unwrap();
        }
        let phone = target.join("aarch64-linux-android/release/build/old");
        fs::create_dir_all(&phone).unwrap();
        let lock = target.join("debug/.cargo-lock");
        let build = fs::File::open(&lock).unwrap();
        build.lock().unwrap();
        // The scan saw no build. This one started later.
        let outcome = nuke(&[item(whole(&target))], &mut |_| {});
        assert_eq!(outcome.errors, ["test item: it stays, a build runs in it"]);
        assert!(deps.join("0/old-0.o").exists() && phone.exists());
        let forced = item(whole(&target)).in_use(Some("cargo uses it".to_owned()));
        let stop = std::sync::atomic::AtomicBool::new(false);
        let outcome = std::thread::scope(|scope| {
            // The build goes on and makes its folders again.
            scope.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = fs::create_dir_all(deps.join("0"));
                    let _ = fs::write(deps.join("0/new.o"), b"new");
                }
            });
            let outcome = nuke(&[forced], &mut |_| {});
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            outcome
        });
        assert_eq!(
            (outcome.deleted, outcome.errors.len()),
            (1, 0),
            "{outcome:?}"
        );
        assert!(!deps.join("0/old-0.o").exists() && !deps.join("1").exists());
        assert!(!phone.exists() && !target.join("tmp").exists());
        assert!(!target.join(build_folder::SET_ASIDE).exists());
        // The next build waits for this lock, so it must be the same file.
        let (held, now) = (build.metadata().unwrap(), fs::metadata(&lock).unwrap());
        assert_eq!(held.ino(), now.ino());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_lies_beside_the_builds_goes_alone() {
        let dir = scratch("beside");
        let target = dir.join("target");
        crate::rules::tests::cargo_output(&target);
        fs::write(dir.join("Cargo.toml"), b"[package]").unwrap();
        for folder in ["debug/deps", "verified/run", "notes"] {
            fs::create_dir_all(target.join(folder)).unwrap();
            fs::write(target.join(folder).join("file"), b"x").unwrap();
        }
        let build = item(Action::RemoveBuild {
            folder: target.clone(),
            parts: build_folder::parts(&target).unwrap().made,
        });
        let outcome = nuke(&[build], &mut |_| {});
        assert_eq!(
            (outcome.deleted, outcome.errors.len()),
            (1, 0),
            "{outcome:?}"
        );
        assert!(!target.join("debug/deps").exists());
        assert!(target.join("verified/run/file").exists() && target.join("notes/file").exists());
        let result = item(Action::RemoveBeside {
            folder: target.clone(),
            paths: vec![target.join("verified")],
        });
        // A build that runs in the folder has nothing to do with the results.
        let build = fs::File::open(target.join("debug/.cargo-lock")).unwrap();
        build.lock().unwrap();
        let outcome = nuke(&[result], &mut |_| {});
        assert_eq!(
            (outcome.deleted, outcome.errors.len()),
            (1, 0),
            "{outcome:?}"
        );
        assert!(!target.join("verified").exists() && target.join("notes/file").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn freed_bytes_are_those_the_disk_gets_back() {
        const FILE: usize = 4 * 1024 * 1024;
        let dir = scratch("shared");
        let (kept, target) = (dir.join("kept"), dir.join("target"));
        fs::create_dir_all(&target).unwrap();
        fs::write(&kept, vec![7u8; FILE]).unwrap();
        // On APFS `fs::copy` makes a clone that shares its blocks. Cransweep does
        // not ask Linux about shared blocks.
        let shared = cfg!(target_os = "macos");
        fs::copy(&kept, target.join("clone")).unwrap();
        fs::hard_link(&kept, target.join("second-name")).unwrap();
        fs::write(target.join("own"), vec![8u8; FILE]).unwrap();
        fs::hard_link(target.join("own"), target.join("own-too")).unwrap();
        let file = fs::File::open(&kept).unwrap();
        file.sync_all().unwrap();
        let mut last = Progress::default();
        let outcome = nuke(
            &[item(Action::Remove(vec![target.clone()]))],
            &mut |progress| last = progress.clone(),
        );
        assert_eq!(outcome.deleted, 1, "{:?}", outcome.errors);
        let expected = if shared { 1 } else { 2 } * FILE as u64;
        // Ext4 can add a block with the places of a file.
        let more = outcome.freed.checked_sub(expected);
        assert!(more.is_some_and(|more| more < 65_536), "{}", outcome.freed);
        // The scan counts the clone in full, so the bar does too.
        assert!(last.passed >= 2 * FILE as u64, "{}", last.passed);
        assert_eq!(fs::read(&kept).unwrap().len(), FILE);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_folder_around_a_deleted_one_keeps_its_date() {
        let dir = scratch("date");
        let project = dir.join("project");
        fs::create_dir_all(project.join("target/debug")).unwrap();
        fs::write(project.join("target/debug/app"), b"app").unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(9 * 3_600);
        fs::File::open(&project).unwrap().set_modified(old).unwrap();
        let outcome = nuke(
            &[item(Action::Remove(vec![project.join("target")]))],
            &mut |_| {},
        );
        assert_eq!(outcome.deleted, 1, "{:?}", outcome.errors);
        assert_eq!(fsutil::measure(&project).newest, Some(old));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_command_is_an_error() {
        let outcome = nuke(&[item(Action::Run(vec!["false".into()]))], &mut |_| {});
        assert_eq!(outcome.deleted, 0);
        assert_eq!(outcome.errors.len(), 1);
    }

    #[test]
    fn a_refused_path_leaves_the_other_paths_to_go() {
        let dir = scratch("refused");
        let first = dir.join("first");
        let last = dir.join("last");
        fs::create_dir_all(first.join("deep")).unwrap();
        fs::write(first.join("deep/file"), b"first").unwrap();
        fs::write(&last, b"last").unwrap();
        let refused = Path::new("/private/var/folders/lk").to_path_buf();
        let outcome = nuke(
            &[item(Action::Remove(vec![
                first.clone(),
                refused,
                last.clone(),
            ]))],
            &mut |_| {},
        );
        assert!(!first.exists(), "the path before the refused one stayed");
        assert!(!last.exists(), "the path after the refused one stayed");
        assert_eq!(outcome.deleted, 0);
        assert_eq!(outcome.errors.len(), 1, "{:?}", outcome.errors);
        assert!(
            outcome.errors[0].contains("/private/var/folders/lk"),
            "the error does not name the path: {:?}",
            outcome.errors
        );
        assert!(outcome.freed > 0, "the removed files count as freed");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn locked_and_read_only_entries_go_too() {
        let dir = scratch("locked");
        let target = dir.join("target");
        let read_only = target.join("debug/read-only");
        fs::create_dir_all(&read_only).unwrap();
        fs::write(read_only.join("lib.rlib"), vec![7u8; 64 * 1024]).unwrap();
        let closed = target.join("closed");
        fs::create_dir_all(&closed).unwrap();
        fs::write(closed.join("hidden"), b"hidden").unwrap();
        let locked = target.join("locked.bin");
        fs::write(&locked, b"locked").unwrap();
        for file in 0..50 {
            fs::write(target.join(format!("file-{file}")), b"x").unwrap();
        }
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        if cfg!(target_os = "macos") {
            let status = Command::new("chflags").arg("uchg").arg(&locked).status();
            assert!(status.unwrap().success());
        }
        let mut reports = 0;
        let outcome = nuke(
            &[item(Action::Remove(vec![target.clone()]))],
            &mut |progress| {
                reports += 1;
                assert_eq!(progress.items, 1);
            },
        );
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(outcome.deleted, 1);
        assert!(!target.exists());
        assert!(outcome.freed >= 64 * 1024, "freed {}", outcome.freed);
        assert!(reports > 50, "the delete reported {reports} times");
        fs::remove_dir_all(&dir).unwrap();
    }
}
