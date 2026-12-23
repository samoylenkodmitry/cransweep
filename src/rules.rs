//! The rules. Each rule knows one kind of trash: where it lives, when it is
//! in use and how it is deleted.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use crate::checkout::{self, Kind, Progress};
use crate::fsutil::{self, Process, Size, name, output, subdirs, tilde};
use crate::icons;
use crate::model::{Action, Category, Item};
use crate::nuke;

/// What the rules read once per scan.
pub struct Env {
    pub home: PathBuf,
    pub now: SystemTime,
    pub processes: Vec<Process>,
    tree: OnceLock<Tree>,
}

impl Env {
    pub fn read() -> Self {
        let now = SystemTime::now();
        Self {
            home: fsutil::home(),
            now,
            processes: fsutil::processes(now),
            tree: OnceLock::new(),
        }
    }

    // The projects under home. The first rule that asks walks the folders.
    fn tree(&self) -> &Tree {
        self.tree.get_or_init(|| Tree::walk(&self.home))
    }

    /// The size of `path`. A build folder that several rules cover, such as
    /// one in a worktree, is measured once for each scan.
    pub fn measure(&self, path: &Path) -> Size {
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
    fn used_by(&self, dir: &Path) -> Option<String> {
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

    fn first_start(&self, needle: &str) -> Option<SystemTime> {
        self.processes
            .iter()
            .filter(|process| process.command.contains(needle))
            .map(|process| process.started)
            .min()
    }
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
    /// An item with a change this recent counts as in use.
    pub fresh_for: Option<Duration>,
    /// Smaller items are not shown.
    pub min_bytes: u64,
    /// The items can hold the work of the person in git checkouts. A scan
    /// and a delete ask git about each of them.
    pub asks_git: bool,
    pub find: fn(&Env) -> Vec<Item>,
}

impl PartialEq for Rule {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

const MB: u64 = 1_000_000;

pub const RULES: &[Rule] = &[
    Rule {
        id: "builds",
        title: "Build folders",
        category: Category::Builds,
        icon: icons::HAMMER,
        about: "The build output of Cargo, Gradle, CMake, SwiftPM and Flutter projects, the \
                import caches of Godot and npm packages. The next build makes them again \
                and takes longer once.",
        fresh_for: Some(Duration::from_secs(20 * 60)),
        min_bytes: 10 * MB,
        asks_git: true,
        find: builds,
    },
    Rule {
        id: "codex-worktrees",
        title: "Codex worktrees",
        category: Category::Agents,
        icon: icons::AGENT,
        about: "Worktrees that Codex made for its tasks. A worktree stays when it changed in \
                the last 8 hours, or when it has uncommitted files or commits on no branch.",
        fresh_for: Some(Duration::from_secs(8 * 3_600)),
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
                its worktree goes. Merged ones have a tick. A worktree stays when it has \
                uncommitted files or commits on no branch, or when it changed in the last \
                8 hours.",
        fresh_for: Some(Duration::from_secs(8 * 3_600)),
        min_bytes: 0,
        asks_git: true,
        find: worktrees,
    },
    Rule {
        id: "clones",
        title: "Duplicate clones",
        category: Category::Checkouts,
        icon: icons::COPY,
        about: "Second clones of a repository that has another clone on this Mac. One stays \
                when it has uncommitted files, stashes or commits that the server did not \
                have at the last fetch. None has a tick, so pick the ones you no longer need.",
        fresh_for: Some(Duration::from_secs(24 * 3_600)),
        min_bytes: 0,
        asks_git: true,
        find: clones,
    },
    Rule {
        id: "agent-scratch",
        title: "Agent scratch folders",
        category: Category::Agents,
        icon: icons::AGENT,
        about: "Temporary files that Claude Code sessions leave in /private/tmp. A folder \
                stays for a day after its last change. It also stays while a checkout in it \
                has work that is not saved.",
        fresh_for: Some(Duration::from_secs(24 * 3_600)),
        min_bytes: MB,
        asks_git: true,
        find: agent_scratch,
    },
    Rule {
        id: "ci",
        title: "CI caches",
        category: Category::Ci,
        icon: icons::SERVER,
        about: "Build caches and runner workspaces of the self-hosted GitHub runners. \
                The next job clones and builds again. They wait while a job runs.",
        fresh_for: None,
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
        fresh_for: None,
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
        fresh_for: Some(Duration::from_secs(10 * 60)),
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
        fresh_for: None,
        min_bytes: MB,
        asks_git: false,
        find: metal_archives,
    },
    Rule {
        id: "package-caches",
        title: "Package manager caches",
        category: Category::Caches,
        icon: icons::PACKAGE,
        about: "Files that uv, npm, bun, Homebrew, the GitHub CLI and the Dart analyzer \
                keep. The tools download or compute them again.",
        fresh_for: Some(Duration::from_secs(10 * 60)),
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
                the ones it needs. They wait while Cargo runs.",
        fresh_for: None,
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
        fresh_for: Some(Duration::from_secs(20 * 60)),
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
        fresh_for: None,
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
        fresh_for: Some(Duration::from_secs(7 * 24 * 3_600)),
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
                downloads them again.",
        fresh_for: Some(Duration::from_secs(20 * 60)),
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
        fresh_for: None,
        min_bytes: MB,
        asks_git: false,
        find: android,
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
];
const HIDDEN_ALLOWED: &[&str] = &[".codex", ".gemini", ".claude", ".worktrees"];
const SKIP_ANYWHERE: &[&str] = &["node_modules", ".git", ".svn", ".hg"];
const MAX_DEPTH: usize = 8;

// A folder with a `.git` entry.
struct Checkout {
    path: PathBuf,
    kind: Kind,
    /// Another checkout holds it.
    nested: bool,
}

struct Build {
    folder: PathBuf,
    project: PathBuf,
    kind: &'static str,
    /// The project is in a git checkout.
    in_git: bool,
}

// What the walk of the home folder found.
struct Tree {
    builds: Vec<Build>,
    checkouts: Vec<Checkout>,
    /// The size of each build folder, measured by the first rule that asks.
    sizes: HashMap<PathBuf, OnceLock<Size>>,
}

impl Tree {
    fn walk(home: &Path) -> Self {
        let mut builds = Vec::new();
        let mut checkouts = Vec::new();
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
            for child in subdirs(&dir) {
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
                    continue;
                }
                if child_name.ends_with(".app") || child_name.ends_with(".photoslibrary") {
                    continue;
                }
                if depth + 1 < MAX_DEPTH {
                    stack.push((child, depth + 1, inside));
                }
            }
        }
        checkouts.sort_by(|a, b| a.path.cmp(&b.path));
        let sizes = builds
            .iter()
            .map(|build| (build.folder.clone(), OnceLock::new()))
            .collect();
        Self {
            builds,
            checkouts,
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
    fsutil::parallel(&env.tree().builds, |build| {
        let Build {
            folder,
            project,
            kind,
            in_git,
        } = build;
        if nuke::guard(folder).is_err() {
            return None;
        }
        let state = git_state(project, &name(folder));
        if state == GitState::Tracked {
            return None;
        }
        let editor =
            (*kind == GODOT_IMPORTS && env.running("Godot")).then(|| "Godot is running".to_owned());
        let item = Item::new(
            "builds",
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
fn is_cargo_output(folder: &Path) -> bool {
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
    scratch_folders(env, &fsutil::claude_scratch())
}

// The session folders under `root`: `<project path with dashes>/<session>`,
// and `<user>/<session>` or `s/<session>`. Other folders there have names
// that agents chose, which other sessions can share.
fn scratch_folders(env: &Env, root: &Path) -> Vec<Item> {
    let sessions: Vec<(String, PathBuf)> = subdirs(root)
        .into_iter()
        .filter_map(|group| {
            let project = match name(&group).as_str() {
                group if group == "s" || group == name(&env.home) => "Claude session".to_owned(),
                project if project.starts_with('-') => project
                    .rsplit_once("-projects-")
                    .map_or(project, |(_, last)| last)
                    .trim_start_matches('-')
                    .to_owned(),
                _ => return None,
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
                .busy(job.clone()),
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

fn browser_clones(env: &Env) -> Vec<Item> {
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
        // A copy made after the running app started can be the one it uses.
        let running_since = known.and_then(|(_, _, needle)| env.first_start(needle));
        let mut stale = Vec::new();
        let mut kept = 0usize;
        for copy in subdirs(&folder) {
            let made = fs::symlink_metadata(&copy)
                .and_then(|meta| meta.modified())
                .ok();
            let in_use = match (known, running_since, made) {
                (_, Some(start), Some(made)) => made >= start,
                (_, Some(_), None) => true,
                (Some(_), None, _) => false,
                // An app Cransweep does not know: its process can't be
                // told, so copies of the last day stay.
                (None, None, Some(made)) => fsutil::younger(env.now, made, UNKNOWN_APP_KEEPS),
                (None, None, None) => true,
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
            format!("{app}  {} copies", stale.len()),
            Action::Remove(stale),
        )
        .with_detail(tilde(&folder))
        .with_note(format!(
            "The copies come from {versions} app versions. APFS shares their blocks with \
             each other, so the size is an estimate. {kept} newer copies stay while the app runs."
        ));
        item.paths = Vec::new();
        item.bytes = estimate;
        found.push(item);
    }
    found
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
    found
}

// ---- Cargo ---------------------------------------------------------------

fn cargo(env: &Env) -> Vec<Item> {
    let busy =
        (env.running("/cargo ") || env.running("/rustc ")).then(|| "Cargo is building".to_owned());
    [
        (".cargo/git/checkouts", "Git checkouts"),
        (".cargo/registry/src", "Unpacked crate sources"),
        (".cargo/registry/cache", "Downloaded crate archives"),
    ]
    .into_iter()
    .map(|(relative, label)| (env.path(relative), label))
    .filter(|(path, _)| path.is_dir())
    .map(|(path, label)| {
        Item::new("cargo", label, label, Action::Remove(vec![path])).busy(busy.clone())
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
    let Some(devices) = output("xcrun", &["simctl", "list", "devices", "-j"])
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    else {
        return found;
    };
    let by_runtime = devices["devices"].as_object().cloned().unwrap_or_default();
    let unavailable = by_runtime
        .values()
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
    for (id, runtime) in runtimes.as_object().cloned().unwrap_or_default() {
        let identifier = runtime["runtimeIdentifier"].as_str().unwrap_or_default();
        let used = by_runtime
            .get(identifier)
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
        let mut item = Item::new(
            "xcode",
            &id,
            format!("Runtime {platform} {version}, no simulator uses it"),
            Action::Run(vec![
                "xcrun".into(),
                "simctl".into(),
                "runtime".into(),
                "delete".into(),
                id.clone(),
            ]),
        )
        .with_detail(runtime["path"].as_str().unwrap_or_default().to_owned());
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
mod tests {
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

    fn env(home: &Path, processes: Vec<Process>) -> Env {
        Env {
            home: home.to_path_buf(),
            now: SystemTime::now(),
            processes,
            tree: OnceLock::new(),
        }
    }

    fn process(command: &str, folder: Option<&Path>) -> Process {
        Process {
            started: SystemTime::now(),
            command: command.to_owned(),
            folder: folder.map(Path::to_path_buf),
        }
    }

    // The items of a rule two days from now, when the files that a test just
    // wrote are old.
    fn later(id: &str, env: &mut Env) -> Vec<Item> {
        env.now = SystemTime::now() + Duration::from_secs(48 * 3_600);
        crate::store::scan_rule(rule(id).unwrap(), env)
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
        assert_eq!(state("dirty").0.as_deref(), Some("1 file is not committed"));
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
        assert_eq!(
            by_label(&items, "dirty  app").busy.as_deref(),
            Some("app: 1 file is not committed")
        );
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
    fn cargo_output(folder: &Path) {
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
