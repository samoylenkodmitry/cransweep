//! The things Cransweep finds and the ways it deletes them.

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A group of rules, shown as one filter chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Builds,
    Checkouts,
    Caches,
    Agents,
    Ci,
    Xcode,
    Android,
    Toolchains,
    Browsers,
    Programs,
    Files,
}

impl Category {
    pub const ALL: [Category; 11] = [
        Category::Builds,
        Category::Checkouts,
        Category::Caches,
        Category::Agents,
        Category::Ci,
        Category::Xcode,
        Category::Android,
        Category::Toolchains,
        Category::Browsers,
        Category::Programs,
        Category::Files,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::Builds => "Builds",
            Category::Checkouts => "Checkouts",
            Category::Caches => "Caches",
            Category::Agents => "Agents",
            Category::Ci => "CI",
            Category::Xcode => "Xcode",
            Category::Android => "Android",
            Category::Toolchains => "Toolchains",
            Category::Browsers => "Browsers",
            Category::Programs => "Programs",
            Category::Files => "Big files",
        }
    }
}

/// What tells a file from another one at the same path, such as the file of a
/// second disk with the same name, and from a later version of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    device: u64,
    inode: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    pub fn of(meta: &Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            length: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// A line on a card about what the rule read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// The disk whose free space the line tells.
    pub space_of: Option<PathBuf>,
}

impl From<String> for Line {
    fn from(text: String) -> Self {
        Self {
            text,
            space_of: None,
        }
    }
}

/// How an item is deleted.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Deletes each path with everything under it.
    Remove(Vec<PathBuf>),
    /// Deletes a worktree, or a folder with worktrees in it, then the
    /// records of these worktrees in their repositories. The delete asks git
    /// once more whether work would be lost, and saves it when the item says
    /// so.
    RemoveWorktree { path: PathBuf },
    /// Deletes a clone of a repository that has another clone, `kept`, or a
    /// copy of the project in `kept`. The delete asks git once more whether
    /// work would be lost.
    RemoveClone { path: PathBuf, kept: PathBuf },
    /// Deletes the output in the build folder `folder`, when it still is one:
    /// `parts`, which is the folder itself when it holds nothing else.
    RemoveBuild {
        folder: PathBuf,
        parts: Vec<PathBuf>,
    },
    /// Deletes `paths`, which are in the build folder `folder` and which Cargo
    /// did not make.
    RemoveBeside {
        folder: PathBuf,
        paths: Vec<PathBuf>,
    },
    /// Deletes the builds in a Cargo target folder that no build needs at that
    /// moment. The folder itself stays.
    RemoveOldBuilds { path: PathBuf },
    /// Deletes one file of the person when it is still the one that the scan
    /// saw. A locked file stays.
    RemoveFile { path: PathBuf, seen: Stamp },
    /// Runs a program with its arguments: the tool that owns the data
    /// deletes it, so its own records stay right.
    Run(Vec<String>),
    /// Asks the program `pid` to quit when it is still the one that started at
    /// `started`.
    Stop { pid: u32, started: u64 },
}

impl Action {
    /// The build folder in which the action deletes output or what lies beside
    /// it.
    pub fn build_folder(&self) -> Option<&Path> {
        match self {
            Action::RemoveBuild { folder, .. } | Action::RemoveBeside { folder, .. } => {
                Some(folder)
            }
            _ => None,
        }
    }
}

/// One thing that can be deleted.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Stable across scans: the rule id and the path or name.
    pub id: String,
    pub label: String,
    pub detail: String,
    /// The paths whose size the item reports.
    pub paths: Vec<PathBuf>,
    pub bytes: u64,
    /// The memory of the program that the item stands for. It is no disk
    /// space, so `bytes` is 0 then.
    pub memory: u64,
    /// The newest change under the paths.
    pub newest: Option<SystemTime>,
    /// Why the item can't be deleted now, when it can't.
    pub busy: Option<String>,
    /// What works with the item now. It stays until the person forces its
    /// delete. Only the items of build folders have this.
    pub in_use: Option<String>,
    /// A fact the person should know before deleting, shown under the item.
    pub note: Option<String>,
    /// The item starts without a tick: its delete costs more than a new
    /// build or download, so the person picks it.
    pub optional: bool,
    /// The item holds work without a copy, and its note says which. The
    /// delete saves that work as patches first.
    pub saves: bool,
    /// The item has a row only when it is old: a big file or an entry of a
    /// temporary folder. Another item shows while it is young and stays.
    pub loose: bool,
    pub action: Action,
}

impl Item {
    pub fn new(rule: &str, key: &str, label: impl Into<String>, action: Action) -> Self {
        let paths = match &action {
            Action::Remove(paths)
            | Action::RemoveBuild { parts: paths, .. }
            | Action::RemoveBeside { paths, .. } => paths.clone(),
            Action::RemoveWorktree { path }
            | Action::RemoveClone { path, .. }
            | Action::RemoveFile { path, .. } => vec![path.clone()],
            // The size is not that of the folder.
            Action::RemoveOldBuilds { .. } | Action::Run(_) | Action::Stop { .. } => Vec::new(),
        };
        let detail = paths
            .first()
            .map(|path| crate::fsutil::tilde(path))
            .unwrap_or_default();
        Self {
            id: format!("{rule}:{key}"),
            label: label.into(),
            detail,
            paths,
            bytes: 0,
            memory: 0,
            newest: None,
            busy: None,
            in_use: None,
            note: None,
            optional: false,
            saves: false,
            loose: false,
            action,
        }
    }

    pub fn measured(mut self, paths: Vec<PathBuf>) -> Self {
        if self.detail.is_empty() {
            self.detail = paths
                .first()
                .map(|path| crate::fsutil::tilde(path))
                .unwrap_or_default();
        }
        self.paths = paths;
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn busy(mut self, reason: Option<String>) -> Self {
        if self.busy.is_none() {
            self.busy = reason;
        }
        self
    }

    pub fn in_use(mut self, reason: Option<String>) -> Self {
        if self.in_use.is_none() {
            self.in_use = reason;
        }
        self
    }

    /// Why the item stays unless the person forces its delete.
    pub fn held(&self) -> Option<&str> {
        self.busy.as_deref().or(self.in_use.as_deref())
    }

    pub fn optional(mut self, optional: bool) -> Self {
        self.optional = optional;
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}
