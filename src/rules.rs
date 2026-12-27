//! The rules. Each rule knows one kind of trash: where it lives, when it is
//! in use and how it is deleted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use crate::checkout::{self, Kind, Progress};
use crate::disks;
use crate::files;
use crate::fsutil::{self, Process, Size, name, output, subdirs, tilde};
use crate::icons;
use crate::model::{Action, Category, Item, Line};
use crate::nuke;
use crate::patch;
use crate::repeats::{self, ProjectCopy, Series};

/// What the rules read once per scan.
pub struct Env {
    pub home: PathBuf,
    pub now: SystemTime,
    pub processes: Vec<Process>,
    /// The folders where something is mounted. No walk enters them: the
    /// server of a share can be gone, and a read then waits for minutes.
    pub mounts: HashSet<PathBuf>,
    tree: OnceLock<Tree>,
    open_files: OnceLock<String>,
    disks: OnceLock<Vec<files::Attached>>,
    /// The sizes that a rule measured to choose its items.
    measured: Mutex<HashMap<PathBuf, Size>>,
    /// Lines for the cards of the rules, such as a folder without permission.
    told: Mutex<BTreeMap<&'static str, Vec<Line>>>,
}

impl Env {
    pub fn read() -> Self {
        let now = SystemTime::now() + later();
        Self {
            home: fsutil::home(),
            now,
            processes: fsutil::processes(now),
            mounts: disks::mounts()
                .into_iter()
                .map(|mount| mount.path)
                .collect(),
            tree: OnceLock::new(),
            open_files: OnceLock::new(),
            disks: OnceLock::new(),
            measured: Mutex::default(),
            told: Mutex::default(),
        }
    }

    /// An environment where `open` is the text of `lsof`.
    #[cfg(test)]
    pub(crate) fn with_open_files(mut self, open: String) -> Self {
        self.open_files = OnceLock::from(open);
        self
    }

    /// Puts `line` on the card of `rule`.
    pub fn tell(&self, rule: &'static str, line: impl Into<Line>) {
        self.told
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(rule)
            .or_default()
            .push(line.into());
    }

    /// The lines for the card of `rule`.
    pub fn told(&self, rule: &str) -> Vec<Line> {
        self.told
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(rule)
            .cloned()
            .unwrap_or_default()
    }

    /// Each open file with the program that has it open.
    pub(crate) fn open_paths(&self) -> HashMap<&str, &str> {
        let mut program = "";
        let mut open = HashMap::new();
        for line in self.open_files().lines() {
            if let Some(name) = line.strip_prefix('c') {
                program = name;
            } else if let Some(path) = line.strip_prefix('n') {
                open.entry(path).or_insert(program);
            }
        }
        open
    }

    // The list of open files. The first rule that asks runs `lsof`.
    fn open_files(&self) -> &str {
        self.open_files
            .get_or_init(|| fsutil::open_files(&self.processes))
    }

    // The projects under home. The first rule that asks walks the folders.
    pub(crate) fn tree(&self) -> &Tree {
        self.tree
            .get_or_init(|| Tree::walk(&self.home, &self.mounts))
    }

    /// The attached disks. The first rule that asks walks them, and the others
    /// wait for it.
    pub(crate) fn disks(&self) -> &[files::Attached] {
        self.disks.get_or_init(|| files::walk_disks(self))
    }

    /// The size of `path`. A build folder that several rules cover, such as
    /// one in a worktree, is measured once for each scan.
    pub fn measure(&self, path: &Path) -> Size {
        let mut measured = self.measured.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(size) = measured.remove(path) {
            return size;
        }
        drop(measured);
        let sizes = match self.tree.get() {
            Some(tree) => &tree.sizes,
            None => return fsutil::measure(path),
        };
        let known = |folder: &Path| {
            sizes
                .get(folder)
                .map(|size| size.get_or_init(|| fsutil::measure(folder)).clone())
        };
        known(path).unwrap_or_else(|| fsutil::measure_with(path, &known))
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.join(relative)
    }

    // Without a list of processes nothing is known to be free.
    fn running(&self, needle: &str) -> bool {
        self.processes.is_empty()
            || self
                .processes
                .iter()
                .any(|process| process.command.contains(needle))
    }

    fn runs_program(&self, program: &str) -> bool {
        self.processes
            .iter()
            .any(|process| process.program() == program)
    }

    // Why `dir` is in use: a process works in it, runs from it or names a
    // path in it.
    pub(crate) fn used_by(&self, dir: &Path) -> Option<String> {
        if self.processes.is_empty() {
            return Some("the list of processes is not known".to_owned());
        }
        let path = dir.to_string_lossy();
        let names_it = |command: &str| {
            command.match_indices(path.as_ref()).any(|(at, _)| {
                matches!(
                    command[at + path.len()..].chars().next(),
                    None | Some('/' | ' ' | '"' | '\'')
                )
            })
        };
        self.processes
            .iter()
            .find(|process| {
                process
                    .folder
                    .as_ref()
                    .is_some_and(|folder| folder.starts_with(dir))
                    || names_it(&process.command)
            })
            .map(|process| format!("{} uses it", process.program()))
    }

    // The program that has something in `dir` open. The folder `dir` itself
    // does not count: Antigravity watches the folders of all its old tasks.
    fn holds_open(&self, dir: &Path) -> Option<String> {
        if self.open_files().is_empty() {
            return Some("the list of open files is not known".to_owned());
        }
        let below = format!("{}/", dir.to_string_lossy());
        let mut program = "";
        for line in self.open_files().lines() {
            if let Some(name) = line.strip_prefix('c') {
                program = name;
            } else if line
                .strip_prefix('n')
                .is_some_and(|path| path.starts_with(&below))
            {
                return Some(format!("{program} uses it"));
            }
        }
        None
    }

    // The entries of `root` that a process works in or names, or that are in
    // the list of open files, each with the program. One pass over both lists
    // serves thousands of entries.
    fn used_entries(&self, root: &Path) -> HashMap<String, String> {
        let root = root.to_string_lossy();
        // macOS reaches its temporary folders by two paths.
        let short = root.strip_prefix("/private").unwrap_or(&root);
        let marker = format!("{}/", short.trim_end_matches('/'));
        let mut used = HashMap::new();
        let mut note = |entry: &str, program: &str| {
            if !entry.is_empty() && !used.contains_key(entry) {
                used.insert(entry.to_owned(), program.to_owned());
            }
        };
        for process in &self.processes {
            let folder = process.folder.as_ref().map(|dir| dir.to_string_lossy());
            if let Some((_, rest)) = folder.as_deref().and_then(|dir| dir.split_once(&marker)) {
                note(
                    rest.split('/').next().unwrap_or_default(),
                    process.program(),
                );
            }
            for (at, _) in process.command.match_indices(&marker) {
                let rest = &process.command[at + marker.len()..];
                let end = ['/', ' ', '"', '\'', ':', ','];
                note(
                    rest.split(end).next().unwrap_or_default(),
                    process.program(),
                );
            }
        }
        let mut program = "";
        for line in self.open_files().lines() {
            if let Some(name) = line.strip_prefix('c') {
                program = name;
            } else if let Some((_, rest)) = line
                .strip_prefix('n')
                .and_then(|path| path.split_once(&marker))
            {
                note(rest.split('/').next().unwrap_or_default(), program);
            }
        }
        used
    }

    // Whether the runner in the folder `runner` works on a job.
    fn used_by_job(&self, runner: &Path) -> bool {
        self.processes.is_empty()
            || self.processes.iter().any(|process| {
                process.command.contains("Runner.Worker")
                    && process
                        .command
                        .contains(&format!("{}/", runner.to_string_lossy()))
            })
    }

    fn starts(&self, needle: &str) -> Vec<SystemTime> {
        self.processes
            .iter()
            .filter(|process| process.command.contains(needle))
            .map(|process| process.started)
            .collect()
    }
}

// The robots make files and need them old. $CRANSWEEP_LATER puts the clock of
// the scans ahead by this many seconds. The app that people get has no such
// switch.
fn later() -> Duration {
    #[cfg(feature = "robot")]
    if let Some(seconds) = std::env::var("CRANSWEEP_LATER")
        .ok()
        .and_then(|text| text.parse().ok())
    {
        return Duration::from_secs(seconds);
    }
    Duration::ZERO
}

/// How long the items of a rule stay after their last change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeps {
    /// The date says nothing about the items.
    Nothing,
    /// A change this recent means that something works with the item now. The
    /// slider does not move this limit.
    InUse(Duration),
    /// An item without a change for this long is old. The slider sets another
    /// limit.
    Young(Duration),
}

/// One kind of trash. Two rules are the same when their ids are.
#[derive(Clone)]
pub struct Rule {
    pub id: &'static str,
    pub title: &'static str,
    pub category: Category,
    pub icon: &'static str,
    /// What brings the trash back and what a delete costs.
    pub about: &'static str,
    pub keeps: Keeps,
    /// Smaller items are not shown.
    pub min_bytes: u64,
    /// The items can hold the work of the person in git checkouts. A scan
    /// and a delete ask git about each of them.
    pub asks_git: bool,
    pub find: fn(&Env) -> Vec<Item>,
}

impl Rule {
    /// Whether the items are big files of the person. No button ticks them all.
    pub fn files(&self) -> bool {
        self.category == Category::Files
    }

    /// Whether the walk of the rule runs beside the other rules: it can need
    /// minutes.
    pub fn beside(&self) -> bool {
        self.files() || self.id == files::BUILDS
    }

    /// The items of `scanned` as the card lists them at the time `now` of the
    /// scan, the largest first. Without `age` the limit is that of the rule.
    /// A young item stays, or has no row when it is a loose one. An item that is
    /// old only because the slider says so has no tick: a pause of minutes does
    /// not tell that the work on it ended.
    pub fn listed(&self, scanned: &[Item], now: SystemTime, age: Option<Duration>) -> Vec<Item> {
        let mut items = match self.keeps {
            Keeps::Nothing | Keeps::InUse(_) => scanned.to_vec(),
            Keeps::Young(own) => {
                let limit = age.unwrap_or(own);
                let young = |item: &Item, limit| {
                    item.newest
                        .filter(|newest| fsutil::younger(now, *newest, limit))
                };
                let kept = scanned.iter().filter_map(|item| {
                    let mut item = item.clone();
                    match young(&item, limit) {
                        Some(_) if item.loose => return None,
                        Some(newest) => item = item.busy(Some(changed(now, newest))),
                        None => item.optional |= young(&item, own).is_some(),
                    }
                    Some(item)
                });
                temp_rows(self.id, kept.collect())
            }
        };
        items.retain(|item| item.bytes >= self.min_bytes);
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.label.cmp(&b.label)));
        items
    }
}

/// Why an item with a change at `newest` stays.
pub fn changed(now: SystemTime, newest: SystemTime) -> String {
    format!("changed {}", fsutil::ago(now, newest))
}

impl PartialEq for Rule {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

const MB: u64 = 1_000_000;

// A build that runs writes more often than this.
const BUILDS_IN_USE: Duration = Duration::from_secs(20 * 60);
// The limits that the slider replaces. Work on a checkout pauses for less
// than a night.
const CHECKOUTS_KEEP: Duration = Duration::from_secs(8 * 3_600);
const TEMP_KEEPS: Duration = Duration::from_secs(24 * 3_600);
const FILES_KEEP: Duration = Duration::from_secs(30 * 24 * 3_600);

pub const RULES: &[Rule] = &[
    Rule {
        id: "builds",
        title: "Build folders",
        category: Category::Builds,
        icon: icons::HAMMER,
        about: "The build output of Cargo, Gradle, CMake, SwiftPM and Flutter projects, the \
                import caches of Godot and npm packages. The next build makes them again \
                and takes longer once.",
        keeps: Keeps::InUse(BUILDS_IN_USE),
        min_bytes: 10 * MB,
        asks_git: true,
        find: builds,
    },
    Rule {
        id: files::BUILDS,
        title: "Build folders on attached disks",
        category: Category::Builds,
        icon: icons::DISK,
        about: "The same build output on USB disks and other attached disks, also that of CI \
                runners there. The next build makes it again and takes longer once. Cransweep \
                never reads a network share, a disk image or a disk with backups of Time Machine.",
        keeps: Keeps::InUse(BUILDS_IN_USE),
        min_bytes: 10 * MB,
        asks_git: true,
        find: disk_builds,
    },
    Rule {
        id: "codex-worktrees",
        title: "Codex worktrees",
        category: Category::Agents,
        icon: icons::AGENT,
        about: "Worktrees that Codex made for its tasks. One with uncommitted files or commits \
                on no branch has no tick. Its delete saves that work as patches first.",
        keeps: Keeps::Young(CHECKOUTS_KEEP),
        min_bytes: 0,
        asks_git: true,
        find: codex_worktrees,
    },
    Rule {
        id: "worktrees",
        title: "Old git worktrees",
        category: Category::Checkouts,
        icon: icons::BRANCH,
        about: "Extra checkouts that git worktree made. A branch stays in its repository when \
                its worktree goes. Merged ones have a tick. One with uncommitted files or \
                commits on no branch has no tick. Its delete saves that work as patches first.",
        keeps: Keeps::Young(CHECKOUTS_KEEP),
        min_bytes: 0,
        asks_git: true,
        find: worktrees,
    },
    Rule {
        id: "clones",
        title: "Duplicate clones",
        category: Category::Checkouts,
        icon: icons::COPY,
        about: "Second clones of a repository that has another clone on this Mac. A clone \
                stays while it holds a stash. None has a tick, so pick the ones you no longer \
                need. The delete of a clone first saves uncommitted files and commits that \
                the server did not have at the last fetch as patches.",
        keeps: Keeps::Young(CHECKOUTS_KEEP),
        min_bytes: 0,
        asks_git: true,
        find: clones,
    },
    Rule {
        id: "copies",
        title: "Copies of projects",
        category: Category::Checkouts,
        icon: icons::COPY,
        about: "Projects outside git where half of the files or more are the same as in another \
                folder, such as the source that a test run copied. The clone stays. Without a \
                clone the newest copy stays. None has a tick, so pick the ones you no longer \
                need.",
        keeps: Keeps::Young(CHECKOUTS_KEEP),
        min_bytes: 20 * MB,
        asks_git: true,
        find: repeats::copies,
    },
    Rule {
        id: "series",
        title: "Series of folders",
        category: Category::Builds,
        icon: icons::LAYERS,
        about: "Three or more folders or archives side by side whose names differ only in a \
                date, a hash or a number, such as the output of each test run. The newest one \
                stays. Each of the others can be the only copy of its files, so none has a tick. In a checkout \
                only folders that git ignores count.",
        keeps: Keeps::Young(TEMP_KEEPS),
        min_bytes: 40 * MB,
        asks_git: true,
        find: repeats::series,
    },
    Rule {
        id: "agent-scratch",
        title: "Agent scratch folders",
        category: Category::Agents,
        icon: icons::AGENT,
        about: "Temporary files that Claude Code sessions leave in /private/tmp and the \
                scratch folders of Antigravity tasks. One with a checkout whose work has no \
                copy has no tick. Its delete saves that work as patches first. macOS never \
                cleans the folders of Antigravity, so they have no tick.",
        keeps: Keeps::Young(TEMP_KEEPS),
        min_bytes: MB,
        asks_git: true,
        find: agent_scratch,
    },
    Rule {
        id: "temp-files",
        title: "Old temporary files",
        category: Category::Caches,
        icon: icons::ARCHIVE,
        about: "Files that apps, tests and scripts left in the temporary folders of macOS. \
                macOS deletes them itself three days after their last use. A checkout whose \
                work has no copy has no tick. Its delete saves that work as patches first.",
        keeps: Keeps::Young(TEMP_KEEPS),
        min_bytes: MB,
        asks_git: true,
        find: temp_files,
    },
    Rule {
        id: "ci",
        title: "CI caches",
        category: Category::Ci,
        icon: icons::SERVER,
        about: "Build caches and runner workspaces of the self-hosted GitHub runners. \
                The next job clones and builds again. A workspace waits while its runner \
                works, a cache while any runner does.",
        keeps: Keeps::Nothing,
        min_bytes: MB,
        asks_git: false,
        find: ci,
    },
    Rule {
        id: "browser-clones",
        title: "Browser code-sign copies",
        category: Category::Browsers,
        icon: icons::GLOBE,
        about: "Copies of Chrome and other apps that macOS makes to check their signature. \
                The app deletes its copy when it quits normally. Copies from crashes stay.",
        keeps: Keeps::Nothing,
        min_bytes: 0,
        asks_git: false,
        find: browser_clones,
    },
    Rule {
        id: "app-caches",
        title: "App caches",
        category: Category::Caches,
        icon: icons::ARCHIVE,
        about: "Caches in ~/Library/Caches. Each app fills its cache again when it needs it. \
                A cache of a running app waits.",
        keeps: Keeps::InUse(Duration::from_secs(10 * 60)),
        min_bytes: 100 * MB,
        asks_git: false,
        find: app_caches,
    },
    Rule {
        id: "metal-archives",
        title: "Metal archive folders",
        category: Category::Caches,
        icon: icons::LAYERS,
        about: "macOS makes one folder for each Metal binary archive that a process opens. \
                Apps and tests that draw with the GPU leave a new folder at each launch. \
                Folders changed in the last day stay.",
        keeps: Keeps::Nothing,
        min_bytes: MB,
        asks_git: false,
        find: metal_archives,
    },
    Rule {
        id: "package-caches",
        title: "Package manager caches",
        category: Category::Caches,
        icon: icons::PACKAGE,
        about: "Files that package managers and developer tools keep, such as npm, uv, \
                Homebrew, NuGet, CocoaPods and LLDB. The tools download or compute them \
                again. Packages that projects link to have no tick.",
        keeps: Keeps::InUse(Duration::from_secs(10 * 60)),
        min_bytes: 50 * MB,
        asks_git: false,
        find: package_caches,
    },
    Rule {
        id: "cargo",
        title: "Cargo downloads",
        category: Category::Toolchains,
        icon: icons::CRATE,
        about: "Git checkouts and crate sources that Cargo unpacked. The next build fetches \
                the ones it needs. Those that no build used for three days can go at any \
                time. The others wait while Cargo runs.",
        keeps: Keeps::Nothing,
        min_bytes: MB,
        asks_git: false,
        find: cargo,
    },
    Rule {
        id: "gradle",
        title: "Gradle caches",
        category: Category::Toolchains,
        icon: icons::LAYERS,
        about: "Build results, daemon logs and versions other than the two newest. Gradle \
                makes or downloads them again. Its downloaded dependencies have no tick.",
        keeps: Keeps::InUse(Duration::from_secs(20 * 60)),
        min_bytes: MB,
        asks_git: false,
        find: gradle,
    },
    Rule {
        id: "rust-toolchains",
        title: "Old Rust toolchains",
        category: Category::Toolchains,
        icon: icons::CODE,
        about: "Rust toolchains that no rust-toolchain file pins and no process uses. \
                rustup installs a toolchain again when a project asks for it.",
        keeps: Keeps::Nothing,
        min_bytes: 0,
        asks_git: false,
        find: rust_toolchains,
    },
    Rule {
        id: "ides",
        title: "Old IDE versions",
        category: Category::Toolchains,
        icon: icons::CODE,
        about: "Settings, plugins and logs of Android Studio and JetBrains versions that have \
                a newer version here and are not installed any more.",
        keeps: Keeps::InUse(Duration::from_secs(7 * 24 * 3_600)),
        min_bytes: MB,
        asks_git: false,
        find: old_ides,
    },
    Rule {
        id: "xcode",
        title: "Xcode leftovers",
        category: Category::Xcode,
        icon: icons::PHONE,
        about: "DerivedData, compiled Clang modules, simulator runtimes with no simulator, \
                data of deleted simulators and old device support files. Xcode makes or \
                downloads them again. A runtime has no tick when macOS can't list the \
                simulators.",
        keeps: Keeps::InUse(Duration::from_secs(20 * 60)),
        min_bytes: MB,
        asks_git: false,
        find: xcode,
    },
    Rule {
        id: "android",
        title: "Android SDK extras",
        category: Category::Android,
        icon: icons::ANDROID,
        about: "NDK and build tools versions older than the two newest and system images \
                that no emulator uses. The SDK manager downloads them again.",
        keeps: Keeps::Nothing,
        min_bytes: MB,
        asks_git: false,
        find: android,
    },
    Rule {
        id: files::AT_HOME,
        title: "Big old files",
        category: Category::Files,
        icon: icons::HISTORY,
        about: "Files of 100 MB or more in your folders that nothing changed or moved for long. \
                macOS notes only some reads, so a file in use can have a row. Each can be the \
                only copy, so none has a tick. The data of apps, the libraries of Photos and \
                other apps, git repositories and build folders have no row.",
        keeps: Keeps::Young(FILES_KEEP),
        min_bytes: 0,
        asks_git: false,
        find: files::at_home,
    },
    Rule {
        id: files::ON_DISKS,
        title: "Big old files on attached disks",
        category: Category::Files,
        icon: icons::DISK,
        about: "Files of 100 MB or more on USB disks and other attached disks that nothing \
                changed or moved for long. macOS notes only some reads, so a file in use can \
                have a row. Each can be the only copy, so none has a tick. Cransweep never reads a \
                network share, a disk image or a disk with backups of Time Machine.",
        keeps: Keeps::Young(FILES_KEEP),
        min_bytes: 0,
        asks_git: false,
        find: files::on_disks,
    },
];

pub fn rule(id: &str) -> Option<&'static Rule> {
    active().iter().find(|rule| rule.id == id)
}

/// The rules of this run: all of them, or only those whose ids the comma
/// separated list in `CRANSWEEP_RULES` names. The delete robot keeps the
/// other rules, and the data they would find, out of its window.
pub fn active() -> &'static [Rule] {
    static ACTIVE: OnceLock<Vec<Rule>> = OnceLock::new();
    ACTIVE.get_or_init(|| match std::env::var("CRANSWEEP_RULES") {
        Ok(list) => {
            let ids: Vec<&str> = list.split(',').map(str::trim).collect();
            RULES
                .iter()
                .filter(|rule| ids.contains(&rule.id))
                .cloned()
                .collect()
        }
        Err(_) => RULES.to_vec(),
    })
}

// ---- Projects ------------------------------------------------------------

// Folders under home that hold no projects of the person, hold downloads
// that other rules own, or that macOS guards with a privacy prompt: a read
// of Desktop, Documents or Downloads by an app without the permission
// waits until the person answers the prompt.
const SKIP_AT_HOME: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Public",
    "Library",
    "Applications",
    "Movies",
    "Music",
    "Pictures",
    ".Trash",
    ".cargo",
    ".rustup",
    ".gradle",
    ".npm",
    ".bun",
    ".m2",
    ".cache",
    ".cocoapods",
    ".pub-cache",
    ".dartServer",
    ".espressif",
    ".lmstudio",
    ".ollama",
    ".android",
    ".local",
    ".vscode",
    ".docker",
    "ci-cache",
    "actions-runner",
    "go",
    patch::FOLDER,
];
const HIDDEN_ALLOWED: &[&str] = &[".codex", ".gemini", ".claude", ".worktrees"];
const AGENT_FOLDERS: &[&str] = &[".codex", ".gemini", ".claude"];
const SKIP_ANYWHERE: &[&str] = &["node_modules", ".git", ".svn", ".hg"];
const MAX_DEPTH: usize = 8;

// A folder with a `.git` entry.
pub(crate) struct Checkout {
    pub(crate) path: PathBuf,
    pub(crate) kind: Kind,
    /// Another checkout holds it.
    pub(crate) nested: bool,
}

struct Build {
    folder: PathBuf,
    project: PathBuf,
    kind: &'static str,
    /// The project is in a git checkout.
    in_git: bool,
}

// What the walk of the home folder found.
pub(crate) struct Tree {
    builds: Vec<Build>,
    pub(crate) checkouts: Vec<Checkout>,
    /// The folders with a project that are in no checkout.
    pub(crate) projects: Vec<PathBuf>,
    pub(crate) series: Vec<Series>,
    pub(crate) copies: OnceLock<Vec<ProjectCopy>>,
    /// The size of each build folder and of each member of a series, measured
    /// by the first rule that asks.
    sizes: HashMap<PathBuf, OnceLock<Size>>,
}

impl Tree {
    fn walk(home: &Path, mounts: &HashSet<PathBuf>) -> Self {
        let mut builds = Vec::new();
        let mut checkouts = Vec::new();
        let mut projects = Vec::new();
        let mut series = Vec::new();
        let mut stack = vec![(home.to_path_buf(), 0usize, false)];
        while let Some((dir, depth, nested)) = stack.pop() {
            // A home folder in git, for dotfiles, is no project.
            let kind = if depth > 0 {
                checkout::kind(&dir)
            } else {
                None
            };
            let inside = nested || kind.is_some();
            if let Some(kind) = kind {
                checkouts.push(Checkout {
                    path: dir.clone(),
                    kind,
                    nested,
                });
            }
            let (folders, files) = fsutil::entries(&dir);
            // The chats and files of agents can have no copy.
            let repeats = depth > 0
                && !dir
                    .strip_prefix(home)
                    .unwrap_or(&dir)
                    .components()
                    .any(|part| AGENT_FOLDERS.iter().any(|agent| part.as_os_str() == *agent));
            if repeats && !inside && repeats::is_project(&files, &folders) {
                projects.push(dir.clone());
            }
            let mut siblings = Vec::new();
            for child in folders {
                if mounts.contains(&child) {
                    continue;
                }
                let child_name = name(&child);
                let kind = build_kind(&dir, &child_name)
                    .or_else(|| is_cargo_output(&child).then_some(CARGO_OUTPUT));
                if let Some(kind) = kind {
                    builds.push(Build {
                        folder: child,
                        project: dir.clone(),
                        kind,
                        in_git: inside,
                    });
                    continue;
                }
                if depth == 0 && SKIP_AT_HOME.contains(&child_name.as_str()) {
                    continue;
                }
                if SKIP_ANYWHERE.contains(&child_name.as_str()) {
                    continue;
                }
                if child_name.starts_with('.') && !HIDDEN_ALLOWED.contains(&child_name.as_str()) {
                    // Such as the work folders of agents in a checkout.
                    if repeats && inside {
                        let (folders, files) = fsutil::entries(&child);
                        series.extend(repeats::series_in(&child, &folders, &files, inside));
                    }
                    continue;
                }
                if child_name.ends_with(".app") || child_name.ends_with(".photoslibrary") {
                    continue;
                }
                siblings.push(child.clone());
                if depth + 1 < MAX_DEPTH {
                    stack.push((child, depth + 1, inside));
                }
            }
            if repeats {
                series.extend(repeats::series_in(&dir, &siblings, &files, inside));
            }
        }
        checkouts.sort_by(|a, b| a.path.cmp(&b.path));
        let sizes = builds
            .iter()
            .map(|build| &build.folder)
            .chain(series.iter().flat_map(Series::folders))
            .map(|folder| (folder.clone(), OnceLock::new()))
            .collect();
        Self {
            builds,
            checkouts,
            projects,
            series,
            copies: OnceLock::new(),
            sizes,
        }
    }
}

// ---- Build folders -------------------------------------------------------

const NPM_PACKAGES: &str = "npm packages";
const GODOT_IMPORTS: &str = "Godot import cache";
/// A Cargo target folder with a name or a place of its own.
const CARGO_OUTPUT: &str = "Cargo output";

fn builds(env: &Env) -> Vec<Item> {
    let builds: Vec<&Build> = env
        .tree()
        .builds
        .iter()
        .filter(|build| nuke::guard(&build.folder).is_ok())
        .collect();
    build_rows(env, "builds", &builds)
}

fn disk_builds(env: &Env) -> Vec<Item> {
    disk_build_rows(env, &files::builds_on_disks(env))
}

/// The rows of those of `folders` on attached disks that hold build output now.
pub(crate) fn disk_build_rows(env: &Env, folders: &[PathBuf]) -> Vec<Item> {
    let builds: Vec<Build> = folders
        .iter()
        .filter_map(|folder| {
            let project = folder.parent()?.to_path_buf();
            Some(Build {
                kind: build_output(folder)?,
                in_git: project.ancestors().any(|dir| dir.join(".git").exists()),
                folder: folder.clone(),
                project,
            })
        })
        .collect();
    build_rows(env, files::BUILDS, &builds.iter().collect::<Vec<_>>())
        .into_iter()
        .map(|item| {
            let folder = item.paths[0].clone();
            let ci = used_by_ci(env, &folder);
            Item {
                action: Action::RemoveBuild { path: folder },
                ..item.busy(ci)
            }
        })
        .collect()
}

// Why a CI job can need the build folder: its own runner works, or any runner
// does and the folder is in a shared cache.
fn used_by_ci(env: &Env, folder: &Path) -> Option<String> {
    let runner = folder
        .ancestors()
        .find(|dir| name(dir) == "_work")
        .and_then(Path::parent);
    if runner.is_some_and(|runner| env.used_by_job(runner)) {
        return Some("its runner works".to_owned());
    }
    let shared = folder
        .components()
        .any(|part| part.as_os_str() == "ci-cache");
    (shared && env.running("Runner.Worker")).then(|| "a CI job is running".to_owned())
}

fn build_rows(env: &Env, rule: &str, builds: &[&Build]) -> Vec<Item> {
    fsutil::parallel(builds, |build| {
        let Build {
            folder,
            project,
            kind,
            in_git,
        } = build;
        let state = git_state(project, &name(folder));
        if state == GitState::Tracked {
            return None;
        }
        let editor =
            (*kind == GODOT_IMPORTS && env.running("Godot")).then(|| "Godot is running".to_owned());
        let item = Item::new(
            rule,
            &folder.to_string_lossy(),
            // The folder above such output is often no project.
            if *kind == CARGO_OUTPUT && name(folder) != "target" {
                format!("{}  {kind}", name(folder))
            } else {
                format!("{}  {kind}", name(project))
            },
            Action::Remove(vec![folder.clone()]),
        )
        .with_detail(tilde(folder))
        .busy(editor)
        .busy(env.used_by(folder));
        Some(if *kind == NPM_PACKAGES {
            item.optional(true)
                .with_note("The project needs an install by its package manager afterwards.")
        } else if let Some(other) = (*kind == CARGO_OUTPUT)
            .then(|| not_from_cargo(folder))
            .flatten()
        {
            item.optional(true)
                .with_note(format!("It also holds {other}, which Cargo does not make."))
        } else if *kind == CARGO_OUTPUT && !project.join("Cargo.toml").is_file() {
            // Such as the build of a test run in a folder with its results.
            item.optional(true)
                .with_note("It is outside its project. A new build can differ from this one.")
        } else if *in_git && state != GitState::Ignored {
            item.optional(true)
                .with_note("Git does not ignore this folder, so it can hold source files.")
        } else if !in_git {
            // Such as the copy of a project that a test run kept.
            item.optional(true).with_note(
                "The project is in no git checkout. A new build can differ from this one.",
            )
        } else {
            item
        })
    })
    .into_iter()
    .flatten()
    .collect()
}

/// The kind of build output that `folder` holds, when it is a folder with some.
pub fn build_output(folder: &Path) -> Option<&'static str> {
    if !fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) {
        return None;
    }
    build_kind(folder.parent()?, &name(folder))
        .or_else(|| is_cargo_output(folder).then_some(CARGO_OUTPUT))
}

/// The build system whose output a folder named `child` in `parent` is.
pub fn build_kind(parent: &Path, child: &str) -> Option<&'static str> {
    let has = |file: &str| parent.join(file).is_file();
    let gradle = || {
        has("build.gradle")
            || has("build.gradle.kts")
            || has("settings.gradle")
            || has("settings.gradle.kts")
    };
    match child {
        "target" if has("Cargo.toml") => Some("Cargo target"),
        "build" if has("pubspec.yaml") => Some("Flutter build"),
        ".dart_tool" if has("pubspec.yaml") => Some("Dart tool folder"),
        "build" if gradle() => Some("Gradle build"),
        ".cxx" if gradle() => Some("Android native build"),
        "build" if has("CMakeLists.txt") => Some("CMake build"),
        ".build" if has("Package.swift") => Some("SwiftPM build"),
        ".godot" if has("project.godot") => Some(GODOT_IMPORTS),
        // Without a lock file an install can bring other versions.
        "node_modules"
            if has("package.json")
                && [
                    "package-lock.json",
                    "pnpm-lock.yaml",
                    "yarn.lock",
                    "bun.lock",
                    "bun.lockb",
                ]
                .into_iter()
                .any(has) =>
        {
            Some(NPM_PACKAGES)
        }
        _ => None,
    }
}

/// Whether Cargo writes its output to `folder`, whatever its name is, such as
/// the folder in `CARGO_TARGET_DIR`. Cargo puts both files in a target folder
/// that it makes. It makes no tag in a folder that was there before.
pub(crate) fn is_cargo_output(folder: &Path) -> bool {
    folder.join(".rustc_info.json").is_file()
        && fs::read_to_string(folder.join("CACHEDIR.TAG")).is_ok_and(|tag| {
            tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55")
                && tag.contains("created by cargo")
        })
}

// The first entry of a Cargo target folder that Cargo does not make.
fn not_from_cargo(folder: &Path) -> Option<String> {
    let mut entries: Vec<_> = match fs::read_dir(folder) {
        Ok(entries) => entries.flatten().collect(),
        Err(_) => return Some("files that Cransweep can't read".to_owned()),
    };
    entries.sort_by_key(|entry| entry.file_name());
    entries.into_iter().find_map(|entry| {
        let path = entry.path();
        let entry_name = name(&path);
        let from_cargo = match entry_name.as_str() {
            "CACHEDIR.TAG"
            | ".rustc_info.json"
            | ".rustdoc_fingerprint.json"
            | ".future-incompat-report.json"
            | ".DS_Store" => true,
            "doc" | "package" | "tmp" | "cargo-timings" => path.is_dir(),
            // The folder of a profile, such as `debug`.
            _ if path.join(".cargo-lock").is_file() => true,
            // The folder of a target platform holds profiles.
            _ if path.join("CACHEDIR.TAG").is_file() => return not_from_cargo(&path),
            _ => false,
        };
        (!from_cargo).then_some(entry_name)
    })
}

// What git says about a folder with the name of build output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GitState {
    /// Git has files of it: the folder is source, such as the build scripts
    /// of the Flutter engine.
    Tracked,
    Ignored,
    /// The folder is new to git, or git can't read the repository.
    Unknown,
}

fn git_state(parent: &Path, child: &str) -> GitState {
    match checkout::git(parent, &["ls-files", "--", child]) {
        Some(listed) if !listed.trim().is_empty() => GitState::Tracked,
        Some(_) if checkout::git(parent, &["check-ignore", "-q", "--", child]).is_some() => {
            GitState::Ignored
        }
        _ => GitState::Unknown,
    }
}

// ---- Worktrees and clones ------------------------------------------------

const CODEX_WORKTREES: &str = ".codex/worktrees";

fn worktrees(env: &Env) -> Vec<Item> {
    let codex = env.path(CODEX_WORKTREES);
    let trees: Vec<(&Path, &Path)> = env
        .tree()
        .checkouts
        .iter()
        .filter(|checkout| !checkout.path.starts_with(&codex))
        .filter(|checkout| nuke::guard(&checkout.path).is_ok())
        .filter_map(|checkout| match &checkout.kind {
            Kind::Worktree { repo, .. } => Some((checkout.path.as_path(), repo.as_path())),
            Kind::Clone | Kind::Bare => None,
        })
        .collect();
    fsutil::parallel(&trees, |(path, repo)| {
        let branch = checkout::branch(path);
        let progress = checkout::progress(path);
        let merged = matches!(progress, Progress::Merged { .. } | Progress::Gone);
        Item::new(
            "worktrees",
            &path.to_string_lossy(),
            format!("{}  {}", name(repo), name(path)),
            Action::RemoveWorktree {
                path: path.to_path_buf(),
            },
        )
        .busy(env.used_by(path))
        .optional(branch.is_none() || !merged)
        .with_note(branch_note(branch.as_deref(), &progress))
    })
}

// What happens to the commits of a worktree that goes.
fn branch_note(branch: Option<&str>, progress: &Progress) -> String {
    let state = match progress {
        Progress::Merged { main } => format!("{main} has all its commits"),
        Progress::Gone => "the server deleted it after a push".to_owned(),
        Progress::Ahead { main, commits: 1 } => format!("{main} lacks 1 of its commits"),
        Progress::Ahead { main, commits } => format!("{main} lacks {commits} of its commits"),
        Progress::Unknown => "there is no main branch to compare with".to_owned(),
    };
    match branch {
        Some(branch) => format!("Branch {branch} stays in the repository: {state}."),
        None => format!("No branch is checked out: {state}."),
    }
}

// Clones of one repository, the one that stays first: the one with the most
// worktrees, then the one whose HEAD moved last.
fn clones(env: &Env) -> Vec<Item> {
    let tree = env.tree();
    let all: Vec<&Path> = tree
        .checkouts
        .iter()
        .filter(|checkout| checkout.kind == Kind::Clone)
        .map(|checkout| checkout.path.as_path())
        .collect();
    let lenders = object_lenders(&all);
    let own: Vec<&Path> = tree
        .checkouts
        .iter()
        // A clone inside another checkout is a dependency of it.
        .filter(|checkout| checkout.kind == Kind::Clone && !checkout.nested)
        .map(|checkout| checkout.path.as_path())
        .collect();
    let mut groups: BTreeMap<String, Vec<&Path>> = BTreeMap::new();
    for (path, origin) in own
        .iter()
        .zip(fsutil::parallel(&own, |path| checkout::origin(path)))
    {
        if let Some(origin) = origin {
            groups.entry(origin).or_default().push(path);
        }
    }
    let mut pairs = Vec::new();
    for (origin, mut paths) in groups {
        paths.sort_by_key(|path| {
            let git = path.join(".git");
            let moved = fs::metadata(git.join("logs/HEAD"))
                .and_then(|meta| meta.modified())
                .ok();
            std::cmp::Reverse((subdirs(&git.join("worktrees")).len(), moved))
        });
        let kept = paths.remove(0);
        pairs.extend(
            paths
                .into_iter()
                .filter(|path| nuke::guard(path).is_ok())
                .map(|path| (origin.clone(), path, kept)),
        );
    }
    fsutil::parallel(&pairs, |(origin, path, kept)| {
        let lends = lenders
            .iter()
            .any(|lender| lender.starts_with(path))
            .then(|| "another clone reads its objects".to_owned());
        Item::new(
            "clones",
            &path.to_string_lossy(),
            format!("{}  second clone", name(path)),
            Action::RemoveClone {
                path: path.to_path_buf(),
                kept: kept.to_path_buf(),
            },
        )
        .busy(lends)
        .busy(env.used_by(path))
        .optional(true)
        .with_note(format!(
            "{} stays. Both are clones of {origin}.",
            tilde(kept)
        ))
    })
}

// The object folders that `clones` read from other repositories, which
// `git clone --shared` and `--reference` set up.
fn object_lenders(clones: &[&Path]) -> Vec<PathBuf> {
    clones
        .iter()
        .filter_map(|clone| {
            let objects = clone.join(".git/objects");
            let text = fs::read_to_string(objects.join("info/alternates")).ok()?;
            Some(
                text.lines()
                    .filter_map(|line| objects.join(line.trim()).canonicalize().ok())
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
        .collect()
}

// ---- Agents --------------------------------------------------------------

fn codex_worktrees(env: &Env) -> Vec<Item> {
    fsutil::parallel(&subdirs(&env.path(CODEX_WORKTREES)), |task| {
        let key = name(task);
        // A task folder is a worktree or holds some.
        let mut projects: Vec<String> = std::iter::once(task.clone())
            .chain(subdirs(task))
            .filter_map(|dir| match checkout::kind(&dir)? {
                Kind::Worktree { repo, .. } => Some(name(&repo)),
                Kind::Clone | Kind::Bare => Some(name(&dir)),
            })
            .collect();
        projects.dedup();
        Item::new(
            "codex-worktrees",
            &key,
            format!("{key}  {}", projects.join(", ")).trim_end(),
            Action::RemoveWorktree { path: task.clone() },
        )
        .busy(env.used_by(task))
    })
}

fn agent_scratch(env: &Env) -> Vec<Item> {
    let root = fsutil::claude_scratch();
    let mut found = scratch_folders(env, &root);
    found.extend(shared_scratch(env, &root));
    found.extend(antigravity_scratch(env));
    found
}

// The entries of `root` outside its session folders. Agents chose their
// names, so several sessions can use one.
fn shared_scratch(env: &Env, root: &Path) -> Vec<Item> {
    temp_entries(env, "agent-scratch", root, &|entry| {
        fsutil::holds_sessions(&name(entry), &env.home)
    })
}

// The scratch folder of each Antigravity task, `brain/<task>/scratch`. The
// chat, the plans and the pictures of a task are beside it and have no rule.
fn antigravity_scratch(env: &Env) -> Vec<Item> {
    subdirs(&env.path(".gemini"))
        .into_iter()
        .map(|app| app.join("brain"))
        .filter(|brain| brain.is_dir())
        .flat_map(|brain| subdirs(&brain))
        .map(|task| (short_id(&name(&task)).to_owned(), task.join("scratch")))
        .filter(|(_, scratch)| scratch.is_dir())
        .map(|(task, scratch)| {
            Item::new(
                "agent-scratch",
                &scratch.to_string_lossy(),
                format!("Antigravity task  {task}"),
                Action::RemoveWorktree {
                    path: scratch.clone(),
                },
            )
            .busy(env.used_by(&scratch))
            .busy(env.holds_open(&scratch))
            .optional(true)
            .with_note(
                "The chat of the task stays. This folder can hold the only copy of scripts, \
                 recordings and results.",
            )
        })
        .collect()
}

// The session folders under `root`: `<project path with dashes>/<session>`,
// and `<user>/<session>` or `s/<session>`.
fn scratch_folders(env: &Env, root: &Path) -> Vec<Item> {
    let sessions: Vec<(String, PathBuf)> = subdirs(root)
        .into_iter()
        .filter_map(|group| {
            let entry = name(&group);
            if !fsutil::holds_sessions(&entry, &env.home) {
                return None;
            }
            let project = if entry.starts_with('-') {
                entry
                    .rsplit_once("-projects-")
                    .map_or(entry.as_str(), |(_, last)| last)
                    .trim_start_matches('-')
                    .to_owned()
            } else {
                "Claude session".to_owned()
            };
            Some((project, group))
        })
        .flat_map(|(project, group)| {
            subdirs(&group)
                .into_iter()
                .map(move |session| (project.clone(), session))
        })
        .collect();
    fsutil::parallel(&sessions, |(project, session)| {
        Item::new(
            "agent-scratch",
            &session.to_string_lossy(),
            format!("{project}  {}", short_id(&name(session))),
            Action::RemoveWorktree {
                path: session.clone(),
            },
        )
        .busy(env.used_by(session))
    })
}

// ---- Temporary files -----------------------------------------------------

// An entry this large gets a row of its own.
const LARGE_TEMP: u64 = 50 * MB;
// This many entries with one name and other random endings get one row.
const FAMILY: usize = 10;

fn temp_files(env: &Env) -> Vec<Item> {
    const RULE: &str = "temp-files";
    let own = output("getconf", &["DARWIN_USER_TEMP_DIR"]).map(|path| {
        let path = PathBuf::from(path.trim());
        path.canonicalize().unwrap_or(path)
    });
    let mut found = Vec::new();
    if let Some(own) = own {
        found.extend(temp_entries(env, RULE, &own, &|_| false));
    }
    let agents = fsutil::claude_scratch();
    found.extend(temp_entries(
        env,
        RULE,
        Path::new(fsutil::SHARED_TEMP),
        &|entry| entry == agents,
    ));
    found
}

// The entries of the temporary folder `root` that nothing uses, of any age,
// as items of `rule`. A large one shows when something uses it. `not_mine`
// tells the entries that something else covers. `temp_rows` gives the old ones
// their rows.
fn temp_entries(env: &Env, rule: &str, root: &Path, not_mine: &dyn Fn(&Path) -> bool) -> Vec<Item> {
    use std::os::unix::fs::MetadataExt;
    // Without both lists nothing is known to be free.
    if env.open_files().is_empty() || env.processes.is_empty() {
        return Vec::new();
    }
    let Ok(home) = fs::metadata(&env.home) else {
        return Vec::new();
    };
    let entries: Vec<PathBuf> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !env.mounts.contains(&entry.path()))
        .filter(|entry| {
            entry
                .metadata()
                .is_ok_and(|meta| meta.uid() == home.uid() && (meta.is_dir() || meta.is_file()))
        })
        .map(|entry| entry.path())
        .filter(|path| !not_mine(path) && nuke::guard(path).is_ok())
        .collect();
    let used = env.used_entries(root);
    let sizes = fsutil::parallel(&entries, |entry| fsutil::measure(entry));
    let mut found = Vec::new();
    for (entry, size) in entries.into_iter().zip(sizes) {
        // An app that still runs can hold a socket for days.
        if size.socket || size.bytes == 0 {
            continue;
        }
        let user = used.get(&name(&entry));
        let mut item = if !size.repositories.is_empty()
            || (user.is_some() && size.bytes >= LARGE_TEMP)
        {
            temp_entry(rule, entry.clone()).busy(user.map(|program| format!("{program} uses it")))
        } else if user.is_none() {
            Item::new(
                rule,
                &entry.to_string_lossy(),
                name(&entry),
                Action::Remove(vec![entry.clone()]),
            )
        } else {
            continue;
        };
        item.loose = true;
        env.measured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(entry, size);
        found.push(item);
    }
    found
}

// The rows of the old entries of temporary folders in `items`: families of ten
// or more in one row each, large ones and those with a checkout one by one, the
// rest of each folder in one row. Other items keep their rows.
fn temp_rows(rule: &str, items: Vec<Item>) -> Vec<Item> {
    let mut rows = Vec::new();
    let mut single = Vec::new();
    let mut families: BTreeMap<(PathBuf, String, usize), Vec<Item>> = BTreeMap::new();
    for item in items {
        let entry = match &item.action {
            Action::Remove(paths) if item.loose => paths.first().cloned(),
            _ => None,
        };
        let Some(entry) = entry else {
            rows.push(item);
            continue;
        };
        let root = entry.parent().unwrap_or(&entry).to_path_buf();
        match family(&name(&entry)) {
            Some((stem, length)) => families
                .entry((root, stem.to_owned(), length))
                .or_default()
                .push(item),
            None => single.push((root, item)),
        }
    }
    for ((root, stem, length), members) in families {
        let bytes: u64 = members.iter().map(|item| item.bytes).sum();
        if members.len() < FAMILY || bytes < LARGE_TEMP {
            single.extend(members.into_iter().map(|item| (root.clone(), item)));
            continue;
        }
        let label = format!("{} entries whose names start with {stem}", members.len());
        // Names with endings of another length are a family of their own.
        let key = root.join(format!("{stem}{length}"));
        rows.push(one_row(rule, &key, label, &root, members));
    }
    let mut small: BTreeMap<PathBuf, Vec<Item>> = BTreeMap::new();
    for (root, item) in single {
        if item.bytes < LARGE_TEMP {
            small.entry(root).or_default().push(item);
            continue;
        }
        // The delete asks git once more, as a checkout can come in.
        let action = Action::RemoveWorktree {
            path: item.paths[0].clone(),
        };
        rows.push(Item { action, ..item });
    }
    for (root, members) in small {
        let title = if rule == "agent-scratch" {
            "scratch folder of Claude Code"
        } else if root == Path::new(fsutil::SHARED_TEMP) {
            "shared temporary folder"
        } else {
            "temporary folder"
        };
        let label = format!("{} smaller entries of the {title}", members.len());
        rows.push(one_row(rule, &root, label, &root, members));
    }
    rows
}

// One row for the entries `members` of the folder `root`.
fn one_row(rule: &str, key: &Path, label: String, root: &Path, members: Vec<Item>) -> Item {
    let bytes = members.iter().map(|item| item.bytes).sum();
    let newest = members.iter().filter_map(|item| item.newest).max();
    let optional = members.iter().any(|item| item.optional);
    let paths = members.into_iter().flat_map(|item| item.paths).collect();
    let row = Item::new(rule, &key.to_string_lossy(), label, Action::Remove(paths))
        .with_detail(tilde(root));
    Item {
        bytes,
        newest,
        optional,
        ..row
    }
}

fn temp_entry(rule: &str, entry: PathBuf) -> Item {
    Item::new(
        rule,
        &entry.to_string_lossy(),
        name(&entry),
        Action::RemoveWorktree {
            path: entry.clone(),
        },
    )
}

// The name of a temporary entry without its random ending, and the length of
// that ending: `relaunch-` and 6 for `relaunch-LM1JTS`. An ending is random
// for sure only when many entries have one stem and endings of one length.
fn family(entry: &str) -> Option<(&str, usize)> {
    let at = entry.rfind(['-', '.', '_'])? + 1;
    let ending = &entry[at..];
    ((6..=12).contains(&ending.len())
        && ending.chars().all(|letter| letter.is_ascii_alphanumeric()))
    .then_some((&entry[..at], ending.len()))
}

// ---- CI ------------------------------------------------------------------

fn ci(env: &Env) -> Vec<Item> {
    let job = env
        .running("Runner.Worker")
        .then(|| "a CI job is running".to_owned());
    let mut found = Vec::new();
    for project in subdirs(&env.path("ci-cache")) {
        for cache in subdirs(&project) {
            let label = format!("{}  {}", name(&project), name(&cache));
            found.push(
                Item::new(
                    "ci",
                    &cache.to_string_lossy(),
                    label,
                    Action::Remove(vec![cache.clone()]),
                )
                .busy(job.clone()),
            );
        }
    }
    for runner in subdirs(&env.path("actions-runner")) {
        let work = runner.join("_work");
        if work.is_dir() {
            found.push(
                Item::new(
                    "ci",
                    &work.to_string_lossy(),
                    format!("{}  runner workspace", name(&runner)),
                    Action::Remove(vec![work.clone()]),
                )
                // The program of a job runs from the folder of its runner.
                .busy(
                    env.used_by_job(&runner)
                        .then(|| "its runner works".to_owned()),
                )
                .busy(env.used_by(&work)),
            );
        }
    }
    found
}

// ---- Browser code-sign copies --------------------------------------------

// The bundle id in a copy folder's name, the app's name and the path of its
// main executable inside the bundle.
const CLONED_APPS: &[(&str, &str, &str)] = &[
    (
        "com.google.Chrome",
        "Google Chrome",
        "Google Chrome.app/Contents/MacOS/Google Chrome",
    ),
    (
        "com.brave.Browser",
        "Brave Browser",
        "Brave Browser.app/Contents/MacOS/Brave Browser",
    ),
    (
        "com.microsoft.teams2",
        "Microsoft Teams",
        "Microsoft Teams.app/Contents/MacOS/",
    ),
    (
        "com.microsoft.edgemac",
        "Microsoft Edge",
        "Microsoft Edge.app/Contents/MacOS/",
    ),
];

const UNKNOWN_APP_KEEPS: Duration = Duration::from_secs(24 * 3_600);
// An app makes its copy as it starts. A busy Mac can take minutes for that.
const COPY_TAKES: Duration = Duration::from_secs(10 * 60);

// Whether one of the processes that started at `starts` uses a copy that was
// `made` then. The date of a copy can be a moment before its process, as `ps`
// tells the start in full seconds.
fn copy_in_use(starts: &[SystemTime], made: SystemTime) -> bool {
    starts.iter().any(|start| {
        let earliest = *start - Duration::from_secs(2);
        made >= earliest && made <= *start + COPY_TAKES
    })
}

fn browser_clones(env: &Env) -> Vec<Item> {
    // Without a list of processes no copy is known to be free.
    if env.processes.is_empty() {
        return Vec::new();
    }
    let Some(temp) = output("getconf", &["DARWIN_USER_TEMP_DIR"]) else {
        return Vec::new();
    };
    let Some(user_dir) = Path::new(temp.trim()).parent().map(Path::to_path_buf) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for folder in subdirs(&user_dir.join("X")) {
        let folder_name = name(&folder);
        let Some(bundle) = folder_name.strip_suffix(".code_sign_clone") else {
            continue;
        };
        let known = CLONED_APPS.iter().find(|(id, _, _)| *id == bundle);
        let app = known.map_or(bundle, |(_, app, _)| app);
        let starts = known.map(|(_, _, needle)| env.starts(needle));
        let mut stale = Vec::new();
        let mut kept = 0usize;
        for copy in subdirs(&folder) {
            let made = fs::symlink_metadata(&copy)
                .and_then(|meta| meta.modified())
                .ok();
            let in_use = match (&starts, made) {
                (_, None) => true,
                (Some(starts), Some(made)) => copy_in_use(starts, made),
                // An app Cransweep does not know: its process can't be
                // told, so copies of the last day stay.
                (None, Some(made)) => fsutil::younger(env.now, made, UNKNOWN_APP_KEEPS),
            };
            if in_use {
                kept += 1;
            } else {
                stale.push(copy);
            }
        }
        if stale.is_empty() {
            continue;
        }
        let (estimate, versions) = clone_estimate(&stale);
        let mut item = Item::new(
            "browser-clones",
            bundle,
            format!(
                "{app}  {} {}",
                stale.len(),
                if stale.len() == 1 { "copy" } else { "copies" }
            ),
            Action::Remove(stale),
        )
        .with_detail(tilde(&folder))
        .with_note(clone_note(versions, kept));
        item.paths = Vec::new();
        item.bytes = estimate;
        found.push(item);
    }
    found
}

fn clone_note(versions: usize, kept: usize) -> String {
    let versions = match versions {
        1 => "one app version".to_owned(),
        many => format!("{many} app versions"),
    };
    let kept = match kept {
        0 => "",
        1 => " One copy stays, as the running app uses it.",
        _ => " The copies of the running apps stay.",
    };
    format!(
        "The copies come from {versions}. APFS shares their blocks with each other, so the \
         size is an estimate.{kept}"
    )
}

// What deleting `copies` frees, about: one copy's size for each app version
// among them other than the installed one, whose blocks the app shares.
fn clone_estimate(copies: &[PathBuf]) -> (u64, usize) {
    let mut versions: Vec<(String, &PathBuf)> = Vec::new();
    for copy in copies {
        let version = clone_version(copy).unwrap_or_default();
        if !versions.iter().any(|(known, _)| *known == version) {
            versions.push((version, copy));
        }
    }
    let installed = installed_versions();
    let unique = versions.len();
    let bytes = versions
        .iter()
        .filter(|(version, _)| !installed.contains(version))
        .map(|(_, copy)| fsutil::measure(copy).bytes)
        .sum();
    (bytes, unique)
}

fn clone_version(copy: &Path) -> Option<String> {
    let bundle = subdirs(copy).into_iter().next()?;
    plist_version(&bundle.join("Contents/Info.plist"))
}

fn installed_versions() -> Vec<String> {
    CLONED_APPS
        .iter()
        .filter_map(|(_, app, _)| {
            plist_version(Path::new(&format!(
                "/Applications/{app}.app/Contents/Info.plist"
            )))
        })
        .collect()
}

// CFBundleShortVersionString of an XML property list.
fn plist_version(plist: &Path) -> Option<String> {
    let text = fs::read_to_string(plist).ok()?;
    let after = text.split("<key>CFBundleShortVersionString</key>").nth(1)?;
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")? + start;
    Some(after[start..end].trim().to_owned())
}

// ---- App caches ----------------------------------------------------------

// Cache folders of vendors that keep one folder per app inside.
const METAL_ARCHIVES_KEEP: Duration = Duration::from_secs(24 * 3_600);

fn metal_archives(env: &Env) -> Vec<Item> {
    let Some(cache) = output("getconf", &["DARWIN_USER_CACHE_DIR"]) else {
        return Vec::new();
    };
    let root = Path::new(cache.trim()).join("com.apple.gpuarchiver");
    let (stale, kept) = stale_archives(&root, env.now);
    if stale.is_empty() {
        return Vec::new();
    }
    let label = format!("{} archive folders", stale.len());
    vec![
        Item::new(
            "metal-archives",
            "gpuarchiver",
            label,
            Action::Remove(stale),
        )
        .with_detail(tilde(&root))
        .with_note(format!("{kept} folders changed in the last day stay.")),
    ]
}

// The `gpuarchiver-*` folders under `root` that did not change in the last
// day, and the count of the folders that did. No process keeps these folders
// open, so their age is the only sign of use.
fn stale_archives(root: &Path, now: SystemTime) -> (Vec<PathBuf>, usize) {
    let mut stale = Vec::new();
    let mut kept = 0;
    for folder in subdirs(root) {
        if !name(&folder).starts_with("gpuarchiver-") {
            continue;
        }
        let changed = [folder.clone(), folder.join("PersistentState")]
            .iter()
            .filter_map(|path| {
                fs::symlink_metadata(path)
                    .and_then(|meta| meta.modified())
                    .ok()
            })
            .max();
        let old = changed.is_some_and(|changed| {
            now.duration_since(changed)
                .is_ok_and(|age| age >= METAL_ARCHIVES_KEEP)
        });
        if old {
            stale.push(folder);
        } else {
            kept += 1;
        }
    }
    (stale, kept)
}

const VENDOR_CACHES: &[&str] = &["Google", "JetBrains", "BraveSoftware", "Mozilla"];
// Caches that another rule owns or macOS keeps.
// ms-playwright holds the browsers Playwright installed, which do not come
// back on their own.
const CACHE_SKIP: &[&str] = &[
    "Homebrew",
    "CloudKit",
    "Metadata",
    "pip-tools",
    "ms-playwright",
];
// A part of a cache name and a part of the command of the app that uses it.
const CACHE_APPS: &[(&str, &str)] = &[
    ("Chrome", "Google Chrome.app/Contents/MacOS"),
    ("AndroidStudio", "Android Studio.app"),
    ("RustRover", "RustRover.app"),
    ("IntelliJIdea", "IntelliJ IDEA"),
    ("Toolbox", "JetBrains Toolbox"),
    ("Brave", "Brave Browser.app"),
    ("sccache", "sccache"),
    ("Codex", "Codex.app"),
    ("claudefordesktop", "Claude.app"),
    ("slack", "Slack.app"),
    ("Slack", "Slack.app"),
    ("zoom", "zoom.us.app"),
    ("Spotify", "Spotify.app"),
    ("Firefox", "Firefox.app"),
];

fn app_caches(env: &Env) -> Vec<Item> {
    let root = env.path("Library/Caches");
    let mut found = Vec::new();
    for cache in subdirs(&root) {
        let cache_name = name(&cache);
        if cache_name.starts_with("com.apple.") || CACHE_SKIP.contains(&cache_name.as_str()) {
            continue;
        }
        let folders = if VENDOR_CACHES.contains(&cache_name.as_str()) {
            subdirs(&cache)
        } else {
            vec![cache]
        };
        for folder in folders {
            let label = tilde(&folder)
                .trim_start_matches("~/Library/Caches/")
                .to_owned();
            let busy = CACHE_APPS
                .iter()
                .find(|(part, needle)| label.contains(part) && env.running(needle))
                .map(|(_, needle)| format!("{} is running", app_name(needle)));
            found.push(
                Item::new(
                    "app-caches",
                    &label,
                    label.clone(),
                    Action::Remove(vec![folder]),
                )
                .busy(busy),
            );
        }
    }
    found
}

fn app_name(needle: &str) -> &str {
    needle.split(".app").next().unwrap_or(needle).trim()
}

// ---- Package manager caches ----------------------------------------------

const LINKED_PACKAGES: Option<&str> = Some(
    "Projects link to these packages. Each one needs an install by its package manager afterwards.",
);
// A label, the folder below home, the program that uses it and what a delete
// costs when it costs more than a download.
const PACKAGE_FOLDERS: &[(&str, &str, &str, Option<&str>)] = &[
    (
        "NuGet downloads",
        ".local/share/NuGet/http-cache",
        "dotnet",
        None,
    ),
    (
        "NuGet packages",
        ".nuget/packages",
        "dotnet",
        LINKED_PACKAGES,
    ),
    (
        "Dart and Flutter packages",
        ".pub-cache/hosted",
        "dart",
        LINKED_PACKAGES,
    ),
    ("Go modules", "go/pkg/mod", "go", LINKED_PACKAGES),
    ("LLDB module cache", ".lldb/module_cache", "lldb", None),
    (
        "Espressif tool archives",
        ".espressif/dist",
        "idf_tools.py",
        None,
    ),
];

fn package_caches(env: &Env) -> Vec<Item> {
    let mut found = Vec::new();
    let tools: [(&str, &str, &str, Option<Vec<&str>>); 6] = [
        ("uv", ".cache/uv", "uv ", Some(vec!["uv", "cache", "clean"])),
        ("npm", ".npm/_cacache", "npm ", None),
        ("bun", ".bun/install/cache", "bun ", None),
        // Only the download folder: `brew cleanup` would also delete old
        // installed versions.
        ("Homebrew", "Library/Caches/Homebrew", "brew ", None),
        ("gh", ".cache/gh", "/gh ", None),
        (
            "Dart analyzer",
            ".dartServer/.analysis-driver",
            "analysis_server",
            None,
        ),
    ];
    for (tool, relative, needle, command) in tools {
        let path = env.path(relative);
        if !path.exists() {
            continue;
        }
        let action = match command {
            Some(command) => Action::Run(command.into_iter().map(str::to_owned).collect()),
            None => Action::Remove(vec![path.clone()]),
        };
        let program = if tool == "Dart analyzer" {
            "dart"
        } else {
            tool
        };
        let busy = (env.running(needle) || env.runs_program(program))
            .then(|| format!("{program} is running"));
        found.push(
            Item::new("package-caches", tool, format!("{tool} cache"), action)
                .measured(vec![path])
                .busy(busy),
        );
    }
    for (label, relative, program, note) in PACKAGE_FOLDERS {
        let path = env.path(relative);
        if !path.is_dir() {
            continue;
        }
        let busy = env
            .runs_program(program)
            .then(|| format!("{program} is running"));
        let item = Item::new(
            "package-caches",
            relative,
            *label,
            Action::Remove(vec![path.clone()]),
        )
        .busy(busy)
        .busy(env.used_by(&path));
        found.push(match note {
            Some(note) => item.optional(true).with_note(*note),
            None => item,
        });
    }
    found.extend(cocoapods_specs(env));
    found
}

// The spec repository has over a million files. A walk through them takes a
// minute, so the size is an estimate from the number of files in the git index.
fn cocoapods_specs(env: &Env) -> Option<Item> {
    // A spec is smaller than a block.
    const BLOCK: u64 = 4_096;
    let path = env.path(".cocoapods/repos/cocoapods");
    let history = path.join(".git");
    let files = tracked_files(&history.join("index"))?;
    let busy = env
        .runs_program("pod")
        .then(|| "pod is running".to_owned())
        .or_else(|| env.used_by(&path));
    let mut item = Item::new(
        "package-caches",
        "cocoapods-specs",
        "CocoaPods spec repository",
        Action::Remove(vec![path.clone()]),
    )
    .busy(busy)
    .optional(true)
    .with_detail(tilde(&path))
    .with_note(
        "CocoaPods 1.8 and newer read the specs from a server. A Podfile that names the GitHub \
         repository of the specs clones it again. The size is an estimate.",
    );
    item.paths = Vec::new();
    item.bytes = fsutil::measure(&history).bytes + u64::from(files) * BLOCK;
    Some(item)
}

// The number of files in the git index `index`, from its header: "DIRC", the
// version and the number, 4 bytes each.
fn tracked_files(index: &Path) -> Option<u32> {
    use std::io::Read;
    let mut header = [0u8; 12];
    fs::File::open(index).ok()?.read_exact(&mut header).ok()?;
    let files = header[8..].try_into().ok()?;
    (&header[..4] == b"DIRC").then(|| u32::from_be_bytes(files))
}

// ---- Cargo ---------------------------------------------------------------

const CARGO_KEEPS: Duration = Duration::from_secs(3 * 24 * 3_600);

fn cargo(env: &Env) -> Vec<Item> {
    let busy =
        (env.running("/cargo ") || env.running("/rustc ")).then(|| "Cargo is building".to_owned());
    let last_use = cargo_last_use(env);
    let locked = Locked::by_builds(env);
    let mut found = Vec::new();
    for (relative, label) in [
        ("git/checkouts", "Git checkouts"),
        ("registry/src", "Unpacked crate sources"),
        ("registry/cache", "Downloaded crate archives"),
    ] {
        let root = env.path(".cargo").join(relative);
        // The checkouts of one repository, or the crates of one registry.
        let entries = subdirs(&root).into_iter().flat_map(|group| {
            fs::read_dir(group)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
        });
        // Cargo notes the use of an entry before a build reads it. It can't
        // in a sandbox that keeps the folder of Cargo read-only, so what the
        // builds of now lock is in use too.
        let (old, used): (Vec<PathBuf>, Vec<PathBuf>) = entries.partition(|entry| {
            last_use
                .get(entry)
                .is_some_and(|time| !fsutil::younger(env.now, *time, CARGO_KEEPS))
                && locked.as_ref().is_some_and(|locked| !locked.names(entry))
        });
        for (paths, label, busy) in [
            (old, format!("{label} that no build used for 3 days"), None),
            (used, label.to_owned(), busy.clone()),
        ] {
            if !paths.is_empty() {
                let count = paths.len();
                found.push(
                    Item::new("cargo", &label, label.clone(), Action::Remove(paths))
                        .with_detail(format!("{count} in {}", tilde(&root)))
                        .busy(busy),
                );
            }
        }
    }
    found
}

// What the lock files of the builds that run now name.
#[derive(Default)]
struct Locked {
    // `<name>-<version>` of each package.
    packages: HashSet<String>,
    // The commit of each git repository.
    commits: HashSet<String>,
}

impl Locked {
    // `None` when a build works in a folder that is not known.
    fn by_builds(env: &Env) -> Option<Self> {
        let builds = env.processes.iter().filter(|process| {
            process.command.contains("/cargo ")
                || process.command.contains("/rustc ")
                || process.program() == "cargo"
        });
        let mut folders = HashSet::new();
        for build in builds {
            folders.insert(build.folder.clone()?);
            let mut words = build.command.split(' ');
            if words.any(|word| word == "--manifest-path") {
                let folder = build.folder.as_ref()?;
                folders.insert(folder.join(Path::new(words.next()?).parent()?));
            }
        }
        // A member of a workspace has the lock file in a folder above.
        let files: HashSet<PathBuf> = folders
            .iter()
            .flat_map(|folder| folder.ancestors().map(|dir| dir.join("Cargo.lock")))
            .collect();
        let mut locked = Self::default();
        for text in files
            .iter()
            .filter_map(|file| fs::read_to_string(file).ok())
        {
            locked.add(&text);
        }
        Some(locked)
    }

    fn add(&mut self, lock_file: &str) {
        let value = |line: &str, key: &str| {
            let rest = line.strip_prefix(key)?.strip_prefix(" = \"")?;
            rest.strip_suffix('"').map(str::to_owned)
        };
        let mut package = String::new();
        for line in lock_file.lines() {
            if let Some(name) = value(line, "name") {
                package = name;
            } else if let Some(version) = value(line, "version") {
                self.packages.insert(format!("{package}-{version}"));
            } else if let Some(source) = value(line, "source")
                && let Some((_, commit)) = source.rsplit_once('#')
            {
                self.commits.insert(commit.to_owned());
            }
        }
    }

    // A checkout has the first digits of its commit as its name.
    fn names(&self, entry: &Path) -> bool {
        let entry = name(entry);
        self.packages.contains(entry.trim_end_matches(".crate"))
            || self.commits.iter().any(|commit| commit.starts_with(&entry))
    }
}

// When a build last used each checkout, crate and archive, from the database
// in which Cargo notes it.
fn cargo_last_use(env: &Env) -> HashMap<PathBuf, SystemTime> {
    const QUERY: &str = "\
        select 'git/checkouts/' || db.name || '/' || used.name, used.timestamp \
            from git_checkout used join git_db db on db.id = used.git_id \
        union all \
        select 'registry/src/' || registry.name || '/' || used.name, used.timestamp \
            from registry_src used join registry_index registry on registry.id = used.registry_id \
        union all \
        select 'registry/cache/' || registry.name || '/' || used.name, used.timestamp \
            from registry_crate used join registry_index registry on registry.id = used.registry_id";
    let home = env.path(".cargo");
    let database = home.join(".global-cache");
    if !database.is_file() {
        return HashMap::new();
    }
    let args = [
        "-readonly",
        "-separator",
        "\t",
        &database.to_string_lossy(),
        QUERY,
    ];
    output("sqlite3", &args)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (path, seconds) = line.rsplit_once('\t')?;
            let seconds = seconds.parse().ok()?;
            Some((
                home.join(path),
                SystemTime::UNIX_EPOCH + Duration::from_secs(seconds),
            ))
        })
        .collect()
}

// ---- Gradle --------------------------------------------------------------

fn gradle(env: &Env) -> Vec<Item> {
    let caches = env.path(".gradle/caches");
    let dists = env.path(".gradle/wrapper/dists");
    let mut versions: Vec<(Vec<u32>, String)> = subdirs(&caches)
        .iter()
        .chain(subdirs(&dists).iter())
        .filter_map(|dir| {
            let dir_name = name(dir);
            let version = dir_name
                .strip_prefix("gradle-")
                .and_then(|rest| rest.rsplit_once('-').map(|(version, _)| version))
                .unwrap_or(&dir_name)
                .to_owned();
            let parts: Option<Vec<u32>> =
                version.split('.').map(|part| part.parse().ok()).collect();
            Some((parts?, version))
        })
        .collect();
    versions.sort();
    versions.dedup();
    let newest: Vec<String> = versions
        .iter()
        .rev()
        .take(2)
        .map(|(_, version)| version.clone())
        .collect();
    let mut found: Vec<Item> = versions
        .into_iter()
        .filter(|(_, version)| !newest.contains(version))
        .map(|(_, version)| {
            let mut paths = Vec::new();
            let cache = caches.join(&version);
            if cache.is_dir() {
                paths.push(cache);
            }
            for dist in subdirs(&dists) {
                let dist_name = name(&dist);
                if dist_name.starts_with(&format!("gradle-{version}-")) {
                    paths.push(dist);
                }
            }
            let busy = env
                .running(&format!("gradle-{version}-"))
                .then(|| "a Gradle daemon of this version runs".to_owned());
            Item::new(
                "gradle",
                &version,
                format!("Gradle {version}"),
                Action::Remove(paths),
            )
            .busy(busy)
        })
        .collect();
    let busy = env
        .running("org.gradle.")
        .then(|| "Gradle is running".to_owned());
    for (relative, label) in [
        (".gradle/caches/build-cache-1", "Results of earlier builds"),
        (".gradle/daemon", "Daemon logs"),
        (".gradle/.tmp", "Temporary files"),
        (GRADLE_DEPENDENCIES, "Downloaded dependencies"),
    ] {
        let path = env.path(relative);
        if !path.is_dir() {
            continue;
        }
        let item =
            Item::new("gradle", relative, label, Action::Remove(vec![path])).busy(busy.clone());
        found.push(if relative == GRADLE_DEPENDENCIES {
            item.optional(true).with_note(
                "Each project downloads its dependencies again, which needs a network and \
                 the logins of private servers.",
            )
        } else {
            item
        });
    }
    found
}

const GRADLE_DEPENDENCIES: &str = ".gradle/caches/modules-2";

// ---- Rust toolchains -----------------------------------------------------

fn rust_toolchains(env: &Env) -> Vec<Item> {
    let Some(list) = output("rustup", &["toolchain", "list"]) else {
        return Vec::new();
    };
    let pinned = pinned_toolchains(env);
    let toolchains = env.path(".rustup/toolchains");
    let mut found = Vec::new();
    for line in list.lines() {
        let mut words = line.split_whitespace();
        let Some(toolchain) = words.next() else {
            continue;
        };
        if line.contains("(default)") || line.contains("active") {
            continue;
        }
        let channel = toolchain
            .strip_suffix("-aarch64-apple-darwin")
            .or_else(|| toolchain.strip_suffix("-x86_64-apple-darwin"))
            .unwrap_or(toolchain);
        // Floating channels follow updates; projects without a pin use them.
        if matches!(channel, "stable" | "beta" | "nightly") {
            continue;
        }
        // A custom toolchain, such as one espup installed, rustup can't
        // download again.
        if !rustup_can_install(channel) {
            continue;
        }
        if pinned.iter().any(|pin| pin == channel || pin == toolchain) {
            continue;
        }
        let busy = env
            .running(&format!("toolchains/{toolchain}/"))
            .then(|| "a process of this toolchain runs".to_owned());
        found.push(
            Item::new(
                "rust-toolchains",
                toolchain,
                toolchain,
                Action::Run(vec![
                    "rustup".into(),
                    "toolchain".into(),
                    "uninstall".into(),
                    toolchain.into(),
                ]),
            )
            .measured(vec![toolchains.join(toolchain)])
            .busy(busy),
        );
    }
    found
}

// Whether rustup downloads `channel` again on request: a version such as
// 1.96.1 or a dated nightly or beta.
fn rustup_can_install(channel: &str) -> bool {
    let dated = |rest: &str| rest.starts_with(|c: char| c.is_ascii_digit());
    channel.starts_with(|c: char| c.is_ascii_digit())
        || channel.strip_prefix("nightly-").is_some_and(dated)
        || channel.strip_prefix("beta-").is_some_and(dated)
}

// The channels that rust-toolchain files in the projects pin, the
// rust-toolchain-nightly.toml of Cranpose too.
fn pinned_toolchains(env: &Env) -> Vec<String> {
    let mut roots = Vec::new();
    for base in ["develop/projects", "develop", "files"] {
        for project in subdirs(&env.path(base)) {
            roots.push(project.clone());
            roots.extend(subdirs(&project));
        }
    }
    let mut pins = Vec::new();
    for root in roots {
        let files = fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| name(path).starts_with("rust-toolchain"));
        for file in files {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            for line in text.lines() {
                let line = line.trim();
                if let Some(value) = line.strip_prefix("channel") {
                    let value = value
                        .trim_start_matches([' ', '='])
                        .trim()
                        .trim_matches('"');
                    pins.push(value.to_owned());
                } else if !line.is_empty() && !line.contains('=') && !line.starts_with('[') {
                    pins.push(line.to_owned());
                }
            }
        }
    }
    pins.sort();
    pins.dedup();
    pins
}

// ---- IDEs ----------------------------------------------------------------

fn old_ides(env: &Env) -> Vec<Item> {
    let apps = [PathBuf::from("/Applications"), env.path("Applications")];
    old_ide_folders(env, &installed_ides(&apps))
}

// The names of the settings folders that the installed IDEs use, such as
// AndroidStudio2026.2.3.
fn installed_ides(apps: &[PathBuf]) -> Vec<String> {
    const KEY: &str = "\"dataDirectoryName\"";
    apps.iter()
        .flat_map(|folder| subdirs(folder))
        .filter_map(|app| fs::read_to_string(app.join("Contents/Resources/product-info.json")).ok())
        .flat_map(|text| {
            text.split(KEY)
                .skip(1)
                .filter_map(|rest| rest.split('"').nth(1).map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn old_ide_folders(env: &Env, installed: &[String]) -> Vec<Item> {
    let mut found = Vec::new();
    for vendor in ["Google", "JetBrains"] {
        let settings = env.path(&format!("Library/Application Support/{vendor}"));
        let versions: Vec<(String, Vec<u64>, PathBuf)> = subdirs(&settings)
            .into_iter()
            .filter_map(|folder| {
                let (product, version) = ide_version(&name(&folder))?;
                Some((product, version, folder))
            })
            .collect();
        for (product, version, folder) in &versions {
            let folder_name = name(folder);
            let newer = versions
                .iter()
                .any(|(other, newer, _)| other == product && newer > version);
            if !newer || installed.contains(&folder_name) {
                continue;
            }
            let mut paths = vec![folder.clone()];
            let logs = env.path(&format!("Library/Logs/{vendor}/{folder_name}"));
            if logs.is_dir() {
                paths.push(logs);
            }
            found.push(
                Item::new(
                    "ides",
                    &folder_name,
                    folder_name.clone(),
                    Action::Remove(paths),
                )
                .busy(env.used_by(folder))
                .optional(true)
                .with_note("It can hold scratch files that the newer version did not import."),
            );
        }
    }
    found
}

// The product and the version in the name of a settings folder.
fn ide_version(folder: &str) -> Option<(String, Vec<u64>)> {
    let digits = folder.find(|c: char| c.is_ascii_digit())?;
    let (product, version) = folder.split_at(digits);
    let valid = !product.is_empty()
        && version.contains('.')
        && version.chars().all(|c| c.is_ascii_digit() || c == '.');
    valid.then(|| (product.to_owned(), version_key(version)))
}

// ---- Xcode ---------------------------------------------------------------

fn xcode(env: &Env) -> Vec<Item> {
    let mut found = Vec::new();
    let xcode_running = env.running("Xcode.app/Contents/MacOS/Xcode");
    for derived in subdirs(&env.path("Library/Developer/Xcode/DerivedData")) {
        let label = format!("DerivedData  {}", name(&derived));
        let key = derived.to_string_lossy().into_owned();
        found.push(
            Item::new("xcode", &key, label, Action::Remove(vec![derived]))
                .busy(xcode_running.then(|| "Xcode is running".to_owned())),
        );
    }
    for support in [
        "iOS DeviceSupport",
        "watchOS DeviceSupport",
        "tvOS DeviceSupport",
    ] {
        let mut versions = subdirs(&env.path(&format!("Library/Developer/Xcode/{support}")));
        versions.sort_by_key(|dir| fs::metadata(dir).and_then(|meta| meta.modified()).ok());
        let old = versions.len().saturating_sub(2);
        for version in versions.into_iter().take(old) {
            let label = format!("{support}  {}", name(&version));
            let key = version.to_string_lossy().into_owned();
            found.push(Item::new(
                "xcode",
                &key,
                label,
                Action::Remove(vec![version]),
            ));
        }
    }
    let devices = env.path("Library/Developer/CoreSimulator/Devices");
    for device in subdirs(&devices) {
        if !device.join("device.plist").exists() {
            let label = format!("Data of a deleted simulator  {}", short_id(&name(&device)));
            let key = device.to_string_lossy().into_owned();
            found.push(Item::new(
                "xcode",
                &key,
                label,
                Action::Remove(vec![device]),
            ));
        }
    }
    if let Some(cache) = output("getconf", &["DARWIN_USER_CACHE_DIR"]) {
        let modules = Path::new(cache.trim()).join("clang/ModuleCache");
        if modules.is_dir() {
            found.push(
                Item::new(
                    "xcode",
                    "clang-modules",
                    "Compiled Clang modules",
                    Action::Remove(vec![modules]),
                )
                .busy(xcode_running.then(|| "Xcode is running".to_owned())),
            );
        }
    }
    found.extend(simulator_items());
    found
}

fn short_id(id: &str) -> &str {
    id.split('-').next().unwrap_or(id)
}

// Runtimes no simulator uses, and simulators whose runtime is gone.
fn simulator_items() -> Vec<Item> {
    let mut found = Vec::new();
    // `None` when the device set is broken, for example its folder is gone.
    // Then no one knows which runtimes have a simulator.
    let by_runtime = output("xcrun", &["simctl", "list", "devices", "-j"])
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|devices| devices["devices"].as_object().cloned());
    let unavailable = by_runtime
        .iter()
        .flat_map(|by_runtime| by_runtime.values())
        .flat_map(|list| list.as_array().cloned().unwrap_or_default())
        .filter(|device| device["isAvailable"] == serde_json::Value::Bool(false))
        .count();
    if unavailable > 0 {
        found.push(Item::new(
            "xcode",
            "unavailable-simulators",
            format!("{unavailable} simulators without a runtime"),
            Action::Run(vec![
                "xcrun".into(),
                "simctl".into(),
                "delete".into(),
                "unavailable".into(),
            ]),
        ));
    }
    let Some(runtimes) = output("xcrun", &["simctl", "runtime", "list", "-j"])
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    else {
        return found;
    };
    found.extend(runtime_items(
        by_runtime.as_ref(),
        &runtimes,
        SystemTime::now(),
    ));
    found
}

// The runtimes without a simulator in `by_runtime`, the devices of each
// runtime. All of them, without a tick, when the devices are not known.
fn runtime_items(
    by_runtime: Option<&serde_json::Map<String, serde_json::Value>>,
    runtimes: &serde_json::Value,
    now: SystemTime,
) -> Vec<Item> {
    let mut found = Vec::new();
    for (id, runtime) in runtimes.as_object().into_iter().flatten() {
        let identifier = runtime["runtimeIdentifier"].as_str().unwrap_or_default();
        let used = by_runtime
            .and_then(|by_runtime| by_runtime.get(identifier))
            .and_then(|list| list.as_array())
            .is_some_and(|list| !list.is_empty());
        if used || runtime["deletable"] == serde_json::Value::Bool(false) {
            continue;
        }
        let version = runtime["version"].as_str().unwrap_or("?");
        let platform = runtime["platformIdentifier"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches("com.apple.platform.")
            .replace("simulator", " simulator");
        let known = by_runtime.is_some();
        let label = if known {
            format!("Runtime {platform} {version}, no simulator uses it")
        } else {
            format!("Runtime {platform} {version}")
        };
        let mut item = Item::new(
            "xcode",
            id,
            label,
            Action::Run(vec![
                "xcrun".into(),
                "simctl".into(),
                "runtime".into(),
                "delete".into(),
                id.clone(),
            ]),
        )
        .with_detail(runtime["path"].as_str().unwrap_or_default().to_owned());
        if !known {
            let last = runtime["lastUsedAt"]
                .as_str()
                .and_then(fsutil::utc_time)
                .map_or("macOS has no date of its last use".to_owned(), |time| {
                    format!("It was last used {}", fsutil::ago(now, time))
                });
            item = item.optional(true).with_note(format!(
                "macOS can't list the simulators, so one can need this runtime. {last}."
            ));
        }
        item.bytes = runtime["sizeBytes"].as_u64().unwrap_or_default();
        found.push(item);
    }
    found
}

// ---- Android -------------------------------------------------------------

fn android(env: &Env) -> Vec<Item> {
    let sdk = env.path("Library/Android/sdk");
    let mut found = Vec::new();
    for (folder, title) in [("ndk", "NDK"), ("build-tools", "Build tools")] {
        let mut versions = subdirs(&sdk.join(folder));
        versions.sort_by_key(|dir| version_key(&name(dir)));
        let old = versions.len().saturating_sub(2);
        for version in versions.into_iter().take(old) {
            let label = format!("{title} {}", name(&version));
            let busy = env.used_by(&version);
            found.push(
                Item::new(
                    "android",
                    &label,
                    label.clone(),
                    Action::Remove(vec![version]),
                )
                .busy(busy),
            );
        }
    }
    let used = avd_images(env);
    let emulator = env
        .running("qemu-system")
        .then(|| "an emulator is running".to_owned());
    for image in subdirs(&sdk.join("system-images")) {
        let api = name(&image);
        if used.contains(&api) {
            continue;
        }
        found.push(
            Item::new(
                "android",
                &api,
                format!("System image {api}, no emulator uses it"),
                Action::Remove(vec![image]),
            )
            .busy(emulator.clone()),
        );
    }
    found
}

fn version_key(text: &str) -> Vec<u64> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

// The API folders (such as android-34) whose images the emulators use.
fn avd_images(env: &Env) -> Vec<String> {
    subdirs(&env.path(".android/avd"))
        .into_iter()
        .filter_map(|avd| fs::read_to_string(avd.join("config.ini")).ok())
        .flat_map(|config| {
            config
                .lines()
                .filter_map(|line| line.strip_prefix("image.sysdir.1="))
                .filter_map(|path| path.trim().split('/').nth(1).map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::checkout::tests::Fixture;

    #[test]
    fn metal_archives_keep_the_last_day() {
        let root = std::env::temp_dir().join(format!("cransweep-metal-{}", std::process::id()));
        for folder in ["gpuarchiver-0001", "gpuarchiver-0002", "other"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let now = SystemTime::now();
        let (stale, kept) = stale_archives(&root, now);
        assert!(stale.is_empty());
        assert_eq!(kept, 2);
        let later = now + METAL_ARCHIVES_KEEP + Duration::from_secs(60);
        let (mut stale, kept) = stale_archives(&root, later);
        stale.sort();
        assert_eq!(
            stale,
            vec![root.join("gpuarchiver-0001"), root.join("gpuarchiver-0002")]
        );
        assert_eq!(kept, 0);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_browser_copy_stays_only_while_its_own_process_runs() {
        let start = SystemTime::now() - Duration::from_secs(10 * 3_600);
        let after = |minutes: u64| start + Duration::from_secs(minutes * 60);
        assert!(copy_in_use(&[start], after(0)));
        assert!(copy_in_use(&[start], after(1)));
        assert!(copy_in_use(&[start, after(120)], after(121)));
        // The copies of runs that came and went beside a long one.
        assert!(!copy_in_use(&[start], after(120)));
        assert!(!copy_in_use(&[start, after(240)], after(120)));
        assert!(!copy_in_use(&[], after(0)));
    }

    #[test]
    fn a_workspace_waits_for_its_own_runner() {
        let fixture = Fixture::new("ci");
        let home = &fixture.root;
        for folder in [
            "actions-runner/app/_work/app",
            "actions-runner/app-device/_work/app",
            "ci-cache/app/targets",
        ] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        let runner = home.join("actions-runner/app-device");
        let job = format!(
            "{}/bin.2.338/Runner.Worker spawnclient 1 2",
            runner.display()
        );
        let items = ci(&env(home, vec![process(&job, None)]));
        let busy = |label: &str| by_label(&items, label).busy.clone();
        assert_eq!(busy("app  runner workspace"), None);
        assert_eq!(
            busy("app-device  runner workspace").as_deref(),
            Some("its runner works")
        );
        assert_eq!(busy("app  targets").as_deref(), Some("a CI job is running"));
    }

    #[test]
    fn unused_cargo_downloads_go_while_cargo_builds() {
        let fixture = Fixture::new("cargo-use");
        let home = &fixture.root;
        let cargo_home = home.join(".cargo");
        for folder in [
            "git/checkouts/app-1f/old",
            "git/checkouts/app-1f/new",
            "git/checkouts/app-1f/unknown",
            "registry/src/index-2a/old-1.0.0",
        ] {
            fs::create_dir_all(cargo_home.join(folder)).unwrap();
        }
        let now = fsutil::unix(SystemTime::now());
        let (old, new) = (now - 4 * 86_400, now - 2 * 86_400);
        let database = cargo_home.join(".global-cache");
        let tables = format!(
            "create table git_db (id integer, name text, timestamp integer);
             create table git_checkout (git_id integer, name text, size integer, timestamp integer);
             create table registry_index (id integer, name text, timestamp integer);
             create table registry_src
                 (registry_id integer, name text, size integer, timestamp integer);
             create table registry_crate
                 (registry_id integer, name text, size integer, timestamp integer);
             insert into git_db values (7, 'app-1f', {new});
             insert into git_checkout values (7, 'old', null, {old}), (7, 'new', null, {new});
             insert into registry_index values (3, 'index-2a', {new});
             insert into registry_src values (3, 'old-1.0.0', 5, {old});"
        );
        output("sqlite3", &[&database.to_string_lossy(), &tables]).unwrap();
        let project = home.join("code/project");
        fs::create_dir_all(project.join("member")).unwrap();
        let build = process("/x/bin/cargo build", Some(&project.join("member")));
        let items = cargo(&env(home, vec![build.clone()]));
        assert_eq!(items.len(), 3, "{items:#?}");
        let checkouts = cargo_home.join("git/checkouts/app-1f");
        let free = by_label(&items, "Git checkouts that no build used for 3 days");
        assert_eq!(
            (&free.busy, &free.paths),
            (&None, &vec![checkouts.join("old")])
        );
        let mut used = by_label(&items, "Git checkouts").clone();
        used.paths.sort();
        assert_eq!(used.busy.as_deref(), Some("Cargo is building"));
        assert_eq!(
            used.paths,
            [checkouts.join("new"), checkouts.join("unknown")]
        );
        // A build in a sandbox can't note its use, but its lock file names it.
        let lock = "[[package]]\nname = \"old\"\nversion = \"1.0.0\"\n\
                    source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n\
                    [[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\
                    source = \"git+https://github.com/x/app?rev=01d#01dcafe\"\n";
        fs::write(project.join("Cargo.lock"), lock).unwrap();
        let items = cargo(&env(home, vec![build.clone()]));
        assert!(
            items
                .iter()
                .any(|item| item.label.starts_with("Git checkouts that"))
        );
        assert!(
            !items
                .iter()
                .any(|item| item.label.starts_with("Unpacked crate sources that"))
        );
        fs::write(
            project.join("Cargo.lock"),
            lock.replace("#01dcafe", "#oldcafe"),
        )
        .unwrap();
        let items = cargo(&env(home, vec![build.clone()]));
        assert!(items.iter().all(|item| item.busy.is_some()), "{items:#?}");
        // Nor is the folder of every build known.
        let hidden = process("/x/bin/cargo build", None);
        let items = cargo(&env(home, vec![hidden]));
        assert!(items.iter().all(|item| item.busy.is_some()), "{items:#?}");
        // Without the database every download waits.
        fs::remove_file(&database).unwrap();
        let items = cargo(&env(home, vec![build]));
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item.busy.is_some()));
    }

    #[test]
    fn old_temporary_files_go_and_live_ones_stay() {
        let fixture = Fixture::new("temp");
        let root = fixture.root.join("T");
        for folder in ["old/deep", "large", "socket", "used", "own", "open app"] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("file"), b"x").unwrap();
        }
        fs::write(root.join("archive.tar"), b"x").unwrap();
        let open = format!("p7\ncEditor\nn{}/open app/file\n", root.display());
        fs::create_dir_all(root.join("empty")).unwrap();
        let large = fs::File::create(root.join("large/file")).unwrap();
        std::io::Write::write_all(&mut &large, &vec![1u8; LARGE_TEMP as usize]).unwrap();
        // The path of a socket has room for 104 bytes only.
        let socket = std::env::temp_dir().join(format!("cs-{}", std::process::id()));
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        fs::rename(&socket, root.join("socket/s")).unwrap();
        // A checkout with work that no server has.
        checkout::tests::run(
            &fixture.root,
            &[
                "clone",
                "-q",
                fixture.root.join("origin.git").to_str().unwrap(),
                root.join("own/app").to_str().unwrap(),
            ],
        );
        fs::write(root.join("own/app/new.rs"), b"new").unwrap();

        let command = format!("tail -f {}/used/file", root.display());
        let mut env = env(&fixture.root, vec![process(&command, None)]);
        env.open_files = OnceLock::from(open);
        let rule = Rule {
            min_bytes: 0,
            ..rule("temp-files").unwrap().clone()
        };
        let entries = |env: &Env, age| {
            let found = temp_entries(env, "temp-files", &root, &|_| false);
            rows(&rule, env, found, age)
        };
        assert!(entries(&env, None).is_empty());
        // The slider sets a shorter and a longer limit.
        env.now = SystemTime::now() + Duration::from_secs(3_600);
        assert!(entries(&env, None).is_empty());
        let short = entries(&env, Some(Duration::from_secs(30 * 60)));
        env.now = SystemTime::now() + Duration::from_secs(48 * 3_600);
        assert!(entries(&env, Some(Duration::from_secs(72 * 3_600))).is_empty());
        let items = entries(&env, None);
        let labels = |items: &[Item]| items.iter().map(|item| item.id.clone()).collect::<Vec<_>>();
        assert_eq!(labels(&short), labels(&items));
        // Only the own limit of the card gives a tick.
        assert!(short.iter().all(|item| item.optional), "{short:#?}");
        assert!(items.iter().any(|item| !item.optional), "{items:#?}");
        assert_eq!(items.len(), 3, "{items:#?}");
        let small = by_label(&items, "2 smaller entries of the temporary folder");
        let mut paths = small.paths.clone();
        paths.sort();
        assert_eq!(paths, [root.join("archive.tar"), root.join("old")]);
        assert_eq!(by_label(&items, "large").busy, None);
        let used = env.used_entries(&root);
        assert_eq!(used["open app"], "Editor");
        assert_eq!(used["used"], "tail");
        let own = by_label(&items, "own");
        assert_eq!((&own.busy, own.optional, own.saves), (&None, true, true));
        // A plain delete has no step that saves work.
        let mut plain = own.clone();
        plain.action = Action::Remove(plain.paths.clone());
        let plain = crate::store::check(&rule, &env, plain);
        assert_eq!(plain.busy.as_deref(), Some("app: 1 file is not committed"));
    }

    #[test]
    fn the_spec_repository_counts_its_files_from_the_index() {
        let fixture = Fixture::new("specs");
        let specs = fixture.root.join(".cocoapods/repos/cocoapods");
        assert!(cocoapods_specs(&env(&fixture.root, vec![process("zsh", None)])).is_none());
        fs::create_dir_all(specs.parent().unwrap()).unwrap();
        let (from, to) = (fixture.root.join("origin.git"), specs.to_string_lossy());
        let clone = ["clone", "-q", &from.to_string_lossy(), &to];
        checkout::tests::run(&fixture.root, &clone);
        let tracked = checkout::git(&specs, &["ls-files"])
            .unwrap()
            .lines()
            .count();
        assert!(tracked > 0);
        assert_eq!(
            tracked_files(&specs.join(".git/index")),
            Some(tracked as u32)
        );
        let item = cocoapods_specs(&env(&fixture.root, vec![process("zsh", None)])).unwrap();
        assert!(item.optional && item.busy.is_none());
        assert!(item.bytes > tracked as u64 * 4_096);
        let item = cocoapods_specs(&env(&fixture.root, vec![process("pod", None)])).unwrap();
        assert_eq!(item.busy.as_deref(), Some("pod is running"));
    }

    #[test]
    fn runtimes_have_no_tick_while_the_simulators_are_not_known() {
        let runtimes: serde_json::Value = serde_json::from_str(
            r#"{
                "A": {
                    "runtimeIdentifier": "iOS-18-1",
                    "platformIdentifier": "com.apple.platform.iphonesimulator",
                    "version": "18.1", "deletable": true, "sizeBytes": 8,
                    "lastUsedAt": "2026-05-04T14:14:43Z"
                },
                "B": {
                    "runtimeIdentifier": "iOS-26-5",
                    "platformIdentifier": "com.apple.platform.iphonesimulator",
                    "version": "26.5", "deletable": true, "sizeBytes": 9
                }
            }"#,
        )
        .unwrap();
        let now = fsutil::utc_time("2026-12-24T14:14:43Z").unwrap();
        let devices: serde_json::Value =
            serde_json::from_str(r#"{ "iOS-26-5": [{ "name": "iPhone" }], "iOS-18-1": [] }"#)
                .unwrap();
        let items = runtime_items(devices.as_object(), &runtimes, now);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].label,
            "Runtime iphone simulator 18.1, no simulator uses it"
        );
        assert!(!items[0].optional);
        let items = runtime_items(None, &runtimes, now);
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item.optional));
        let old = by_label(&items, "Runtime iphone simulator 18.1");
        assert!(
            old.note
                .as_deref()
                .unwrap()
                .ends_with("It was last used 7 months ago.")
        );
    }

    pub(crate) fn env(home: &Path, processes: Vec<Process>) -> Env {
        Env {
            home: home.to_path_buf(),
            now: SystemTime::now(),
            processes,
            mounts: HashSet::new(),
            tree: OnceLock::new(),
            // One open file outside the folders of the tests.
            open_files: OnceLock::from("p1\ncEditor\nn/etc/hosts\n".to_owned()),
            disks: OnceLock::new(),
            measured: Mutex::default(),
            told: Mutex::default(),
        }
    }

    pub(crate) fn process(command: &str, folder: Option<&Path>) -> Process {
        Process {
            pid: 0,
            started: SystemTime::now(),
            command: command.to_owned(),
            folder: folder.map(Path::to_path_buf),
        }
    }

    // The items of a rule two days from now, when the files that a test just
    // wrote are old.
    fn later(id: &str, env: &mut Env) -> Vec<Item> {
        after(48, id, env)
    }

    fn after(hours: u64, id: &str, env: &mut Env) -> Vec<Item> {
        env.now = SystemTime::now() + Duration::from_secs(hours * 3_600);
        crate::store::scan_rule(rule(id).unwrap(), env, None)
    }

    // The rows for what a rule found.
    fn rows(rule: &Rule, env: &Env, found: Vec<Item>, age: Option<Duration>) -> Vec<Item> {
        let checked: Vec<Item> = found
            .into_iter()
            .map(|item| crate::store::check(rule, env, item))
            .collect();
        rule.listed(&checked, env.now, age)
    }

    #[test]
    fn the_slider_moves_the_limit_of_checkouts_and_not_that_of_builds() {
        let fixture = Fixture::new("rule-age");
        fixture.worktree("merged");
        let project = fixture.root.join("code/app");
        fs::create_dir_all(project.join("target/debug")).unwrap();
        fs::write(project.join("Cargo.toml"), b"[package]").unwrap();
        fs::write(project.join("target/debug/app"), vec![1; 12_000_000]).unwrap();
        let mut env = env(&fixture.root, vec![process("zsh", None)]);
        env.now = SystemTime::now() + Duration::from_secs(3_600);
        let busy = |id: &str, age: Option<u64>| {
            let age = age.map(Duration::from_secs);
            let items = crate::store::scan_rule(rule(id).unwrap(), &env, age);
            assert_eq!(items.len(), 1, "{items:#?}");
            (items[0].busy.clone(), items[0].optional)
        };
        let young = (Some("changed 1 h ago".to_owned()), false);
        assert_eq!(busy("worktrees", None), young);
        // It can go, but an hour of rest gives a merged worktree no tick.
        assert_eq!(busy("worktrees", Some(30 * 60)), (None, true));
        assert_eq!(busy("worktrees", Some(365 * 86_400)), young);
        assert_eq!(busy("builds", None), (None, false));
        assert_eq!(busy("builds", Some(365 * 86_400)), (None, false));
    }

    fn by_label<'a>(items: &'a [Item], label: &str) -> &'a Item {
        items
            .iter()
            .find(|item| item.label == label)
            .unwrap_or_else(|| panic!("no {label} in {items:#?}"))
    }

    #[test]
    fn worktrees_get_a_tick_only_when_merged() {
        let fixture = Fixture::new("rule-worktrees");
        fixture.worktree("merged");
        let ahead = fixture.worktree("ahead");
        checkout::tests::commit(&ahead, "more");
        let dirty = fixture.worktree("dirty");
        fs::write(dirty.join("new.rs"), b"new").unwrap();
        let secret = fixture.worktree("secret");
        fs::write(secret.join("release.key"), b"key").unwrap();
        let used = fixture.worktree("used");
        let detached = fixture.worktree("detached");
        checkout::tests::run(&detached, &["checkout", "-q", "--detach"]);
        let shell = process("-zsh", Some(&used.join("src")));
        let items = later("worktrees", &mut env(&fixture.root, vec![shell]));
        assert_eq!(items.len(), 6);
        let state = |label: &str| {
            let item = by_label(&items, &format!("app  {label}"));
            (item.busy.clone(), item.optional)
        };
        assert_eq!(state("merged"), (None, false));
        assert_eq!(state("ahead"), (None, true));
        assert_eq!(state("secret"), (None, true));
        assert_eq!(state("detached"), (None, true));
        assert_eq!(state("dirty"), (None, true));
        let dirty = by_label(&items, "app  dirty");
        assert!(dirty.saves);
        let note = dirty.note.clone().unwrap();
        assert!(
            note.contains("Only here: 1 file is not committed."),
            "{note}"
        );
        assert!(note.contains("patches in ~/unmerged"), "{note}");
        assert!(!by_label(&items, "app  merged").saves);
        assert_eq!(state("used").0.as_deref(), Some("-zsh uses it"));
        let note = by_label(&items, "app  secret").note.clone().unwrap();
        assert!(note.contains("release.key"), "{note}");
        // The repository itself is no worktree and has no second clone.
        assert!(clones(&env(&fixture.root, vec![process("zsh", None)])).is_empty());
    }

    #[test]
    fn a_second_clone_is_found_and_the_busy_one_stays() {
        let fixture = Fixture::new("rule-clones");
        fixture.worktree("tree");
        let address = "https://example.com/owner/app.git";
        let origin = fixture.root.join("origin.git");
        let copy = fixture.root.join("code/copy");
        checkout::tests::run(
            &fixture.root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                copy.to_str().unwrap(),
            ],
        );
        for clone in [&fixture.repo, &copy] {
            checkout::tests::run(clone, &["remote", "set-url", "origin", address]);
        }
        let processes = vec![process("zsh", None)];
        let items = later("clones", &mut env(&fixture.root, processes.clone()));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].busy, None);
        assert!(items[0].optional);
        assert_eq!(
            items[0].action,
            Action::RemoveClone {
                path: copy.clone(),
                kept: fixture.repo.clone()
            }
        );
        // Eight hours without a change make it old.
        let mut soon = env(&fixture.root, processes.clone());
        let changed = Some("changed 7 h ago".to_owned());
        assert_eq!(after(7, "clones", &mut soon)[0].busy, changed);
        assert_eq!(after(9, "clones", &mut soon)[0].busy, None);
        // A third clone that reads the objects of the copy holds it.
        let shared = fixture.root.join("code/shared");
        checkout::tests::run(
            &fixture.root,
            &[
                "clone",
                "-q",
                "--shared",
                copy.to_str().unwrap(),
                shared.to_str().unwrap(),
            ],
        );
        let items = later("clones", &mut env(&fixture.root, processes));
        assert_eq!(
            items[0].busy.as_deref(),
            Some("another clone reads its objects")
        );
    }

    // A project with `files` files. The text of each one starts with `text`.
    fn project(folder: &Path, files: usize, text: &str) {
        for part in ["src", "assets", "docs", "tests"] {
            fs::create_dir_all(folder.join(part)).unwrap();
            for number in 0..files / 4 {
                let long = text.repeat(number + 1);
                fs::write(folder.join(format!("{part}/{number}.txt")), long).unwrap();
            }
        }
        fs::write(folder.join("Cargo.toml"), b"[package]\n").unwrap();
        fs::write(folder.join("README.md"), text).unwrap();
        fs::write(folder.join("assets/film"), vec![1; 24_000_000]).unwrap();
    }

    fn labels(items: &[Item]) -> Vec<String> {
        let mut labels: Vec<String> = items.iter().map(|item| item.detail.clone()).collect();
        labels.sort();
        labels
    }

    #[test]
    fn a_copy_of_a_clone_is_found_and_a_module_is_not() {
        let fixture = Fixture::new("rule-copies");
        let home = &fixture.root;
        project(&fixture.repo, 40, "one");
        checkout::tests::commit(&fixture.repo, "files");
        let copy = home.join("out/run/app");
        project(&copy, 40, "one");
        fs::write(copy.join("src/3.txt"), b"changed").unwrap();
        // The same names with other files, such as two modules of one project.
        project(&home.join("code/other/module"), 40, "other");
        let processes = vec![process("zsh", None)];
        let items = later("copies", &mut env(home, processes.clone()));
        assert_eq!(labels(&items), [tilde(&copy)]);
        assert_eq!(items[0].busy, None);
        assert!(items[0].optional);
        assert_eq!(
            items[0].action,
            Action::RemoveClone {
                path: copy.clone(),
                kept: fixture.repo.clone()
            }
        );
        let note = items[0].note.clone().unwrap();
        assert!(note.contains("1 file differs or is only here"), "{note}");
        // A copy with a change in the last eight hours stays.
        let mut soon = env(home, processes.clone());
        let changed = Some("changed 7 h ago".to_owned());
        assert_eq!(after(7, "copies", &mut soon)[0].busy, changed);
        assert_eq!(after(9, "copies", &mut soon)[0].busy, None);
        // So does one with work that git has no copy of.
        let inner = copy.join("vendor/lib");
        fs::create_dir_all(&inner).unwrap();
        checkout::tests::run(&inner, &["init", "-q"]);
        checkout::tests::commit(&inner, "only here");
        let items = later("copies", &mut env(home, processes));
        assert!(items[0].busy.is_some(), "{items:#?}");
    }

    #[test]
    fn the_newest_of_plain_copies_stays() {
        let fixture = Fixture::new("rule-plain-copies");
        let home = &fixture.root;
        for label in ["first", "second", "third"] {
            project(&home.join("runs").join(label).join("source"), 40, "same");
            std::thread::sleep(Duration::from_millis(20));
        }
        let items = later("copies", &mut env(home, vec![process("zsh", None)]));
        let path = |label: &str| home.join("runs").join(label).join("source");
        assert_eq!(
            labels(&items),
            [tilde(&path("first")), tilde(&path("second"))]
        );
        for item in &items {
            let note = item.note.clone().unwrap();
            assert!(
                note.starts_with(&format!("{} stays.", tilde(&path("third")))),
                "{note}"
            );
        }
    }

    #[test]
    fn a_series_keeps_its_newest_folder() {
        let fixture = Fixture::new("rule-series");
        let home = &fixture.root;
        let repo = &fixture.repo;
        let fill = |folder: PathBuf| {
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("log"), vec![1; 42_000_000]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        };
        for number in 1..=3 {
            fill(repo.join(format!("tracked-{number}")));
        }
        checkout::tests::commit(repo, "tracked");
        fs::write(repo.join(".git/info/exclude"), "/runs\n/.work\n").unwrap();
        for number in 1..=3 {
            fill(repo.join(format!("runs/run-{number}")));
            fill(repo.join(format!(".work/{number}")));
            fill(repo.join(format!("new-{number}")));
            // Numbers alone say nothing outside git.
            fill(home.join(format!("film/work/{number}")));
            fill(home.join(format!("{}/out/run-{number}", ".claude/x")));
        }
        let unsaved = repo.join("runs/run-2/checkout");
        fs::create_dir_all(&unsaved).unwrap();
        checkout::tests::run(&unsaved, &["init", "-q"]);
        checkout::tests::commit(&unsaved, "only here");
        fill(repo.join("runs/run-3"));
        let items = later("series", &mut env(home, vec![process("zsh", None)]));
        let mut expected: Vec<String> = (1..=2)
            .flat_map(|number| {
                [
                    tilde(&repo.join(format!("runs/run-{number}"))),
                    tilde(&repo.join(format!(".work/{number}"))),
                ]
            })
            .collect();
        expected.sort();
        assert_eq!(labels(&items), expected);
        assert!(items.iter().all(|item| item.optional));
        let busy = |label: &str| by_label(&items, label).busy.clone();
        assert_eq!(busy("run-1  1 of 3"), None);
        assert!(busy("run-2  1 of 3").is_some());
        let note = by_label(&items, "run-1  1 of 3").note.clone().unwrap();
        assert!(note.contains("run-3 (42.0 MB) is the newest"), "{note}");
    }

    #[test]
    fn a_series_holds_the_copy_that_stays() {
        let fixture = Fixture::new("rule-series-copies");
        let home = &fixture.root;
        for number in 1..=3 {
            let run = home.join(format!("out/run-{number}"));
            project(&run.join("app"), 40, "same");
            fs::write(run.join("film"), vec![1; 30_000_000]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        // The first run ended last. Its source is the oldest.
        fs::write(home.join("out/run-1/end.log"), b"end").unwrap();
        let mut env = env(home, vec![process("zsh", None)]);
        let copies = later("copies", &mut env);
        let kept = home.join("out/run-3/app");
        assert_eq!(copies.len(), 2);
        for item in &copies {
            let note = item.note.clone().unwrap();
            assert!(note.starts_with(&tilde(&kept)), "{note}");
        }
        let items = later("series", &mut env);
        let busy = |label: &str| by_label(&items, label).busy.clone();
        assert_eq!(items.len(), 2);
        assert_eq!(busy("run-2  1 of 3"), None);
        assert_eq!(
            busy("run-3  1 of 3").as_deref(),
            Some("the copy of app that stays is in it")
        );
    }

    #[test]
    fn scratch_folders_are_session_folders_only() {
        let fixture = Fixture::new("rule-scratch");
        let root = fixture.root.join("scratch");
        for folder in [
            "s/41",
            &format!("{}/43", name(&fixture.root)),
            "-Users-me-projects-app/0a1b2c3d-1111-2222",
            "shared-by-agents/x",
        ] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let items = scratch_folders(&env(&fixture.root, vec![process("zsh", None)]), &root);
        assert_eq!(items.len(), 3);
        assert_eq!(by_label(&items, "Claude session  41").busy, None);
        assert_eq!(by_label(&items, "Claude session  43").busy, None);
        assert_eq!(by_label(&items, "app  0a1b2c3d").busy, None);
    }

    #[test]
    fn shared_scratch_goes_after_a_day_and_sessions_stay_out() {
        let fixture = Fixture::new("rule-shared-scratch");
        let root = fixture.root.join("scratch");
        let own = name(&fixture.root);
        for folder in ["s/41", "-Users-me-projects-app/42", &own, "tabin", "open"] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("film"), vec![1; LARGE_TEMP as usize]).unwrap();
        }
        fs::write(root.join("notes.md"), b"x").unwrap();
        // Browser profiles of a test run, each with a random ending.
        // Another program gave its profiles longer endings.
        for number in 0..FAMILY {
            for ending in ["JTS", "JTSab"] {
                let profile = root.join(format!("relaunch-LM{number}{ending}"));
                fs::create_dir_all(&profile).unwrap();
                fs::write(profile.join("Cache"), vec![1; 6_000_000]).unwrap();
            }
        }
        let mut env = env(&fixture.root, vec![process("zsh", None)]);
        let open = format!("p7\ncEditor\nn{}/open/film\n", root.display());
        env.open_files = OnceLock::from(open);
        let agents = rule("agent-scratch").unwrap();
        let min = Rule {
            min_bytes: 0,
            ..agents.clone()
        };
        let entries = |env: &Env| rows(&min, env, shared_scratch(env, &root), None);
        assert!(entries(&env).is_empty());
        env.now = SystemTime::now() + Duration::from_secs(48 * 3_600);
        let items = entries(&env);
        assert_eq!(items.len(), 5, "{items:#?}");
        let ids: HashSet<&String> = items.iter().map(|item| &item.id).collect();
        assert_eq!(ids.len(), items.len(), "{ids:?}");
        assert!(
            items
                .iter()
                .all(|item| item.id.starts_with("agent-scratch:"))
        );
        assert_eq!(by_label(&items, "tabin").busy, None);
        let open = by_label(&items, "open").busy.as_deref();
        assert_eq!(open, Some("Editor uses it"));
        let family = by_label(&items, "10 entries whose names start with relaunch-");
        assert_eq!(family.paths.len(), FAMILY);
        assert_eq!((&family.busy, family.optional), (&None, false));
        let small = by_label(
            &items,
            "1 smaller entries of the scratch folder of Claude Code",
        );
        assert_eq!(small.paths, [root.join("notes.md")]);
        // A delete of the free rows leaves the sessions and the used entry.
        let free: Vec<Item> = items
            .iter()
            .filter(|item| item.busy.is_none())
            .cloned()
            .collect();
        let outcome = nuke::nuke(&free, &fixture.root.join("unmerged"), &mut |_| {});
        assert_eq!((outcome.deleted, outcome.errors), (4, Vec::new()));
        let (folders, files) = fsutil::entries(&root);
        let mut left: Vec<String> = folders.iter().map(|folder| name(folder)).collect();
        left.sort();
        let mut expected = vec!["-Users-me-projects-app".to_owned(), own, "open".to_owned()];
        expected.push("s".to_owned());
        expected.sort();
        assert_eq!((left, files.len()), (expected, 0));
    }

    #[test]
    fn antigravity_scratch_has_no_tick_and_its_chat_no_row() {
        let fixture = Fixture::new("rule-antigravity");
        let brain = fixture.root.join(".gemini/antigravity/brain");
        for task in ["0a1b2c3d-1111", "4e5f6a7b-2222"] {
            for folder in ["scratch", ".system_generated"] {
                fs::create_dir_all(brain.join(task).join(folder)).unwrap();
                fs::write(brain.join(task).join(folder).join("log"), b"x").unwrap();
            }
        }
        fs::create_dir_all(brain.join("no-scratch/.system_generated")).unwrap();
        let mut env = env(&fixture.root, vec![process("zsh", None)]);
        // Antigravity keeps the chats of old tasks open and watches their folders.
        let open = format!(
            "p7\ncagy\nn{0}/0a1b2c3d-1111/.system_generated/log\nn{0}/0a1b2c3d-1111/scratch\nn{0}/4e5f6a7b-2222/scratch/log\n",
            brain.display()
        );
        env.open_files = OnceLock::from(open);
        let items = antigravity_scratch(&env);
        assert_eq!(items.len(), 2, "{items:#?}");
        let free = by_label(&items, "Antigravity task  0a1b2c3d");
        assert_eq!(free.paths, [brain.join("0a1b2c3d-1111/scratch")]);
        assert_eq!((&free.busy, free.optional), (&None, true));
        let live = by_label(&items, "Antigravity task  4e5f6a7b");
        assert_eq!(live.busy.as_deref(), Some("agy uses it"));
    }

    #[test]
    fn a_clone_in_a_task_folder_takes_its_tick_or_holds_it() {
        let fixture = Fixture::new("rule-task");
        let origin = fixture.root.join("origin.git");
        let tasks = fixture.root.join(CODEX_WORKTREES);
        for task in ["clean", "key", "dirty"] {
            let dir = tasks.join(task).join("app");
            checkout::tests::run(
                &fixture.root,
                &[
                    "clone",
                    "-q",
                    origin.to_str().unwrap(),
                    dir.to_str().unwrap(),
                ],
            );
        }
        fs::write(tasks.join("key/app/release.key"), b"key").unwrap();
        fs::write(tasks.join("dirty/app/new.rs"), b"new").unwrap();
        let processes = vec![process("zsh", None)];
        let items = later("codex-worktrees", &mut env(&fixture.root, processes));
        let clean = by_label(&items, "clean  app");
        assert_eq!((&clean.busy, clean.optional), (&None, false));
        let key = by_label(&items, "key  app");
        assert_eq!((&key.busy, key.optional), (&None, true));
        assert!(key.note.as_deref().unwrap().contains("app/release.key"));
        // Such a row has a tick when its work has a copy.
        let dirty = by_label(&items, "dirty  app");
        assert_eq!((&dirty.busy, dirty.optional), (&None, true));
        assert!(dirty.saves);
        let note = dirty.note.as_deref().unwrap();
        assert!(note.contains("app: 1 file is not committed"), "{note}");
    }

    #[test]
    fn a_process_uses_the_folder_it_names() {
        let dir = Path::new("/a/tree");
        let used = |command: &str| env(dir, vec![process(command, None)]).used_by(dir);
        assert_eq!(
            used("/a/tree/target/debug/app --x").as_deref(),
            Some("app uses it")
        );
        assert!(used("git -C /a/tree status").is_some());
        assert_eq!(used("cat /a/tree2/file"), None);
        assert!(env(dir, Vec::new()).used_by(dir).is_some());
    }

    #[test]
    fn builds_outside_git_have_no_tick() {
        let fixture = Fixture::new("builds-git");
        let copy = fixture.root.join("code/evidence");
        for project in [&fixture.repo, &copy] {
            fs::create_dir_all(project.join("target")).unwrap();
            fs::write(project.join("Cargo.toml"), b"[package]\n").unwrap();
        }
        let items = builds(&env(&fixture.root, vec![process("zsh", None)]));
        assert!(!by_label(&items, "app  Cargo target").optional);
        assert!(by_label(&items, "evidence  Cargo target").optional);
        // The same folder when git does not ignore it.
        fs::write(fixture.repo.join(".gitignore"), b"").unwrap();
        fs::write(fixture.repo.join("target/build.rs"), b"source").unwrap();
        let processes = vec![process("zsh", None)];
        let items = builds(&env(&fixture.root, processes.clone()));
        assert!(by_label(&items, "app  Cargo target").optional);
        checkout::tests::commit(&fixture.repo, "track the folder");
        let items = builds(&env(&fixture.root, processes.clone()));
        assert!(items.iter().all(|item| item.label != "app  Cargo target"));
        // A tracked folder in a repository that git can't read any more.
        fs::remove_file(fixture.repo.join(".git/HEAD")).unwrap();
        let items = builds(&env(&fixture.root, processes));
        assert!(by_label(&items, "app  Cargo target").optional);
    }

    // A target folder as Cargo leaves it.
    pub(crate) fn cargo_output(folder: &Path) {
        let tag = "Signature: 8a477f597d28d172789f06886806bc55\n\
                   # This file is a cache directory tag created by cargo.\n";
        for profile in ["debug", "aarch64-linux-android/release"] {
            fs::create_dir_all(folder.join(profile)).unwrap();
            fs::write(folder.join(profile).join(".cargo-lock"), b"").unwrap();
        }
        fs::create_dir_all(folder.join("tmp")).unwrap();
        fs::write(folder.join(".rustc_info.json"), b"{}").unwrap();
        fs::write(folder.join("CACHEDIR.TAG"), tag).unwrap();
        fs::write(folder.join("aarch64-linux-android/CACHEDIR.TAG"), tag).unwrap();
    }

    #[test]
    fn cargo_output_is_found_under_any_name() {
        let fixture = Fixture::new("cargo-output");
        let code = fixture.root.join("code");
        let beside = fixture.repo.join("target-linux");
        let results = fixture.repo.join("evidence/host");
        for folder in [
            &beside,
            &results,
            &code.join("ui-target"),
            &code.join("mixed"),
            &code.join("moved/target"),
        ] {
            cargo_output(folder);
        }
        fs::write(fixture.repo.join("Cargo.toml"), b"[package]\n").unwrap();
        fs::write(
            fixture.repo.join(".gitignore"),
            b"/target-linux\n/evidence\n",
        )
        .unwrap();
        fs::write(code.join("mixed/aarch64-linux-android/notes.md"), b"mine").unwrap();
        // The tag of another tool, and Cargo's file without a tag.
        cargo_output(&code.join("cache"));
        fs::write(
            code.join("cache/CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        cargo_output(&code.join("untagged"));
        fs::remove_file(code.join("untagged/CACHEDIR.TAG")).unwrap();

        let items = builds(&env(&fixture.root, vec![process("zsh", None)]));
        assert_eq!(items.len(), 5, "{items:#?}");
        let of = |label: &str| {
            let item = by_label(&items, label);
            assert_eq!(item.busy, None);
            (item.optional, item.note.clone().unwrap_or_default())
        };
        assert_eq!(of("target-linux  Cargo output"), (false, String::new()));
        for label in [
            "host  Cargo output",
            "ui-target  Cargo output",
            "moved  Cargo output",
        ] {
            let (optional, note) = of(label);
            assert!(optional && note.starts_with("It is outside its project"));
        }
        let (optional, note) = of("mixed  Cargo output");
        assert!(optional && note.contains("notes.md"), "{note}");
        // Another process that writes there holds it.
        let command = format!("rustc --out-dir {}/debug/deps", beside.display());
        let items = builds(&env(&fixture.root, vec![process(&command, None)]));
        assert!(
            by_label(&items, "target-linux  Cargo output")
                .busy
                .is_some()
        );
    }

    #[test]
    fn build_folders_on_a_disk_wait_for_the_runner_that_needs_them() {
        let fixture = Fixture::new("disk-build-rows");
        let checkout = fixture.repo.join("target");
        let runner = fixture.root.join("runners/one");
        let cache = fixture.root.join("ci-cache/app/targets/mac");
        let job = runner.join("_work/app/out");
        for folder in [&checkout, &cache, &job] {
            cargo_output(folder);
        }
        fs::write(fixture.repo.join("Cargo.toml"), b"[package]\n").unwrap();
        let gone = fixture.root.join("gone/target");
        let folders = [checkout.clone(), cache, job, gone, fixture.repo.clone()];
        let rows = |command: &str| {
            let env = env(&fixture.root, vec![process(command, None)]);
            let rows = disk_build_rows(&env, &folders);
            assert_eq!(rows.len(), 3, "{rows:#?}");
            rows
        };
        let busy = |command: &str| {
            let state = |item: Item| item.busy.unwrap_or_default();
            rows(command).into_iter().map(state).collect::<Vec<_>>()
        };
        let items = rows("zsh");
        assert!(items.iter().all(|item| item.busy.is_none()), "{items:#?}");
        // Only the output that git ignores in a checkout has a tick.
        let ticks: Vec<bool> = items.iter().map(|item| !item.optional).collect();
        assert_eq!(ticks, [true, false, false]);
        assert_eq!(items[0].action, Action::RemoveBuild { path: checkout });
        assert!(items[0].id.starts_with("disk-builds:"));
        let worker = format!("{}/bin/Runner.Worker spawnclient", runner.display());
        assert_eq!(
            busy(&worker),
            ["", "a CI job is running", "its runner works"]
        );
        let other = "/Users/me/two/bin/Runner.Worker spawnclient";
        assert_eq!(busy(other), ["", "a CI job is running", ""]);
    }

    #[test]
    fn builds_need_their_project_file() {
        let fixture = Fixture::new("build-kinds");
        let dir = &fixture.root;
        for child in ["build", ".dart_tool", ".cxx", ".godot", "node_modules"] {
            assert_eq!(build_kind(dir, child), None, "{child}");
        }
        for file in ["pubspec.yaml", "project.godot", "package.json"] {
            fs::write(dir.join(file), b"").unwrap();
        }
        assert_eq!(build_kind(dir, "build"), Some("Flutter build"));
        assert_eq!(build_kind(dir, ".dart_tool"), Some("Dart tool folder"));
        assert_eq!(build_kind(dir, ".godot"), Some(GODOT_IMPORTS));
        assert_eq!(build_kind(dir, "node_modules"), None);
        fs::write(dir.join("package-lock.json"), b"").unwrap();
        assert_eq!(build_kind(dir, "node_modules"), Some(NPM_PACKAGES));
    }

    #[test]
    fn old_ides_need_a_newer_version_and_no_app() {
        let fixture = Fixture::new("ides");
        let home = &fixture.root;
        for folder in [
            "Application Support/Google/AndroidStudio2026.2.2",
            "Application Support/Google/AndroidStudio2026.2.10",
            "Application Support/Google/Chrome",
            "Application Support/JetBrains/RustRover2026.1",
            "Application Support/JetBrains/RustRover2026.2",
            "Logs/Google/AndroidStudio2026.2.2",
        ] {
            fs::create_dir_all(home.join("Library").join(folder)).unwrap();
        }
        let app = home.join("Applications/RustRover.app/Contents/Resources");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("product-info.json"),
            b"{\n  \"dataDirectoryName\": \"RustRover2026.1\",\n}",
        )
        .unwrap();
        let installed = installed_ides(&[home.join("Applications")]);
        assert_eq!(installed, vec!["RustRover2026.1".to_owned()]);
        let items = old_ide_folders(&env(home, vec![process("zsh", None)]), &installed);
        assert_eq!(items.len(), 1, "{items:#?}");
        assert_eq!(items[0].label, "AndroidStudio2026.2.2");
        assert_eq!(items[0].paths.len(), 2);
    }

    #[test]
    fn plist_version_reads_the_short_version() {
        let dir = std::env::temp_dir().join("cransweep-plist-test");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Info.plist");
        fs::write(
            &file,
            "<dict><key>CFBundleShortVersionString</key>\n<string>158.0.1</string></dict>",
        )
        .unwrap();
        assert_eq!(plist_version(&file).as_deref(), Some("158.0.1"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rustup_reinstalls_versions_and_dated_channels_only() {
        assert!(rustup_can_install("1.96.1"));
        assert!(rustup_can_install("nightly-2026-10-03"));
        assert!(!rustup_can_install("esp-1.100.0"));
        assert!(!rustup_can_install("my-linked-toolchain"));
    }

    #[test]
    fn version_key_orders_ndks() {
        assert!(version_key("26.1.10909125") < version_key("28.2.13676358"));
    }
}
