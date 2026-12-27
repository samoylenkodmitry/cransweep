//! The things Cransweep finds and the ways it deletes them.

use std::path::PathBuf;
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
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Builds,
        Category::Checkouts,
        Category::Caches,
        Category::Agents,
        Category::Ci,
        Category::Xcode,
        Category::Android,
        Category::Toolchains,
        Category::Browsers,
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
    /// Runs a program with its arguments: the tool that owns the data
    /// deletes it, so its own records stay right.
    Run(Vec<String>),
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
    /// The newest change under the paths.
    pub newest: Option<SystemTime>,
    /// Why the item can't be deleted now, when it can't.
    pub busy: Option<String>,
    /// A fact the person should know before deleting, shown under the item.
    pub note: Option<String>,
    /// The item starts without a tick: its delete costs more than a new
    /// build or download, so the person picks it.
    pub optional: bool,
    /// The item holds work without a copy, and its note says which. The
    /// delete saves that work as patches first.
    pub saves: bool,
    pub action: Action,
}

impl Item {
    pub fn new(rule: &str, key: &str, label: impl Into<String>, action: Action) -> Self {
        let paths = match &action {
            Action::Remove(paths) => paths.clone(),
            Action::RemoveWorktree { path } | Action::RemoveClone { path, .. } => {
                vec![path.clone()]
            }
            Action::Run(_) => Vec::new(),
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
            newest: None,
            busy: None,
            note: None,
            optional: false,
            saves: false,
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

    pub fn optional(mut self, optional: bool) -> Self {
        self.optional = optional;
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}
