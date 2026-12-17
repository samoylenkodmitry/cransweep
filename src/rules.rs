//! The rules. Each rule knows one kind of trash: where it lives, when it is
//! in use and how it is deleted.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::fsutil::{self, Process, name, output, subdirs, tilde};
use crate::icons;
use crate::model::{Action, Category, Item};

/// What the rules read once per scan.
pub struct Env {
    pub home: PathBuf,
    pub now: SystemTime,
    pub processes: Vec<Process>,
}

impl Env {
    pub fn read() -> Self {
        let now = SystemTime::now();
        Self {
            home: fsutil::home(),
            now,
            processes: fsutil::processes(now),
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.home.join(relative)
    }

    fn running(&self, needle: &str) -> bool {
        self.processes
            .iter()
            .any(|process| process.command.contains(needle))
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
        about: "The target, build and .build folders of Cargo, Gradle, CMake and SwiftPM \
                projects. The next build makes them again and takes longer once.",
        fresh_for: Some(Duration::from_secs(20 * 60)),
        min_bytes: 10 * MB,
        find: builds,
    },
    Rule {
        id: "codex-worktrees",
        title: "Codex worktrees",
        category: Category::Agents,
        icon: icons::AGENT,
        about: "Worktrees that Codex made for its tasks. A worktree with a change in the \
                last 8 hours stays. Deleting one also prunes its record in the repository.",
        fresh_for: Some(Duration::from_secs(8 * 3_600)),
        min_bytes: 0,
        find: codex_worktrees,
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
        find: metal_archives,
    },
    Rule {
        id: "package-caches",
        title: "Package manager caches",
        category: Category::Caches,
        icon: icons::PACKAGE,
        about: "Downloads that uv, npm, bun and Homebrew keep. The next install downloads \
                them again.",
        fresh_for: Some(Duration::from_secs(10 * 60)),
        min_bytes: 50 * MB,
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
        find: cargo,
    },
    Rule {
        id: "gradle",
        title: "Old Gradle versions",
        category: Category::Toolchains,
        icon: icons::LAYERS,
        about: "Gradle caches and distributions of versions that no daemon uses. The two \
                newest versions stay. A project on an old version downloads it again.",
        fresh_for: Some(Duration::from_secs(20 * 60)),
        min_bytes: MB,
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
        find: rust_toolchains,
    },
    Rule {
        id: "xcode",
        title: "Xcode leftovers",
        category: Category::Xcode,
        icon: icons::PHONE,
        about: "DerivedData, simulator runtimes with no simulator, data of deleted \
                simulators and old device support files. Xcode makes or downloads them again.",
        fresh_for: Some(Duration::from_secs(20 * 60)),
        min_bytes: MB,
        find: xcode,
    },
    Rule {
        id: "android",
        title: "Android SDK extras",
        category: Category::Android,
        icon: icons::ANDROID,
        about: "NDK versions older than the two newest and system images that no emulator \
                uses. The SDK manager downloads them again.",
        fresh_for: None,
        min_bytes: MB,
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
    static ACTIVE: std::sync::OnceLock<Vec<Rule>> = std::sync::OnceLock::new();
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

// ---- Build folders -------------------------------------------------------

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

fn builds(env: &Env) -> Vec<Item> {
    let mut found = Vec::new();
    let mut stack = vec![(env.home.clone(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        for child in subdirs(&dir) {
            let child_name = name(&child);
            if let Some(kind) = build_kind(&dir, &child_name) {
                if !git_tracked(&dir, &child_name) {
                    let project = name(&dir);
                    found.push(
                        Item::new(
                            "builds",
                            &child.to_string_lossy(),
                            format!("{project}  {kind}"),
                            Action::Remove(vec![child.clone()]),
                        )
                        .with_detail(tilde(&child)),
                    );
                }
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
                stack.push((child, depth + 1));
            }
        }
    }
    found
}

// The build system whose output a folder named `child` in `parent` is.
fn build_kind(parent: &Path, child: &str) -> Option<&'static str> {
    let has = |file: &str| parent.join(file).is_file();
    match child {
        "target" if has("Cargo.toml") => Some("Cargo target"),
        "build"
            if has("build.gradle")
                || has("build.gradle.kts")
                || has("settings.gradle")
                || has("settings.gradle.kts") =>
        {
            Some("Gradle build")
        }
        "build" if has("CMakeLists.txt") => Some("CMake build"),
        ".build" if has("Package.swift") => Some("SwiftPM build"),
        _ => None,
    }
}

// Whether git tracks files in `parent/child`: then the folder is source,
// such as the build scripts of the Flutter engine.
fn git_tracked(parent: &Path, child: &str) -> bool {
    let parent = parent.to_string_lossy();
    output("git", &["-C", &parent, "ls-files", "--", child])
        .is_some_and(|listed| !listed.trim().is_empty())
}

// ---- Codex worktrees -----------------------------------------------------

fn codex_worktrees(env: &Env) -> Vec<Item> {
    subdirs(&env.path(".codex/worktrees"))
        .into_iter()
        .map(|worktree| {
            let repos = worktree_repos(&worktree);
            let label = name(&worktree);
            Item::new(
                "codex-worktrees",
                &label,
                label.clone(),
                Action::RemoveWorktree {
                    path: worktree,
                    repos,
                },
            )
        })
        .collect()
}

// The repositories whose worktrees a Codex task folder holds: the folder
// itself or the folders in it can be worktrees.
fn worktree_repos(folder: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![folder.join(".git")];
    candidates.extend(subdirs(folder).into_iter().map(|dir| dir.join(".git")));
    let mut repos: Vec<PathBuf> = candidates
        .iter()
        .filter_map(|git| fs::read_to_string(git).ok())
        .filter_map(|text| {
            let gitdir = text.trim().strip_prefix("gitdir:")?.trim().to_owned();
            let gitdir = PathBuf::from(gitdir);
            // <repo>/.git/worktrees/<name>
            Some(gitdir.parent()?.parent()?.parent()?.to_path_buf())
        })
        .collect();
    repos.sort();
    repos.dedup();
    repos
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
                (None, None, Some(made)) => env
                    .now
                    .duration_since(made)
                    .is_ok_and(|age| age < UNKNOWN_APP_KEEPS),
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
        .map(|(_, copy)| fsutil::measure(copy).0)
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
    let tools: [(&str, &str, &str, Option<Vec<&str>>); 4] = [
        ("uv", ".cache/uv", "uv ", Some(vec!["uv", "cache", "clean"])),
        ("npm", ".npm/_cacache", "npm ", None),
        ("bun", ".bun/install/cache", "bun ", None),
        // Only the download folder: `brew cleanup` would also delete old
        // installed versions.
        ("Homebrew", "Library/Caches/Homebrew", "brew ", None),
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
        let busy = env.running(needle).then(|| format!("{tool} is running"));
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
    versions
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
        .collect()
}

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
    let mut ndks = subdirs(&sdk.join("ndk"));
    ndks.sort_by_key(|dir| version_key(&name(dir)));
    let old = ndks.len().saturating_sub(2);
    for ndk in ndks.into_iter().take(old) {
        let label = format!("NDK {}", name(&ndk));
        found.push(Item::new(
            "android",
            &label,
            label.clone(),
            Action::Remove(vec![ndk]),
        ));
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
