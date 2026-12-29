//! Big files that nobody touched for long, under the home folder and on the
//! attached disks. Each can be the only copy, so none starts with a tick.
//! The walks run beside the other rules: a slow disk holds up nothing else.
//! One walk of a disk finds its big files and its build folders.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::disks;
use crate::fsutil::{self, bytes, name, tilde};
use crate::model::{Action, Item, Line, Stamp};
use crate::patch;
use crate::rules::{self, Env};
use crate::system;

/// The rules of this module.
pub const AT_HOME: &str = "big-files";
pub const ON_DISKS: &str = "disk-files";
/// The rule for the build folders on the attached disks.
pub const BUILDS: &str = "disk-builds";

/// The space on disk from which a file is big.
const BIG: u64 = 100_000_000;

/// The root of a walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Home,
    Disk,
}

// The folders of home that hold the data of apps, that other rules own or
// that hold the chats of agents and saved work.
const NOT_AT_HOME: &[&str] = &[
    ".cargo",
    ".rustup",
    ".gradle",
    ".npm",
    ".bun",
    ".m2",
    ".cocoapods",
    ".pub-cache",
    ".dartServer",
    ".espressif",
    ".codex",
    ".gemini",
    ".claude",
    "ci-cache",
    "go",
    patch::FOLDER,
];
// The folders of macOS and Windows on a disk that they can start from and those
// of tools that keep backups. Those with a dot belong to the system on each disk.
const NOT_ON_DISKS: &[&str] = &[
    "System",
    "Library",
    "Applications",
    "private",
    "usr",
    "System Volume Information",
    "$RECYCLE.BIN",
    "$Recycle.Bin",
    "$WinREAgent",
    "Config.Msi",
    "PerfLogs",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "Recovery",
    "Windows",
    "lost+found",
    "timeshift",
];
// The other folders of Linux on a disk that it can start from. They have common
// names, so they count only beside `etc/os-release`.
const NOT_BESIDE_LINUX: &[&str] = &[
    "bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "opt", "proc", "root", "run", "sbin",
    "snap", "srv", "sys", "var",
];
// The files where a system keeps its memory.
const MEMORY_FILES: &[&str] = &[
    "hiberfil.sys",
    "pagefile.sys",
    "swapfile.sys",
    "swapfile",
    "swap.img",
];
// The marks of folders whose files a program manages: a server for photos or
// documents, Syncthing and Dropbox. The program has a list of the files. When it
// syncs them, a delete also takes the copies on the other computers.
const MANAGED: &[&str] = &[".immich", ".ocdata", ".ncdata", "media.lock", ".stfolder"];
// The last two hold the games of Steam and the disk of Windows programs in Wine.
const NOT_ANYWHERE: &[&str] = &[
    "node_modules",
    "site-packages",
    ".git",
    ".svn",
    ".hg",
    "steamapps",
    "drive_c",
];
// Folders that Finder shows as one file: apps, libraries of photos and films,
// projects of editors and the disks of virtual machines. A file that goes
// from the inside breaks the whole.
const PACKAGES: &[&str] = &[
    "app",
    "appex",
    "framework",
    "xcframework",
    "bundle",
    "plugin",
    "kext",
    "xctoolchain",
    "platform",
    "sdk",
    "simruntime",
    "xcarchive",
    "dsym",
    "mlpackage",
    "mlmodelc",
    "photoslibrary",
    "photolibrary",
    "migratedphotolibrary",
    "aplibrary",
    "tvlibrary",
    "musiclibrary",
    "imovielibrary",
    "fcpbundle",
    "logicx",
    "band",
    "lrdata",
    "lrlibrary",
    "cocatalog",
    "sparsebundle",
    "backupbundle",
    "utm",
    "pvm",
    "vmwarevm",
    "avd",
    "download",
];

// Whether a program manages the files of the folder that has the entry `child`.
// `file` tells whether the entry is a file.
fn managed(child: &str, file: bool) -> bool {
    let named = |start: &str, end: &str| child.starts_with(start) && child.ends_with(end);
    MANAGED.contains(&child)
        // The folder with this name in home holds the settings of Dropbox.
        || (child == ".dropbox" && file)
        // The client of Nextcloud or ownCloud.
        || named(".sync_", ".db")
        || named("._sync_", ".db")
        // A Bitcoin node reads each of its block files.
        || (named("rev", ".dat") && child.len() == "rev00000.dat".len())
        // One volume of a backup is of no use without the others.
        || named("duplicity-", ".gpg")
}

/// Whether the folder `child` of `parent` belongs to the system, to an app or to
/// another rule, so that nothing in it has a row.
fn closed(place: Place, root: &Path, parent: &Path, child: &str) -> bool {
    let at_root = parent == root
        && match place {
            Place::Home => {
                NOT_AT_HOME.contains(&child)
                    || system::holds_app_data(child)
                    || rules::holds_runners(child)
            }
            Place::Disk => {
                child.starts_with('.')
                    || NOT_ON_DISKS.contains(&child)
                    || (NOT_BESIDE_LINUX.contains(&child) && root.join("etc/os-release").exists())
            }
        };
    // The data of the apps of a user on a disk with another system.
    let of_user = matches!(child, "Library" | "AppData")
        && parent
            .parent()
            .is_some_and(|users| name(users) == "Users" && users.parent() == Some(root));
    let package = child.rsplit_once('.').is_some_and(|(stem, ending)| {
        !stem.is_empty() && PACKAGES.contains(&ending.to_ascii_lowercase().as_str())
    });
    at_root || of_user || package
}

/// Whether the walk from `root` leaves out the folder `child` of `parent`.
fn stays_out(place: Place, root: &Path, parent: &Path, child: &str) -> bool {
    closed(place, root, parent, child)
        || NOT_ANYWHERE.contains(&child)
        || rules::build_kind(parent, child).is_some()
}

// Whether the file `child` of `parent` holds the memory of the system that starts
// from the disk at `root`.
fn is_memory(place: Place, root: &Path, parent: &Path, child: &str) -> bool {
    place == Place::Disk
        && parent == root
        && MEMORY_FILES.contains(&child.to_ascii_lowercase().as_str())
}

/// Whether a walk could have found the file `path`: it is in the home folder
/// or on one of `disks`, and no folder on the way stays out or is a link.
pub fn in_reach(path: &Path, home: &Path, disks: &[PathBuf]) -> bool {
    let (place, root) = if path.starts_with(home) {
        (Place::Home, home)
    } else if let Some(disk) = disks.iter().find(|disk| path.starts_with(disk)) {
        (Place::Disk, disk.as_path())
    } else {
        return false;
    };
    let Some((folder, below)) = path
        .parent()
        .and_then(|folder| Some((folder, folder.strip_prefix(root).ok()?)))
    else {
        return false;
    };
    let straight = match (root.canonicalize(), folder.canonicalize()) {
        (Ok(root), Ok(folder)) => root.join(below) == folder,
        _ => false,
    };
    straight
        && !is_memory(place, root, folder, &name(path))
        && folder
            .ancestors()
            .take_while(|folder| *folder != root)
            .all(|folder| {
                folder
                    .parent()
                    .is_some_and(|parent| !stays_out(place, root, parent, &name(folder)))
            })
}

/// Whether the walk of one of `disks` could have found the build folder `path`,
/// and the folder still is one.
pub fn build_in_reach(path: &Path, home: &Path, disks: &[PathBuf]) -> bool {
    let Some(disk) = disks.iter().find(|disk| path.starts_with(disk)) else {
        return false;
    };
    !path.starts_with(home)
        && in_reach(path, home, disks)
        && path
            .parent()
            .is_some_and(|parent| !closed(Place::Disk, disk, parent, &name(path)))
        && rules::build_output(path).is_some()
}

#[derive(Default)]
struct Walk {
    files: Vec<(PathBuf, fs::Metadata)>,
    /// The build folders on a disk. Another rule finds those of home.
    builds: Vec<PathBuf>,
    /// The folders right below the root that the system does not let Cransweep
    /// read.
    refused: Vec<PathBuf>,
    /// The root, when a program manages all files below it.
    managed: Option<PathBuf>,
}

#[derive(Default)]
struct Folders {
    waiting: Vec<PathBuf>,
    /// The folders that a thread reads now. They can bring more.
    open: usize,
}

const READERS: usize = 6;

// Finds the big files under `root` on its own disk. It follows no symbolic
// link and enters no folder where something else is mounted. `beat` counts the
// folders that it read.
fn walk(place: Place, root: &Path, mounts: &HashSet<PathBuf>, beat: &AtomicU64) -> Walk {
    let folders = Mutex::new(Folders {
        waiting: vec![root.to_path_buf()],
        open: 0,
    });
    let changed = Condvar::new();
    let found = Mutex::new(Walk::default());
    let next = || {
        let mut folders = folders.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(folder) = folders.waiting.pop() {
                folders.open += 1;
                return Some(folder);
            }
            if folders.open == 0 {
                return None;
            }
            folders = changed
                .wait(folders)
                .unwrap_or_else(PoisonError::into_inner);
        }
    };
    let read = || {
        system::leave_the_cloud();
        while let Some(folder) = next() {
            let listed = list(place, root, &folder, mounts);
            beat.fetch_add(1, Ordering::Relaxed);
            let (listed, refused) = match listed {
                Ok(listed) => (listed, None),
                Err(error) => {
                    let near = folder == root || folder.parent() == Some(root);
                    let refused = near && error.kind() == io::ErrorKind::PermissionDenied;
                    (Listed::default(), refused.then_some(folder))
                }
            };
            if !listed.files.is_empty()
                || !listed.builds.is_empty()
                || refused.is_some()
                || listed.managed
            {
                let mut found = found.lock().unwrap_or_else(PoisonError::into_inner);
                if listed.managed {
                    found.managed = Some(root.to_path_buf());
                }
                found.files.extend(listed.files);
                found.builds.extend(listed.builds);
                found.refused.extend(refused);
            }
            let mut folders = folders.lock().unwrap_or_else(PoisonError::into_inner);
            folders.waiting.extend(listed.children);
            folders.open -= 1;
            drop(folders);
            changed.notify_all();
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..READERS {
            scope.spawn(read);
        }
    });
    found.into_inner().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Listed {
    /// The folders to walk.
    children: Vec<PathBuf>,
    files: Vec<(PathBuf, fs::Metadata)>,
    builds: Vec<PathBuf>,
    /// The folder is the root, and a program manages its files.
    managed: bool,
}

// What the walk needs from `folder`.
fn list(place: Place, root: &Path, folder: &Path, mounts: &HashSet<PathBuf>) -> io::Result<Listed> {
    let mut listed = Listed::default();
    // A bare repository has these three entries.
    let mut bare = 0;
    for entry in fs::read_dir(folder)?.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let entry_name = entry.file_name();
        if ["HEAD", "objects", "refs"]
            .iter()
            .any(|part| entry_name == *part)
        {
            bare += 1;
        }
        // Tools mark their caches and build output with this file.
        if entry_name == "CACHEDIR.TAG" || bare == 3 {
            let build = place == Place::Disk && folder != root && rules::is_cargo_output(folder);
            return Ok(Listed {
                builds: build.then(|| folder.to_path_buf()).into_iter().collect(),
                ..Listed::default()
            });
        }
        let child = entry_name.to_string_lossy();
        if managed(&child, kind.is_file()) {
            return Ok(Listed {
                managed: folder == root,
                ..Listed::default()
            });
        }
        if kind.is_dir() {
            let path = entry.path();
            if mounts.contains(&path) || closed(place, root, folder, &child) {
                continue;
            }
            if rules::build_kind(folder, &child).is_some() {
                if place == Place::Disk {
                    listed.builds.push(path);
                }
            } else if !NOT_ANYWHERE.contains(&child.as_ref()) {
                listed.children.push(path);
            }
        } else if kind.is_file()
            && !is_memory(place, root, folder, &child)
            && let Ok(meta) = entry.metadata()
            // The blocks of a file with a second name stay in use.
            && meta.nlink() == 1
            && meta.blocks() * 512 >= BIG
        {
            listed.files.push((entry.path(), meta));
        }
    }
    Ok(listed)
}

/// The big files under the home folder, of any age.
pub fn at_home(env: &Env) -> Vec<Item> {
    let walk = walk(Place::Home, &env.home, &env.mounts, &AtomicU64::new(0));
    refused(env, AT_HOME, &walk);
    if let Some(line) = system::no_reads("the disk of your home folder", &env.home) {
        env.tell(AT_HOME, line);
    }
    items(AT_HOME, &walk)
}

// A disk that gives no folder for this long does not answer any more.
const SILENCE: Duration = Duration::from_secs(60);

/// An attached disk and what the walk of it brought.
pub struct Attached {
    root: PathBuf,
    answer: Answer,
}

enum Answer {
    Walked {
        space: Line,
        walk: Walk,
    },
    /// The disk of Time Machine.
    Backups,
    Silence,
}

/// The walks of all attached disks, at the same time.
pub fn walk_disks(env: &Env) -> Vec<Attached> {
    let mut mounts = env.mounts.clone();
    // A home folder on such a disk has rules of its own.
    mounts.insert(env.home.clone());
    let walks: Vec<_> = disks::attached()
        .into_iter()
        .map(|root| {
            let beat = Arc::new(AtomicU64::new(0));
            let (sender, answer) = mpsc::channel();
            let (disk, mounts, count) = (root.clone(), mounts.clone(), Arc::clone(&beat));
            // The thread of a disk that never answers stays behind.
            std::thread::spawn(move || {
                let space = space(&disk);
                let walk = (!disks::holds_backups(&disk))
                    .then(|| walk(Place::Disk, &disk, &mounts, &count));
                let _ = sender.send((space, walk));
            });
            (root, beat, answer)
        })
        .collect();
    walks
        .into_iter()
        .map(|(root, beat, answer)| {
            let answer = match wait(&beat, &answer, SILENCE) {
                Some((space, Some(walk))) => Answer::Walked { space, walk },
                Some((_, None)) => Answer::Backups,
                None => Answer::Silence,
            };
            Attached { root, answer }
        })
        .collect()
}

// The walks of the disks that Cransweep could read. The card of `rule` gets a
// line about each disk.
fn walked<'a>(env: &'a Env, rule: &'static str) -> Vec<&'a Walk> {
    let mut walks = Vec::new();
    for Attached { root, answer } in env.disks() {
        let disk = name(root);
        match answer {
            Answer::Walked { space, walk } => {
                // A line keeps the card in the window. The card for big files
                // shows each disk already.
                if rule != BUILDS || !walk.builds.is_empty() {
                    env.tell(rule, space.clone());
                }
                if rule == ON_DISKS
                    && let Some(line) = system::no_reads(&disk, root)
                {
                    env.tell(rule, line);
                }
                refused(env, rule, walk);
                walks.push(walk);
            }
            Answer::Backups => env.tell(
                rule,
                format!("{disk} holds backups of Time Machine, so Cransweep leaves it out."),
            ),
            Answer::Silence => env.tell(rule, format!("{disk} {}.", system::SILENCE)),
        }
    }
    walks
}

/// The big files on the attached disks, of any age.
pub fn on_disks(env: &Env) -> Vec<Item> {
    walked(env, ON_DISKS)
        .into_iter()
        .flat_map(|walk| items(ON_DISKS, walk))
        .collect()
}

/// The build folders on the attached disks.
pub fn builds_on_disks(env: &Env) -> Vec<PathBuf> {
    walked(env, BUILDS)
        .into_iter()
        .flat_map(|walk| walk.builds.iter().cloned())
        .collect()
}

// The free space of the disk at `root`.
fn space(root: &Path) -> Line {
    let disk = fsutil::disk_of(root);
    Line {
        text: format!(
            "{} has {} free of {}.",
            name(root),
            bytes(disk.free),
            bytes(disk.total)
        ),
        space_of: Some(root.to_path_buf()),
    }
}

/// `line` with the free space of its disk as it is now.
pub fn told_again(line: &Line) -> Line {
    match &line.space_of {
        Some(root) => space(root),
        None => line.clone(),
    }
}

// The answer of a thread, or `None` when its `beat` stands still for `silence`.
fn wait<T>(beat: &AtomicU64, answer: &mpsc::Receiver<T>, silence: Duration) -> Option<T> {
    let mut last = beat.load(Ordering::Relaxed);
    loop {
        match answer.recv_timeout(silence) {
            Ok(answer) => return Some(answer),
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let now = beat.load(Ordering::Relaxed);
                if now == last {
                    return None;
                }
                last = now;
            }
        }
    }
}

fn refused(env: &Env, rule: &'static str, walk: &Walk) {
    for folder in &walk.refused {
        env.tell(rule, system::refused(&tilde(folder)));
    }
    if let Some(root) = &walk.managed {
        env.tell(
            rule,
            format!(
                "A program such as Syncthing manages the files in {}, so they have no row.",
                tilde(root)
            ),
        );
    }
}

fn items(rule: &str, walk: &Walk) -> Vec<Item> {
    walk.files
        .iter()
        .map(|(path, meta)| item(rule, path.clone(), meta))
        .collect()
}

// The rows of a card for big files. A computer can have thousands of them.
const MOST_ROWS: usize = 200;

/// The items of `sorted` that get a row, then a line about the others.
pub fn largest(mut sorted: Vec<Item>) -> (Vec<Item>, Option<Line>) {
    if sorted.len() <= MOST_ROWS {
        return (sorted, None);
    }
    let others = sorted.split_off(MOST_ROWS);
    let size = others.iter().map(|item| item.bytes).sum();
    let line = format!(
        "These are the {MOST_ROWS} largest files. {} smaller ones have no row, {} together.",
        others.len(),
        bytes(size)
    );
    (sorted, Some(line.into()))
}

fn item(rule: &str, path: PathBuf, meta: &fs::Metadata) -> Item {
    let mut item = Item::new(
        rule,
        &path.to_string_lossy(),
        name(&path),
        Action::RemoveFile {
            path: path.clone(),
            seen: Stamp::of(meta),
        },
    )
    .optional(true);
    item.loose = true;
    item.bytes = meta.blocks() * 512;
    item.newest = last_touch(meta);
    item
}

// The last known use of the file. A file from an old archive keeps its old
// dates, but the date of its entry in the file system is new. macOS moves the
// access date only when it is older than the change of the file, or when a
// program maps the file into memory. Linux moves it once a day, or never with
// the option noatime. So a file that a program reads each day can look old.
fn last_touch(meta: &fs::Metadata) -> Option<SystemTime> {
    let entry = u64::try_from(meta.ctime())
        .ok()
        .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds));
    meta.modified().ok().max(meta.accessed().ok()).max(entry)
}

/// The files of `known` as they are now, with what keeps them and what the
/// person should know. A file that went away is left out.
pub fn look_again(env: &Env, known: &[Item]) -> Vec<Item> {
    if known.is_empty() {
        return Vec::new();
    }
    let open = env.open_paths();
    fsutil::parallel(known, |known| {
        let Action::RemoveFile { path, .. } = &known.action else {
            return None;
        };
        let meta = fs::symlink_metadata(path)
            .ok()
            .filter(fs::Metadata::is_file)?;
        let (rule, _) = known.id.split_once(':')?;
        let item = item(rule, path.clone(), &meta);
        let note = note(env, path, &meta, item.bytes);
        let item = item.busy(kept(&open, path, &meta));
        Some(match note {
            Some(note) => item.with_note(note),
            None => item,
        })
    })
    .into_iter()
    .flatten()
    .collect()
}

// Why the file stays, whatever its age is.
fn kept(open: &HashMap<&str, &str>, path: &Path, meta: &fs::Metadata) -> Option<String> {
    if open.is_empty() {
        return Some("the list of open files is not known".to_owned());
    }
    if system::locked(path, meta) {
        return Some("it is locked".to_owned());
    }
    if !path.parent().is_some_and(fsutil::writable) {
        return Some("you have no permission to delete in its folder".to_owned());
    }
    open.get(path.to_string_lossy().as_ref())
        .map(|program| format!("{program} has it open"))
}

fn note(env: &Env, path: &Path, meta: &fs::Metadata, size: u64) -> Option<String> {
    let hidden = path
        .strip_prefix(&env.home)
        .unwrap_or(path)
        .components()
        .any(|part| part.as_os_str().to_string_lossy().starts_with('.'));
    let freed = fsutil::freed_by_delete(path, meta);
    let mut notes = Vec::new();
    if hidden {
        notes.push("A program keeps it in a hidden folder and can need it.".to_owned());
    }
    if freed < size / 10 * 9 {
        notes.push(format!(
            "A copy or a snapshot shares its blocks. A delete frees only {}.",
            bytes(freed)
        ));
    }
    (!notes.is_empty()).then(|| notes.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_with_a_mark_belongs_to_a_program() {
        for mark in [
            ".stfolder",
            ".sync_0123456789ab.db",
            "rev00000.dat",
            "duplicity-full.20260101T000000Z.vol1.difftar.gpg",
        ] {
            assert!(managed(mark, true), "{mark}");
        }
        for name in ["sync.db", "review.dat", "rev1.dat", "film.gpg", ".stignore"] {
            assert!(!managed(name, true), "{name}");
        }
        assert!(managed(".dropbox", true) && !managed(".dropbox", false));
    }

    #[test]
    fn a_card_lists_the_largest_files() {
        let files = |count: u64| -> Vec<Item> {
            let item = |n: u64| {
                let mut item = Item::new(AT_HOME, &n.to_string(), "film", Action::Remove(vec![]));
                item.bytes = (count - n) * 1_000_000;
                item
            };
            (0..count).map(item).collect()
        };
        assert_eq!(largest(files(200)), (files(200), None));
        let (shown, line) = largest(files(203));
        assert_eq!(shown, files(203)[..200]);
        assert_eq!(
            line.unwrap().text,
            "These are the 200 largest files. 3 smaller ones have no row, 6.0 MB together."
        );
    }
    use crate::rules::Rule;
    use crate::rules::tests::{env, process};

    // A home folder with big files. APFS clones the others from the first one.
    // Linux reserves the space without a write.
    struct Files {
        root: PathBuf,
        first: PathBuf,
    }

    #[cfg(target_os = "linux")]
    fn reserve(path: &Path) {
        use std::os::fd::AsRawFd;
        let file = fs::File::create(path).unwrap();
        // SAFETY: the file is open for the time of the call.
        let status = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, BIG as libc::off_t) };
        assert_eq!(status, 0, "{}", path.display());
    }

    impl Files {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("cransweep-files-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let first = root.join("first.mov");
            #[cfg(target_os = "macos")]
            fs::write(&first, vec![1; BIG as usize]).unwrap();
            #[cfg(target_os = "linux")]
            reserve(&first);
            Self { root, first }
        }

        fn add(&self, path: &str) -> PathBuf {
            let path = self.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            #[cfg(target_os = "macos")]
            fs::copy(&self.first, &path).unwrap();
            #[cfg(target_os = "linux")]
            reserve(&path);
            path
        }

        fn env(&self) -> Env {
            env(&self.root, vec![process("zsh", None)])
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn rule() -> &'static Rule {
        rules::rule(AT_HOME).unwrap()
    }

    fn labels(items: &[Item]) -> Vec<&str> {
        let mut labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        labels.sort_unstable();
        labels
    }

    #[test]
    fn a_walk_finds_big_files_and_leaves_the_data_of_apps() {
        let files = Files::new("walk");
        files.add("Downloads/deep/er/disk.iso");
        files.add(".lmstudio/models/model.gguf");
        for path in [
            "Library/Caches/data.db",
            ".Trash/film.mov",
            "actions-runner-app/_work/app/film.mov",
            ".codex/sessions/chat.jsonl",
            "unmerged/app/work.patch",
            "code/.git/objects/pack/big.pack",
            "code/node_modules/tool/tool.node",
            "Pictures/Photos Library.photoslibrary/originals/1/film.mov",
            "Machines/Linux.utm/Data/disk.qcow2",
            "code/target/debug/app",
        ] {
            files.add(path);
        }
        fs::write(files.root.join("code/Cargo.toml"), b"[package]").unwrap();
        let cache = files.add("output/debug/app");
        fs::write(files.root.join("output/CACHEDIR.TAG"), b"Signature").unwrap();
        let mounted = files.add("share/film.mov");
        // A small file, a sparse one, one with two names and a link.
        fs::write(files.root.join("small.mov"), b"x").unwrap();
        let sparse = fs::File::create(files.root.join("sparse.img")).unwrap();
        sparse.set_len(10 * BIG).unwrap();
        let twice = files.add("twice.mov");
        fs::hard_link(&twice, files.root.join("second.mov")).unwrap();
        std::os::unix::fs::symlink(&files.first, files.root.join("link.mov")).unwrap();

        if cfg!(target_os = "linux") {
            // A folder of the person there.
            fs::remove_dir_all(files.root.join("Library")).unwrap();
        }
        fs::create_dir(files.root.join(".dropbox")).unwrap();
        let mut env = files.env();
        env.mounts.insert(mounted.parent().unwrap().to_path_buf());
        let found = at_home(&env);
        // On Linux each hidden folder of home holds the data of an app.
        if cfg!(target_os = "macos") {
            assert_eq!(labels(&found), ["disk.iso", "first.mov", "model.gguf"]);
            assert!(env.told(AT_HOME).is_empty());
        } else {
            assert_eq!(labels(&found), ["disk.iso", "first.mov"]);
        }
        // The guard of a delete agrees with the walk.
        for item in &found {
            assert!(in_reach(&item.paths[0], &files.root, &[]), "{}", item.id);
        }
        for path in [
            "actions-runner-app/_work/app/film.mov",
            "code/.git/objects/pack/big.pack",
        ] {
            assert!(
                !in_reach(&files.root.join(path), &files.root, &[]),
                "{path}"
            );
        }
        assert!(!in_reach(&files.root, &files.root, &[]));
        assert!(!in_reach(&cache, Path::new("/Users/other"), &[]));
        // Syncthing has the whole folder. The card says so.
        fs::create_dir(files.root.join(".stfolder")).unwrap();
        let env = files.env();
        assert!(at_home(&env).is_empty());
        let told = env.told(AT_HOME);
        assert!(
            told.iter()
                .any(|line| line.text.contains("manages the files")),
            "{told:?}"
        );
    }

    #[test]
    fn a_file_has_a_row_only_when_it_is_old_and_never_a_tick() {
        let files = Files::new("age");
        let open = files.add("open.mov");
        let locked = files.add("locked.mov");
        let models = if cfg!(target_os = "macos") {
            ".models"
        } else {
            "models/.models"
        };
        files.add(&format!("{models}/model.gguf"));
        // Only root can lock a file on Linux.
        let locks = cfg!(target_os = "macos");
        let lock = |flag: &str| {
            let mut chflags = std::process::Command::new("chflags");
            assert!(!locks || chflags.arg(flag).arg(&locked).status().unwrap().success());
        };
        lock("uchg");
        let foreign = files.add("foreign/foreign.mov");
        let permit = |mode: u32| {
            let permissions = std::os::unix::fs::PermissionsExt::from_mode(mode);
            fs::set_permissions(foreign.parent().unwrap(), permissions).unwrap();
        };
        permit(0o555);
        let lsof = format!("p7\ncEditor\nn{}\n", open.display());
        let mut env = files.env().with_open_files(lsof);
        let rows = |env: &Env, age| crate::store::scan_rule(rule(), env, age);
        let days = |days: u64| Duration::from_secs(days * 86_400);
        assert!(rows(&env, None).is_empty());
        env.now = SystemTime::now() + days(10);
        assert!(rows(&env, None).is_empty());
        assert_eq!(rows(&env, Some(days(7))).len(), 5);
        env.now = SystemTime::now() + days(40);
        assert!(rows(&env, Some(days(365))).is_empty());
        let items = rows(&env, None);
        lock("nouchg");
        permit(0o755);
        assert_eq!(
            labels(&items),
            [
                "first.mov",
                "foreign.mov",
                "locked.mov",
                "model.gguf",
                "open.mov"
            ]
        );
        assert!(items.iter().all(|item| item.optional), "{items:#?}");
        let by = |label: &str| items.iter().find(|item| item.label == label).unwrap();
        assert_eq!(by("first.mov").busy, None);
        assert_eq!(by("open.mov").busy.as_deref(), Some("Editor has it open"));
        let reason = locks.then_some("it is locked");
        assert_eq!(by("locked.mov").busy.as_deref(), reason);
        let foreign = by("foreign.mov").busy.as_deref();
        assert_eq!(
            foreign,
            Some("you have no permission to delete in its folder")
        );
        let note = by("model.gguf").note.as_deref().unwrap();
        assert!(
            note.starts_with("A program keeps it in a hidden folder"),
            "{note}"
        );
        assert_eq!(
            note.contains("shares its blocks"),
            cfg!(target_os = "macos")
        );
    }

    // A file from an old archive has old dates, but it came here now.
    #[test]
    fn a_file_with_old_dates_that_came_now_is_young() {
        let files = Files::new("dates");
        let old = SystemTime::now() - Duration::from_secs(400 * 86_400);
        let dates = fs::FileTimes::new().set_modified(old).set_accessed(old);
        fs::File::options()
            .write(true)
            .open(&files.first)
            .unwrap()
            .set_times(dates)
            .unwrap();
        let meta = fs::metadata(&files.first).unwrap();
        assert_eq!(meta.modified().unwrap(), old);
        assert!(last_touch(&meta).unwrap() > old + Duration::from_secs(399 * 86_400));
    }

    #[test]
    fn disks_keep_the_folders_of_systems() {
        let files = Files::new("disk");
        let root = files.root.join("Stick");
        let disk = root.clone();
        let home = Path::new("/Users/me");
        let reach = |path: &str| {
            let path = files.add(path);
            in_reach(&path, home, std::slice::from_ref(&disk))
        };
        assert!(reach("Stick/film.mov"));
        assert!(reach("Stick/Films/2019/film.mov"));
        assert!(reach("Stick/var/film.mov"));
        for path in [
            "Stick/.Spotlight-V100/index.db",
            "Stick/System/film.mov",
            "Stick/Users/me/Library/film.mov",
            "Stick/Users/me/AppData/film.mov",
            "Stick/$Recycle.Bin/film.mov",
            "Stick/Program Files/film.mov",
            "Stick/Backup.sparsebundle/bands/1",
            "Stick/pagefile.sys",
            "Stick2/film.mov",
        ] {
            assert!(!reach(path), "{path}");
        }
        let link = root.join("link");
        std::os::unix::fs::symlink(root.join("Films"), &link).unwrap();
        assert!(!in_reach(
            &link.join("2019/film.mov"),
            home,
            std::slice::from_ref(&disk)
        ));
        assert!(!in_reach(&root, home, std::slice::from_ref(&disk)));
        let walk = walk(Place::Disk, &root, &HashSet::new(), &AtomicU64::new(0));
        assert_eq!(walk.files.len(), 3, "{:?}", walk.files);
        // The folders of a Linux system are closed, the same names on a disk with
        // files of the person are not. A server for photos keeps its own list.
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/os-release"), b"ID=linux").unwrap();
        assert!(!reach("Stick/var/film.mov"));
        files.add("Stick/Photos/upload/1/film.mov");
        files.add("Stick/Photos/Cloud/film.mov");
        fs::write(root.join("Photos/upload/.immich"), b"").unwrap();
        fs::write(root.join("Photos/Cloud/.sync_0123456789ab.db"), b"").unwrap();
        let walk = super::walk(Place::Disk, &root, &HashSet::new(), &AtomicU64::new(0));
        assert_eq!(walk.files.len(), 2, "{:?}", walk.files);
    }

    #[test]
    fn a_walk_of_a_disk_finds_build_folders_too() {
        let files = Files::new("disk-builds");
        let root = files.root.join("Stick");
        let target = |project: &str| {
            let project = root.join(project);
            fs::create_dir_all(project.join("target/debug")).unwrap();
            fs::write(project.join("Cargo.toml"), b"[package]").unwrap();
            project.join("target")
        };
        let plain = target("code/app");
        let named = root.join("out/linux");
        crate::rules::tests::cargo_output(&named);
        // The big file in a build folder is part of it.
        files.add("Stick/out/linux/debug/app");
        let closed = [
            target("System/app"),
            target("Users/me/Library/app"),
            target("Tool.app/Contents/app"),
            target("share/app"),
            target("me/app"),
        ];
        let mounts = HashSet::from([root.join("share"), root.join("me")]);
        let mut walk = walk(Place::Disk, &root, &mounts, &AtomicU64::new(0));
        walk.builds.sort();
        assert_eq!(walk.builds, [plain.clone(), named.clone()]);
        assert!(walk.files.is_empty(), "{:?}", walk.files);

        // The guard of a delete agrees with the walk.
        let disk = root.clone();
        let home = root.join("me");
        let reach = |path: &Path| build_in_reach(path, &home, std::slice::from_ref(&disk));
        assert!(reach(&plain) && reach(&named));
        for path in &closed {
            assert!(
                path.ends_with("share/app/target") || !reach(path),
                "{path:?}"
            );
        }
        assert!(!reach(&root) && !reach(&root.join("code/app")));
        assert!(!build_in_reach(&plain, &home, &[]));
        let link = root.join("code/link");
        std::os::unix::fs::symlink(root.join("code/app"), &link).unwrap();
        assert!(!reach(&link.join("target")));
        std::os::unix::fs::symlink(&named, root.join("code/linux")).unwrap();
        assert!(!reach(&root.join("code/linux")));
        // Without its project the folder is no build output any more.
        fs::remove_file(root.join("code/app/Cargo.toml")).unwrap();
        assert!(!reach(&plain));
    }

    #[test]
    fn a_silent_disk_does_not_hold_the_scan() {
        let beat = AtomicU64::new(0);
        let short = Duration::from_millis(100);
        let (sender, answer) = mpsc::channel::<u8>();
        assert_eq!(wait(&beat, &answer, short), None);
        // A slow one that still reads folders gets more than the silence. A busy
        // computer can hold a thread for several of its short sleeps.
        let silence = Duration::from_secs(1);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..30 {
                    beat.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(50));
                }
                sender.send(7).unwrap();
            });
            assert_eq!(wait(&beat, &answer, silence), Some(7));
        });
    }
}
