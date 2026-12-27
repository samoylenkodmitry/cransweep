//! Folders that repeat: copies of a project without git, and series of
//! folders whose names differ only in a date, a hash or a number.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::checkout::{self, Kind};
use crate::fsutil::{self, Size, name, tilde};
use crate::model::{Action, Item};
use crate::nuke;
use crate::rules::{Env, Tree, build_kind, is_cargo_output};

// ---- Copies of projects --------------------------------------------------

/// A file that marks the top folder of a project.
const PROJECT_FILES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "settings.gradle",
    "settings.gradle.kts",
    "pubspec.yaml",
    "CMakeLists.txt",
    "go.mod",
    "pyproject.toml",
    "Package.swift",
    "Makefile",
    "justfile",
];

// Entries that tools make in a project. Two copies of it can differ in them.
const MADE_BY_TOOLS: &[&str] = &[
    ".git",
    ".DS_Store",
    ".gradle",
    ".idea",
    ".dart_tool",
    ".build",
    ".cxx",
    "Pods",
    "build",
    "dist",
    "node_modules",
    "out",
    "target",
];

/// The part of the files, in percent, that two folders share when one is a
/// copy of the other. Modules of one project share less.
const COPY_SHARE: usize = 50;
/// Two small projects can share a template.
const COPY_FILES: usize = 20;
/// The files of a larger folder are not compared.
const MOST_FILES: usize = 300_000;

/// A folder with a project that is a copy of `kept`.
pub(crate) struct ProjectCopy {
    path: PathBuf,
    kept: PathBuf,
    /// The files of the copy without build output.
    files: usize,
    /// Those with the same path and size in `kept`.
    same: usize,
}

/// Whether a folder with these files and subfolders is the top of a project.
pub(crate) fn is_project(files: &[PathBuf], folders: &[PathBuf]) -> bool {
    files
        .iter()
        .any(|file| PROJECT_FILES.contains(&name(file).as_str()))
        || folders
            .iter()
            .any(|folder| folder.extension().is_some_and(|end| end == "xcodeproj"))
}

fn hash_of(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

// The names in the top folder of a project.
fn top_names(project: &Path) -> HashSet<u64> {
    let (folders, files) = fsutil::entries(project);
    folders
        .iter()
        .chain(&files)
        .map(|path| name(path))
        .filter(|entry| !MADE_BY_TOOLS.contains(&entry.as_str()))
        .map(hash_of)
        .collect()
}

// Whether 60 % of the names in the smaller set are in the other one, and
// enough of them to mean something.
fn alike(one: &HashSet<u64>, other: &HashSet<u64>) -> bool {
    let shared = one.intersection(other).count();
    shared >= 4 && shared * 10 >= one.len().min(other.len()) * 6
}

/// The files of a project without build output.
struct Manifest {
    /// One hash for the path and the size of each file.
    files: HashSet<u64>,
    newest: Option<SystemTime>,
}

impl Manifest {
    fn read(project: &Path) -> Option<Self> {
        let mut manifest = Self {
            files: HashSet::new(),
            newest: None,
        };
        let mut stack = vec![project.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let (folders, files) = fsutil::entries(&dir);
            for file in files {
                let Ok(meta) = fs::symlink_metadata(&file) else {
                    continue;
                };
                // Every project has the same empty files.
                if meta.len() == 0 || name(&file) == ".DS_Store" {
                    continue;
                }
                let relative = file.strip_prefix(project).unwrap_or(&file);
                manifest.files.insert(hash_of((relative, meta.size())));
                manifest.newest = manifest.newest.max(meta.modified().ok());
            }
            if manifest.files.len() > MOST_FILES {
                return None;
            }
            stack.extend(folders.into_iter().filter(|folder| {
                let folder_name = name(folder);
                !matches!(folder_name.as_str(), ".git" | ".gradle" | "node_modules")
                    && build_kind(&dir, &folder_name).is_none()
                    && !is_cargo_output(folder)
            }));
        }
        (manifest.files.len() >= COPY_FILES).then_some(manifest)
    }

    fn shared(&self, other: &Self) -> usize {
        self.files.intersection(&other.files).count()
    }

    // How much of this folder is in `other`, when that makes it a copy.
    fn copy_of(&self, other: &Self) -> Option<usize> {
        let same = self.shared(other);
        (same * 100 >= self.files.len() * COPY_SHARE).then_some(same)
    }
}

/// The copies among `projects`, folders that are in no checkout. A copy of a
/// clone goes and the clone stays. Of copies without a clone the newest one
/// stays.
pub(crate) fn find_copies(projects: &[PathBuf], clones: &[&Path]) -> Vec<ProjectCopy> {
    let names: HashMap<&Path, HashSet<u64>> = projects
        .iter()
        .map(PathBuf::as_path)
        .chain(clones.iter().copied())
        .collect::<Vec<_>>()
        .chunks(256)
        .flat_map(|part| {
            part.iter()
                .copied()
                .zip(fsutil::parallel(part, |path| top_names(path)))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut manifests: HashMap<&Path, Option<Manifest>> = HashMap::new();
    let mut found = Vec::new();
    // Folders with a copy, in both roles. What is inside them is no news.
    let mut settled: HashSet<&Path> = HashSet::new();
    let mut waiting: Vec<&Path> = projects.iter().map(PathBuf::as_path).collect();
    waiting.sort_by_key(|path| (path.components().count(), path.to_path_buf()));
    let mut open: Vec<&Path> = Vec::new();
    // Whole projects first. The parts of a project take their turn when the
    // project itself has no copy.
    loop {
        let covered = |path: &Path| path.ancestors().any(|above| settled.contains(above));
        waiting.retain(|path| !covered(path));
        open.retain(|path| !covered(path));
        let known: HashSet<&Path> = waiting.iter().copied().collect();
        let (outer, inner): (Vec<&Path>, Vec<&Path>) = waiting
            .iter()
            .partition(|path| !path.ancestors().skip(1).any(|above| known.contains(above)));
        if outer.is_empty() {
            return found;
        }
        waiting = inner;
        open.extend(outer);
        open.sort_by_key(|path| (path.components().count(), path.to_path_buf()));

        let partners: Vec<(&Path, Vec<&Path>, Vec<&Path>)> = fsutil::parallel(&open, |path| {
            let own = &names[path];
            let alike_to = |others: &[&'_ Path]| -> Vec<usize> {
                others
                    .iter()
                    .enumerate()
                    .filter(|(_, other)| {
                        !other.starts_with(path)
                            && !path.starts_with(other)
                            && alike(own, &names[*other])
                    })
                    .map(|(at, _)| at)
                    .collect()
            };
            (alike_to(clones), alike_to(&open))
        })
        .into_iter()
        .zip(&open)
        .map(|((of_clones, of_projects), path)| {
            (
                *path,
                of_clones.into_iter().map(|at| clones[at]).collect(),
                of_projects.into_iter().map(|at| open[at]).collect(),
            )
        })
        .collect();
        let wanted: Vec<&Path> = partners
            .iter()
            .filter(|(_, of_clones, of_projects)| !of_clones.is_empty() || !of_projects.is_empty())
            .flat_map(|(path, of_clones, _)| of_clones.iter().chain([path]).copied())
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|path| !manifests.contains_key(path))
            .collect();
        let read = fsutil::parallel(&wanted, |path| Manifest::read(path));
        manifests.extend(wanted.into_iter().zip(read));

        for (path, of_clones, of_projects) in &partners {
            if path.ancestors().any(|above| settled.contains(above)) {
                continue;
            }
            let Some(own) = &manifests.get(path).and_then(Option::as_ref) else {
                continue;
            };
            let share = |other: &&&Path| {
                let other = manifests.get(**other)?.as_ref()?;
                own.copy_of(other)
            };
            let clone = of_clones
                .iter()
                .filter_map(|clone| Some((share(&clone)?, *clone)))
                .max_by_key(|(same, clone)| (*same, std::cmp::Reverse(*clone)));
            if let Some((same, clone)) = clone {
                settled.insert(path);
                found.push(ProjectCopy {
                    path: path.to_path_buf(),
                    kept: clone.to_path_buf(),
                    files: own.files.len(),
                    same,
                });
                continue;
            }
            let mut group: Vec<(&Path, &Manifest)> = of_projects
                .iter()
                .filter(|other| !other.ancestors().any(|above| settled.contains(above)))
                .filter_map(|other| {
                    let theirs = manifests.get(other)?.as_ref()?;
                    // A small part of a larger project is no copy of it.
                    (own.copy_of(theirs).is_some() && theirs.copy_of(own).is_some())
                        .then_some((*other, theirs))
                })
                .collect();
            if group.is_empty() {
                continue;
            }
            group.push((path, own));
            group.sort_by_key(|(path, manifest)| (manifest.newest, *path));
            let Some((kept, newest)) = group.pop() else {
                continue;
            };
            settled.insert(kept);
            for (path, manifest) in group {
                if let Some(same) = manifest.copy_of(newest) {
                    settled.insert(path);
                    found.push(ProjectCopy {
                        path: path.to_path_buf(),
                        kept: kept.to_path_buf(),
                        files: manifest.files.len(),
                        same,
                    });
                }
            }
        }
    }
}

fn copies_in(tree: &Tree) -> &[ProjectCopy] {
    tree.copies.get_or_init(|| {
        let clones: Vec<&Path> = tree
            .checkouts
            .iter()
            .filter(|checkout| checkout.kind == Kind::Clone && !checkout.nested)
            .map(|checkout| checkout.path.as_path())
            .collect();
        find_copies(&tree.projects, &clones)
    })
}

pub fn copies(env: &Env) -> Vec<Item> {
    copies_in(env.tree())
        .iter()
        .filter(|copy| nuke::guard(&copy.path).is_ok())
        .map(|copy| {
            let kept = tilde(&copy.kept);
            let other = copy.files - copy.same;
            let percent = copy.same * 100 / copy.files;
            Item::new(
                "copies",
                &copy.path.to_string_lossy(),
                format!("{}  {percent}% the same", name(&copy.path)),
                Action::RemoveClone {
                    path: copy.path.clone(),
                    kept: copy.kept.clone(),
                },
            )
            .busy(env.used_by(&copy.path))
            .optional(true)
            .with_note(if other == 0 {
                format!(
                    "{kept} stays. It has all {} files of this copy, by path and size.",
                    copy.files
                )
            } else {
                let rest = match other {
                    1 => "1 file differs or is only here".to_owned(),
                    _ => format!("{other} files differ or are only here"),
                };
                format!(
                    "{kept} stays. It has {percent}% of the files of this copy, by path and \
                     size. {rest}."
                )
            })
        })
        .collect()
}

// ---- Series --------------------------------------------------------------

/// Two folders with such names are common.
const SERIES_MEMBERS: usize = 3;
/// What a delete of the older members of a series frees at least.
const SERIES_BYTES: u64 = if cfg!(test) { 20_000_000 } else { 500_000_000 };
const ARCHIVES: &[&str] = &[
    "aab", "apk", "dmg", "gz", "img", "ipa", "iso", "tar", "tgz", "xz", "zip", "zst",
];
const MONTHS: &[&str] = &[
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Folders or archives side by side whose names have one shape.
pub(crate) struct Series {
    folder: PathBuf,
    members: Vec<PathBuf>,
    /// The members are files.
    archives: bool,
    /// The names have letters besides the part that varies.
    named: bool,
    in_git: bool,
}

impl Series {
    pub(crate) fn folders(&self) -> &[PathBuf] {
        if self.archives { &[] } else { &self.members }
    }
}

/// `name` with a `#` in place of each number, date, hash and random ending.
/// `None` for a name without them.
fn shape(name: &str) -> Option<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut shape = String::new();
    let mut at = 0;
    while at < chars.len() {
        if is_uuid(&chars[at..]) {
            shape.push('#');
            at += 36;
            continue;
        }
        let length = chars[at..]
            .iter()
            .take_while(|letter| letter.is_alphanumeric())
            .count();
        if length == 0 {
            shape.push(chars[at]);
            at += 1;
            continue;
        }
        let word = &chars[at..at + length];
        let ending = at > 0 && at + length == chars.len();
        if is_hash(word) || is_date(word) || (ending && is_random(word)) {
            shape.push('#');
        } else {
            for letter in word {
                if !letter.is_ascii_digit() {
                    shape.push(*letter);
                } else if !shape.ends_with('#') {
                    shape.push('#');
                }
            }
        }
        at += length;
    }
    shape.contains('#').then_some(shape)
}

fn is_uuid(chars: &[char]) -> bool {
    chars.len() >= 36
        && chars[..36].iter().enumerate().all(|(at, letter)| {
            if matches!(at, 8 | 13 | 18 | 23) {
                *letter == '-'
            } else {
                letter.is_ascii_hexdigit()
            }
        })
}

fn is_hash(word: &[char]) -> bool {
    word.len() >= 7
        && word.iter().any(char::is_ascii_digit)
        && word
            .iter()
            .all(|letter| matches!(letter, '0'..='9' | 'a'..='f'))
}

// Such as `dec21`.
fn is_date(word: &[char]) -> bool {
    let letters: String = word
        .iter()
        .filter(|letter| !letter.is_ascii_digit())
        .map(|letter| letter.to_ascii_lowercase())
        .collect();
    letters.len() < word.len() && MONTHS.contains(&letters.as_str())
}

// The ending that `mktemp` gives a name, such as `80EzKBZn`.
fn is_random(word: &[char]) -> bool {
    let class = |letter: &char| {
        if letter.is_ascii_digit() {
            0
        } else if letter.is_uppercase() {
            1
        } else {
            2
        }
    };
    let changes = word
        .windows(2)
        .filter(|pair| class(&pair[0]) != class(&pair[1]))
        .count();
    let digit = word.iter().any(char::is_ascii_digit);
    matches!(word.len(), 6 | 8 | 10 | 12) && changes >= if digit { 3 } else { 4 }
}

/// The series among the `folders` and `files` in `parent`.
pub(crate) fn series_in(
    parent: &Path,
    folders: &[PathBuf],
    files: &[PathBuf],
    in_git: bool,
) -> Vec<Series> {
    let archive = |file: &&PathBuf| {
        file.extension()
            .is_some_and(|end| ARCHIVES.contains(&end.to_string_lossy().as_ref()))
    };
    let mut groups: BTreeMap<(bool, String), Vec<PathBuf>> = BTreeMap::new();
    for (archives, path) in folders
        .iter()
        .map(|folder| (false, folder))
        .chain(files.iter().filter(archive).map(|file| (true, file)))
    {
        if let Some(shape) = shape(&name(path)) {
            groups
                .entry((archives, shape))
                .or_default()
                .push(path.clone());
        }
    }
    groups
        .into_iter()
        .filter(|(_, members)| members.len() >= SERIES_MEMBERS)
        .map(|((archives, shape), members)| {
            let stem = match shape.split_once('.') {
                Some((stem, _)) if archives => stem,
                _ => &shape,
            };
            Series {
                folder: parent.to_path_buf(),
                members,
                archives,
                named: stem.chars().any(char::is_alphabetic),
                in_git,
            }
        })
        .collect()
}

// The paths of `members` that git ignores and has no file of. All are in the
// repository at `root`. Git needs long to load the list of files of a large one,
// so it gets one question about all of them.
fn ignored(root: &Path, members: &[PathBuf]) -> HashSet<PathBuf> {
    let asked: Vec<String> = members
        .iter()
        .filter_map(|member| Some(member.strip_prefix(root).ok()?.to_str()?.to_owned()))
        .collect();
    // Without this option git looks for each path in the whole list.
    let question = ["check-ignore", "-z", "--stdin", "--no-index"];
    // Git ends with 1 when it ignores none.
    let Some((0, ignored)) = checkout::ask(root, &question, &asked.join("\0")) else {
        return HashSet::new();
    };
    let kept = [
        "ls-files",
        "-z",
        "--cached",
        "--ignored",
        "--exclude-standard",
    ];
    let Some(kept) = checkout::git(root, &kept) else {
        return HashSet::new();
    };
    let kept: HashSet<&Path> = kept
        .split('\0')
        .flat_map(|file| Path::new(file).ancestors())
        .collect();
    ignored
        .split('\0')
        .filter(|path| !path.is_empty() && !kept.contains(Path::new(path)))
        .map(|path| root.join(path))
        .collect()
}

pub fn series(env: &Env) -> Vec<Item> {
    let tree = env.tree();
    let copies: HashSet<&Path> = copies_in(tree)
        .iter()
        .map(|copy| copy.path.as_path())
        .collect();
    // The rule for copies says that this folder stays.
    let promised = |member: &Path| {
        copies_in(tree)
            .iter()
            .find(|copy| copy.kept.starts_with(member))
            .map(|copy| format!("the copy of {} that stays is in it", name(&copy.kept)))
    };
    let all: Vec<&Series> = tree.series.iter().collect();
    let all: Vec<(&Series, Vec<PathBuf>)> = fsutil::parallel(&all, |series| {
        // Only git can say that folders with bare numbers are output. They
        // can also be the chapters of a book.
        if !series.named && !series.in_git {
            return None;
        }
        let members: Vec<PathBuf> = series
            .members
            .iter()
            .filter(|member| {
                nuke::guard(member).is_ok()
                    && !copies.contains(member.as_path())
                    && !member.join(".git").exists()
            })
            .cloned()
            .collect();
        (members.len() >= SERIES_MEMBERS).then_some((*series, members))
    })
    .into_iter()
    .flatten()
    .collect();
    let mut repositories: BTreeMap<&Path, Vec<PathBuf>> = BTreeMap::new();
    for (series, members) in all.iter().filter(|(series, _)| series.in_git) {
        let root = series
            .folder
            .ancestors()
            .find(|folder| folder.join(".git").exists());
        repositories
            .entry(root.unwrap_or(&series.folder))
            .or_default()
            .extend(members.iter().cloned());
    }
    let repositories: Vec<(&Path, Vec<PathBuf>)> = repositories.into_iter().collect();
    let output: HashSet<PathBuf> =
        fsutil::parallel(&repositories, |(root, members)| ignored(root, members))
            .into_iter()
            .flatten()
            .collect();
    let mut found: Vec<(&Series, Vec<(PathBuf, Size)>)> = fsutil::parallel(&all, |found| {
        let (series, members) = found;
        let members: Vec<PathBuf> = members
            .iter()
            .filter(|member| !series.in_git || output.contains(*member))
            .cloned()
            .collect();
        if members.len() < SERIES_MEMBERS {
            return None;
        }
        let mut members: Vec<(PathBuf, Size)> = members
            .into_iter()
            .map(|member| {
                let size = env.measure(&member);
                (member, size)
            })
            .collect();
        // The newest first.
        members.sort_by(|a, b| b.1.newest.cmp(&a.1.newest).then_with(|| b.0.cmp(&a.0)));
        let older: u64 = members[1..].iter().map(|(_, size)| size.bytes).sum();
        (older >= SERIES_BYTES).then_some((*series, members))
    })
    .into_iter()
    .flatten()
    .collect();
    let outer: HashSet<PathBuf> = found
        .iter()
        .flat_map(|(_, members)| members.iter().map(|(member, _)| member.clone()))
        .collect();
    // A series inside a member of another one goes with that member.
    found.retain(|(series, _)| !series.folder.ancestors().any(|above| outer.contains(above)));
    found
        .into_iter()
        .flat_map(|(series, mut members)| {
            let count = members.len();
            let (newest, size) = members.remove(0);
            let newest = format!("{} ({})", name(&newest), fsutil::bytes(size.bytes));
            let kind = if series.archives { "files" } else { "folders" };
            members
                .into_iter()
                .map(|(member, _)| {
                    let action = if series.archives {
                        Action::Remove(vec![member.clone()])
                    } else {
                        Action::RemoveWorktree {
                            path: member.clone(),
                        }
                    };
                    Item::new(
                        "series",
                        &member.to_string_lossy(),
                        format!("{}  1 of {count}", name(&member)),
                        action,
                    )
                    .busy(promised(&member))
                    .busy(env.used_by(&member))
                    .optional(true)
                    .with_note(format!(
                        "One of {count} {kind} with such a name. {newest} is the newest and \
                         stays. This one can be the only copy of its files."
                    ))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_leaves_out_what_varies() {
        for (name, expected) in [
            ("coordination-20261214", "coordination-#"),
            ("alloy4718-dec21", "alloy#-#"),
            ("wasm-9038bfe6444e3d63a54fa998ebf46b99405e9586", "wasm-#"),
            ("20260528_165710_3d_stress", "#_#_#d_stress"),
            ("run-013d1bf4-dd84-49b1-9f93-e7f9a9ae3317", "run-#"),
            ("review-80EzKBZn", "review-#"),
            ("850", "#"),
        ] {
            assert_eq!(shape(name).as_deref(), Some(expected), "{name}");
        }
        for name in ["module_common", "my-FirstApp", "facade", "decade", "may"] {
            assert_eq!(shape(name), None, "{name}");
        }
    }
}
