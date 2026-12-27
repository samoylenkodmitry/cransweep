//! Saves the work that exists only in a checkout as patches, before the
//! delete of the checkout. Each patch is proved: git applies the saved file
//! to the commit where it starts, and the result must be the same tree as the
//! work. Git writes only into a temporary folder here. It renews the dates of
//! some objects in the checkout, which `fsutil::measure` ignores, so a
//! checkout that stays does not look new.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::checkout::{self, Status, Unsaved};
use crate::fsutil::{self, name};

/// The folder in the home folder where the patches go.
pub const FOLDER: &str = "unmerged";

pub fn folder() -> PathBuf {
    fsutil::home().join(FOLDER)
}

// Files that take more are data, and no patch should hold them.
const MOST_FILES: u64 = 50_000_000;
const MOST_PATCH: u64 = 100_000_000;

// The line that Git LFS commits in place of a file. The file itself is in
// the `.git` folder that goes.
const LFS_POINTER: &str = "+version https://git-lfs.github.com/spec/";

/// Why no patch can hold the files of `dir` that are not committed, when
/// none can.
pub fn obstacle(dir: &Path) -> Option<String> {
    let listed = checkout::git(
        dir,
        &[
            "ls-files",
            "--modified",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    );
    let Some(listed) = listed else {
        return Some("git can't list them".to_owned());
    };
    let bytes: u64 = listed
        .split('\0')
        .filter(|path| !path.is_empty())
        .filter_map(|path| fs::symlink_metadata(dir.join(path)).ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum();
    if bytes > MOST_FILES {
        return Some(format!("too large for a patch, {}", fsutil::bytes(bytes)));
    }
    // A filter changes the contents that git stores, such as Git LFS.
    match filtered(dir, &listed) {
        Some(false) => None,
        Some(true) => Some("a git filter changes them".to_owned()),
        None => Some("git can't read their attributes".to_owned()),
    }
}

// Whether a git filter applies to one of the files `listed`.
fn filtered(dir: &Path, listed: &str) -> Option<bool> {
    let mut child = checkout::command(dir)
        .args(["check-attr", "-z", "--stdin", "filter"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;
    let text = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(listed.as_bytes()));
        let mut text = Vec::new();
        stdout.read_to_end(&mut text).ok().map(|_| text)
    })?;
    if !child.wait().ok()?.success() {
        return None;
    }
    // Each file gives its path, the attribute and the value.
    let text = String::from_utf8_lossy(&text);
    let mut values = text.split('\0').skip(2).step_by(3);
    Some(values.any(|value| value != "unspecified" && value != "unset"))
}

/// Saves `unsaved`, the work in the checkouts of `folder`, as patches below
/// `into` and returns their paths. After an error no new patch is left.
pub fn save(folder: &Path, unsaved: &[Unsaved], into: &Path) -> Result<Vec<PathBuf>, String> {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if real(into).starts_with(real(folder)) {
        return Err(format!("{} is inside it", fsutil::tilde(into)));
    }
    let mut created = Vec::new();
    let saved = save_all(folder, unsaved, into, &mut created);
    if saved.is_err() {
        discard(&created);
    }
    saved
}

/// Deletes patches that a save created.
fn discard(created: &[PathBuf]) {
    for path in created {
        let _ = fs::remove_file(path);
        // Only an empty folder goes.
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
}

fn save_all(
    folder: &Path,
    unsaved: &[Unsaved],
    into: &Path,
    created: &mut Vec<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    let mut checkouts: BTreeMap<&Path, Vec<&Unsaved>> = BTreeMap::new();
    for work in unsaved {
        checkouts.entry(&work.dir).or_default().push(work);
    }
    let mut saved = Vec::new();
    let mut scratches = Vec::new();
    for (dir, unsaved) in checkouts {
        let scratch = Scratch::new(dir)?;
        let mut parts = Vec::new();
        for work in unsaved {
            match &work.name {
                Some(name) => parts.push(Part {
                    suffix: Some(name.clone()),
                    about: format!("the commits of {name}"),
                    tree: scratch.tree(&work.tip)?,
                    work,
                }),
                None => parts.extend(scratch.files(work)?),
            }
        }
        let target = into.join(plain(&repository(dir)));
        for part in &parts {
            let text = scratch.patch(folder, part)?;
            let stem = file_stem(folder, dir, part.suffix.as_deref());
            let (path, new) = write_new(&target, &stem, &text)
                .map_err(|error| format!("{}: {error}", fsutil::tilde(&target)))?;
            if new {
                created.push(path.clone());
            }
            scratch.prove(part, &path)?;
            saved.push(path);
        }
        scratches.push(scratch);
    }
    // The patches of a large checkout take a while. Work of that time is in
    // none of them.
    for scratch in &scratches {
        scratch.unchanged()?;
    }
    Ok(saved)
}

// One state of a checkout, which gets a patch of its own.
struct Part<'a> {
    // What sets its file name apart from the one of the files.
    suffix: Option<String>,
    about: String,
    tree: String,
    work: &'a Unsaved,
}

// A temporary folder with an index and an object folder. Git reads the
// objects of the repository from there and writes its own beside them.
struct Scratch {
    root: PathBuf,
    dir: PathBuf,
    index: PathBuf,
    /// The index `FILES` holds the files of the checkout.
    has_files: std::cell::Cell<bool>,
}

const STAGED: &str = "staged";
const FILES: &str = "files";
const PROOF: &str = "proof";

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Scratch {
    fn new(dir: &Path) -> Result<Self, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let paths = checkout::git(
            dir,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "index",
                "--git-path",
                "objects",
            ],
        )
        .ok_or("git can't find its index")?;
        let mut paths = paths.lines();
        let (Some(index), Some(objects)) = (paths.next(), paths.next()) else {
            return Err("git can't find its index".to_owned());
        };
        let root = std::env::temp_dir().join(format!(
            "cransweep-patch-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let failed = |error: io::Error| format!("{}: {error}", root.display());
        // A crash can leave such a folder of another process with this number.
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("objects/info")).map_err(failed)?;
        fs::write(root.join("objects/info/alternates"), format!("{objects}\n")).map_err(failed)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            index: PathBuf::from(index),
            has_files: std::cell::Cell::new(false),
            root,
        })
    }

    // Git in the checkout, with the index `index` of this folder.
    fn command(&self, index: &str, args: &[&str]) -> Command {
        let mut command = checkout::command(&self.dir);
        command
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(["-c", "core.splitIndex=false"])
            .args(["-c", "apply.ignoreWhitespace=no"])
            .args(args)
            .env("GIT_INDEX_FILE", self.root.join(index))
            .env("GIT_OBJECT_DIRECTORY", self.root.join("objects"));
        command
    }

    fn run(&self, index: &str, args: &[&str]) -> Result<Output, String> {
        let result = self
            .command(index, args)
            .output()
            .map_err(|error| format!("git did not start: {error}"))?;
        if result.status.success() {
            return Ok(result);
        }
        let stderr = String::from_utf8_lossy(&result.stderr);
        let line = stderr.lines().last().unwrap_or("no message").trim();
        Err(format!("git {} failed: {line}", args[0]))
    }

    fn git(&self, index: &str, args: &[&str]) -> Result<String, String> {
        let result = self.run(index, args)?;
        Ok(String::from_utf8_lossy(&result.stdout).trim().to_owned())
    }

    fn tree(&self, commit: &str) -> Result<String, String> {
        self.git(FILES, &["rev-parse", &format!("{commit}^{{tree}}")])
    }

    // The files that are not committed, and those that are staged when the
    // folder has others.
    fn files<'a>(&self, work: &'a Unsaved) -> Result<Vec<Part<'a>>, String> {
        if self.index.exists() {
            fs::copy(&self.index, self.root.join(STAGED))
                .map_err(|error| format!("{}: {error}", fsutil::tilde(&self.index)))?;
        }
        let staged = self.git(STAGED, &["write-tree"])?;
        // A new index from the tree has no marks of `git update-index`, which
        // hide changes.
        self.git(FILES, &["read-tree", &staged])?;
        self.git(FILES, &["-c", "advice.addEmbeddedRepo=false", "add", "-A"])?;
        let files = self.git(FILES, &["write-tree"])?;
        self.has_files.set(true);
        self.unchanged()?;
        self.no_foreign_checkouts(&work.tip, &files)?;
        let (base, head) = (self.tree(&work.base)?, self.tree(&work.tip)?);
        let mut parts = Vec::new();
        if files != base {
            parts.push(Part {
                suffix: None,
                about: work.reason.clone(),
                tree: files.clone(),
                work,
            });
        }
        if ![&files, &base, &head].contains(&&staged) {
            parts.push(Part {
                suffix: Some(STAGED.to_owned()),
                about: "the staged files, which differ from those in the folder".to_owned(),
                tree: staged,
                work,
            });
        }
        Ok(parts)
    }

    // Whether the checkout still has the files that the index `FILES` holds.
    fn unchanged(&self) -> Result<(), String> {
        if !self.has_files.get() {
            return Ok(());
        }
        let saved = Status::read(&self.git_raw(FILES, Status::ARGS)?);
        let real = checkout::git(&self.dir, Status::ARGS).ok_or("git status failed")?;
        let ignored = |status: Status| status.ignored.into_iter().collect::<BTreeSet<_>>();
        // The second letter is the state of the file in the folder.
        if saved.changed.iter().any(|letters| !letters.ends_with(' ')) {
            return Err("git can't take all its files into a patch".to_owned());
        }
        // The window named only the files that the real index ignores.
        if !ignored(saved).is_subset(&ignored(Status::read(&real))) {
            return Err("git ignores one of its files that are not committed".to_owned());
        }
        Ok(())
    }

    fn git_raw(&self, index: &str, args: &[&str]) -> Result<String, String> {
        let result = self.run(index, args)?;
        Ok(String::from_utf8_lossy(&result.stdout).into_owned())
    }

    // Git keeps only the commit number of a checkout inside another one. The
    // review covers the checkouts that it knows, each by itself.
    fn no_foreign_checkouts(&self, head: &str, files: &str) -> Result<(), String> {
        let changes = self.git_raw(
            FILES,
            &["diff-tree", "-r", "-z", "--no-renames", head, files],
        )?;
        let mut entries = changes.split('\0');
        while let (Some(change), Some(path)) = (entries.next(), entries.next()) {
            if change.split(' ').nth(1) == Some("160000")
                && checkout::kind(&self.dir.join(path)).is_none()
            {
                return Err(format!("git has no copy of the repository {path}"));
            }
        }
        Ok(())
    }

    // The text of the patch for `part`: lines for a reader, then the change.
    fn patch(&self, folder: &Path, part: &Part) -> Result<Vec<u8>, String> {
        let Unsaved { dir, tip, base, .. } = part.work;
        let mut head = vec![
            "Cransweep saved this work before it deleted the checkout.".to_owned(),
            format!("Folder: {}", dir.display()),
        ];
        if dir != folder {
            head.push(format!("Deleted with: {}", folder.display()));
        }
        if let Some(server) = server(dir) {
            head.push(format!("Repository: {server}"));
        }
        if let Some(branch) = checkout::branch(dir) {
            head.push(format!("Branch of the folder: {branch}"));
        }
        head.push(format!("Contents: {}", part.about));
        head.push(format!("Apply on commit: {base}"));
        head.push(format!(
            "Use: git switch --detach {base}, then git apply <this file>"
        ));
        let log = self.git(
            FILES,
            &[
                "log",
                "--reverse",
                "--max-count=200",
                "--date=short",
                "--format=%h %ad %an%n%w(0,4,4)%B",
                &format!("{base}..{tip}"),
            ],
        )?;
        if !log.is_empty() {
            head.push(String::new());
            head.push("The patch holds these commits as one change:".to_owned());
            head.extend(log.lines().map(str::to_owned));
        }
        // Git takes lines before the first change for a comment. The mark
        // keeps a commit message from looking like a change.
        let mut text: Vec<u8> = head
            .iter()
            .map(|line| format!("# {line}").trim_end().to_owned() + "\n")
            .collect::<String>()
            .into_bytes();
        text.push(b'\n');
        let mut child = self
            .command(
                FILES,
                &[
                    "diff-tree",
                    "-r",
                    "-p",
                    "--binary",
                    "--full-index",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--submodule=short",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    base,
                    &part.tree,
                ],
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("git did not start: {error}"))?;
        let read = child
            .stdout
            .take()
            .map(|stdout| stdout.take(MOST_PATCH + 1).read_to_end(&mut text));
        let status = child.wait();
        if text.len() as u64 > MOST_PATCH {
            return Err("its work is too large for a patch".to_owned());
        }
        if !matches!(read, Some(Ok(_))) || !status.is_ok_and(|status| status.success()) {
            return Err("git can't write its work as a patch".to_owned());
        }
        let pointer = LFS_POINTER.as_bytes();
        if text
            .split(|byte| *byte == b'\n')
            .any(|line| line.starts_with(pointer))
        {
            return Err("Git LFS keeps some of its files outside the commits".to_owned());
        }
        Ok(text)
    }

    // Applies the saved patch to its commit and compares the result.
    fn prove(&self, part: &Part, patch: &Path) -> Result<(), String> {
        let patch = patch.to_string_lossy();
        self.git(PROOF, &["read-tree", &part.work.base])?;
        self.git(
            PROOF,
            &["apply", "--cached", "--whitespace=nowarn", "--", &patch],
        )?;
        if self.git(PROOF, &["write-tree"])? != part.tree {
            return Err("the patch does not give its files back".to_owned());
        }
        Ok(())
    }
}

// The address of the origin of `dir`, without a user name or a password.
fn server(dir: &Path) -> Option<String> {
    checkout::origin(dir).or_else(|| {
        let url = checkout::git(dir, &["config", "--get", "remote.origin.url"])?;
        let url = url.trim();
        (url.starts_with('/') || url.starts_with("file://")).then(|| url.to_owned())
    })
}

// The name of the repository of `dir`: that of its origin, or that of its
// main folder.
fn repository(dir: &Path) -> String {
    let main = || match checkout::kind(dir) {
        Some(checkout::Kind::Worktree { repo, .. }) => name(&repo),
        _ => name(dir),
    };
    checkout::git(dir, &["config", "--get", "remote.origin.url"])
        .and_then(|url| {
            let last = url.trim().trim_end_matches('/').rsplit(['/', ':']).next()?;
            let last = last.strip_suffix(".git").unwrap_or(last);
            (!last.is_empty()).then(|| last.to_owned())
        })
        .unwrap_or_else(main)
}

// The file name of a patch without its ending: the folder that goes, the
// checkout in it and the branch.
fn file_stem(folder: &Path, dir: &Path, suffix: Option<&str>) -> String {
    let mut stem = name(folder);
    let inner = dir.strip_prefix(folder).unwrap_or(Path::new(""));
    for part in inner.components() {
        stem.push('-');
        stem.push_str(&part.as_os_str().to_string_lossy());
    }
    if let Some(suffix) = suffix {
        stem.push('-');
        stem.push_str(suffix);
    }
    plain(&stem)
}

// `text` as a file name without marks that a shell reads.
fn plain(text: &str) -> String {
    const LONGEST: usize = 150;
    let text: String = text
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() => c,
            '.' | '_' | '-' => c,
            _ => '-',
        })
        .take(LONGEST)
        .collect();
    match text.trim_start_matches(['.', '-']) {
        "" => "checkout".to_owned(),
        text => text.to_owned(),
    }
}

// Writes `text` to `<stem>.patch` in `folder`, or to the first name with a
// number that is free. A file with the same contents is taken as it is. The
// answer tells whether the file is new.
fn write_new(folder: &Path, stem: &str, text: &[u8]) -> io::Result<(PathBuf, bool)> {
    fs::create_dir_all(folder)?;
    let mut number = 1;
    loop {
        let path = folder.join(match number {
            1 => format!("{stem}.patch"),
            _ => format!("{stem}-{number}.patch"),
        });
        number += 1;
        // Work can hold a password that its folder kept from other users.
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        let mut file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if fs::read(&path).is_ok_and(|other| other == text) {
                    return Ok((path, false));
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        return match file.write_all(text).and_then(|()| file.sync_all()) {
            Ok(()) => Ok((path, true)),
            Err(error) => {
                let _ = fs::remove_file(&path);
                Err(error)
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkout::tests::{Fixture, commit, run};
    use crate::model::{Action, Item};
    use crate::nuke::{Outcome, nuke};
    use std::os::unix::fs::PermissionsExt;
    use std::time::SystemTime;

    impl Fixture {
        fn clone_to(&self, place: &str) -> PathBuf {
            let to = self.root.join(place);
            let origin = self.root.join("origin.git");
            let paths = [origin.to_str().unwrap(), to.to_str().unwrap()];
            run(&self.root, &["clone", "-q", paths[0], paths[1]]);
            to
        }

        // Deletes `path` like the window does after a yes to its question.
        fn delete(&self, path: &Path, saves: bool) -> Outcome {
            let path = path.to_path_buf();
            let mut item = Item::new("test", "key", "test", Action::RemoveWorktree { path });
            item.saves = saves;
            nuke(&[item], &self.root.join("unmerged"), &mut |_| {})
        }

        // The files that a new clone of the origin, or the clone `from`, has
        // after the steps in the head of the patch `name`.
        fn restored(&self, from: Option<&Path>, name: &str) -> BTreeMap<String, Entry> {
            let patch = self.root.join("unmerged/origin").join(name);
            let text = String::from_utf8_lossy(&fs::read(&patch).unwrap()).into_owned();
            let base = text
                .lines()
                .find_map(|line| line.strip_prefix("# Apply on commit: "))
                .unwrap();
            let fresh = from.map_or_else(|| self.clone_to("fresh"), Path::to_path_buf);
            run(&fresh, &["switch", "-q", "--detach", base]);
            run(&fresh, &["apply", patch.to_str().unwrap()]);
            let files = contents(&fresh);
            if from.is_none() {
                fs::remove_dir_all(&fresh).unwrap();
            }
            files
        }
    }

    type Entry = (bool, Vec<u8>);

    // Each file of a checkout with its executable bit and its bytes.
    fn contents(dir: &Path) -> BTreeMap<String, Entry> {
        let mut found = BTreeMap::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(folder) = stack.pop() {
            for entry in fs::read_dir(&folder).unwrap().flatten() {
                let (path, meta) = (entry.path(), entry.metadata().unwrap());
                if entry.file_name() == ".git" {
                    continue;
                }
                if meta.is_dir() {
                    stack.push(path);
                    continue;
                }
                let bytes = if meta.is_symlink() {
                    let to = fs::read_link(&path).unwrap();
                    to.to_string_lossy().into_owned().into_bytes()
                } else {
                    fs::read(&path).unwrap()
                };
                let key = path.strip_prefix(dir).unwrap().to_string_lossy();
                let runs = meta.permissions().mode() & 0o100 != 0;
                found.insert(key.into_owned(), (runs, bytes));
            }
        }
        found
    }

    // The changes that text diffs lose or that git treats in a way of its own.
    fn change_files(dir: &Path) {
        let bytes: Vec<u8> = (0..70_000u32)
            .map(|n| (n.wrapping_mul(n) >> 7) as u8)
            .collect();
        fs::create_dir_all(dir.join("new folder/deep")).unwrap();
        fs::write(dir.join("new folder/deep/größe 'x'.bin"), &bytes).unwrap();
        fs::write(dir.join("Cargo.toml"), b"[package]\r\nname = \"x\"  \n\n\n").unwrap();
        fs::write(dir.join("no-newline"), b"diff --git a/x b/x\n--- a/x").unwrap();
        fs::write(dir.join("empty"), b"").unwrap();
        fs::write(dir.join("run.sh"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("no-newline", dir.join("link")).unwrap();
        fs::remove_file(dir.join("goes.txt")).unwrap();
        fs::remove_file(dir.join("turns")).unwrap();
        fs::create_dir(dir.join("turns")).unwrap();
        fs::write(dir.join("turns/into-a-folder"), b"x").unwrap();
    }

    fn start(label: &str) -> Fixture {
        let fixture = Fixture::new(label);
        fs::write(fixture.repo.join("goes.txt"), b"goes\n").unwrap();
        fs::write(fixture.repo.join("turns"), b"turns\n").unwrap();
        commit(&fixture.repo, "more files");
        run(&fixture.repo, &["push", "-q", "origin", "main"]);
        fixture
    }

    #[test]
    fn a_deleted_clone_comes_back_from_the_server_and_its_patches() {
        let fixture = start("patch-clone");
        let copy = fixture.clone_to("code/copy");
        run(&copy, &["checkout", "-q", "-b", "side/idea"]);
        fs::write(copy.join("idea.rs"), b"idea\n").unwrap();
        commit(
            &copy,
            "side\n\ndiff --git a/Cargo.toml b/Cargo.toml\n--- a/Cargo.toml",
        );
        let idea = contents(&copy);
        run(&copy, &["checkout", "-q", "main"]);
        fs::write(copy.join("main.rs"), b"committed\n").unwrap();
        commit(&copy, "on main");
        let main = contents(&copy);
        fs::write(copy.join("main.rs"), b"staged\n").unwrap();
        run(&copy, &["add", "main.rs"]);
        let staged = contents(&copy);
        fs::write(copy.join("main.rs"), b"in the folder\n").unwrap();
        change_files(&copy);
        let files = contents(&copy);

        let outcome = fixture.delete(&copy, true);
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert!(!copy.exists());
        let mut names: Vec<String> = outcome.saved.iter().map(|path| name(path)).collect();
        names.sort();
        let expected = [
            ("copy-main.patch", &main),
            ("copy-side-idea.patch", &idea),
            ("copy-staged.patch", &staged),
            ("copy.patch", &files),
        ];
        assert_eq!(names, expected.map(|(name, _)| name));
        for (name, files) in expected {
            assert_eq!(&fixture.restored(None, name), files, "{name}");
        }
    }

    #[test]
    fn a_deleted_worktree_comes_back_from_its_repository_and_its_patch() {
        let fixture = start("patch-worktree");
        let task = fixture.root.join("code/task");
        let dir = task.join("app");
        fs::create_dir_all(&task).unwrap();
        let path = dir.to_str().unwrap();
        run(&fixture.repo, &["worktree", "add", "-q", "-b", "t", path]);
        fs::write(dir.join("ahead.rs"), b"only on the branch\n").unwrap();
        commit(&dir, "ahead");
        // Git tells nothing about a change of a file with this mark.
        fs::write(dir.join(".gitignore"), b"target\n# hidden\n").unwrap();
        run(&dir, &["update-index", "--assume-unchanged", ".gitignore"]);
        change_files(&dir);
        let files = contents(&dir);
        let outcome = fixture.delete(&task, true);
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert!(!task.exists());
        assert_eq!(
            fixture.restored(Some(&fixture.repo), "task-app.patch"),
            files
        );
    }

    #[test]
    fn commits_on_no_branch_come_back() {
        let fixture = start("patch-detached");
        let dir = fixture.worktree("detached");
        run(&dir, &["checkout", "-q", "--detach"]);
        fs::write(dir.join("a.rs"), b"a\n").unwrap();
        commit(&dir, "a");
        let head = contents(&dir);
        fs::remove_file(dir.join("a.rs")).unwrap();
        fs::write(dir.join("b.rs"), b"b\n").unwrap();
        let files = contents(&dir);
        let outcome = fixture.delete(&dir, true);
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(fixture.restored(None, "detached-HEAD.patch"), head);
        assert_eq!(fixture.restored(None, "detached.patch"), files);
    }

    #[test]
    fn a_checkout_stays_when_its_work_cannot_be_saved() {
        let fixture = start("patch-fails");
        let task = fixture.root.join("code/task");
        let first = fixture.clone_to("code/task/a");
        let second = fixture.clone_to("code/task/b");
        fs::write(first.join("new.rs"), b"first").unwrap();
        fs::write(second.join("new.rs"), b"second").unwrap();
        let unmerged = fixture.root.join("unmerged");
        let stays = |outcome: Outcome, reason: &str| {
            assert_eq!((outcome.deleted, outcome.freed), (0, 0));
            assert!(outcome.errors[0].contains(reason), "{:?}", outcome.errors);
            assert_eq!(outcome.saved, Vec::<PathBuf>::new());
            assert_eq!(fs::read(first.join("new.rs")).unwrap(), b"first");
            assert_eq!(fs::read(second.join("new.rs")).unwrap(), b"second");
        };
        // The window did not name the work.
        stays(fixture.delete(&task, false), "a: 1 file is not committed");
        assert!(!unmerged.exists());
        // The folder of the patches can't be made.
        fs::write(&unmerged, b"a file").unwrap();
        stays(fixture.delete(&task, true), "unmerged");
        fs::remove_file(&unmerged).unwrap();
        // The review does not see a repository whose .git folder is elsewhere.
        // The patch of the first checkout goes again.
        let inner = second.join("inner");
        let elsewhere = fixture.root.join("elsewhere");
        fs::create_dir(&inner).unwrap();
        let separate = format!("--separate-git-dir={}", elsewhere.display());
        run(&inner, &["init", "-q", &separate]);
        fs::write(inner.join("x"), b"x").unwrap();
        commit(&inner, "x");
        stays(fixture.delete(&task, true), "the repository inner");
        assert_eq!(fsutil::subdirs(&unmerged), Vec::<PathBuf>::new());
        fs::remove_dir_all(&inner).unwrap();
        // Git LFS commits a pointer and keeps the file in the .git folder.
        fs::write(
            second.join("film"),
            b"version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 1\n",
        )
        .unwrap();
        commit(&second, "film");
        stays(fixture.delete(&task, true), "Git LFS");
    }

    #[test]
    fn a_save_changes_neither_the_checkout_nor_other_patches() {
        let fixture = start("patch-reads");
        let copy = fixture.clone_to("code/copy");
        change_files(&copy);
        let dates = |dir: &Path| {
            let mut found: BTreeMap<PathBuf, SystemTime> = BTreeMap::new();
            let mut stack = vec![dir.to_path_buf()];
            while let Some(path) = stack.pop() {
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    stack.extend(fs::read_dir(&path).unwrap().flatten().map(|e| e.path()));
                }
                found.insert(path, meta.modified().unwrap());
            }
            found
        };
        let into = fixture.root.join("unmerged");
        fs::create_dir_all(into.join("origin")).unwrap();
        fs::write(into.join("origin/copy.patch"), b"of the person").unwrap();
        let before = dates(&copy);
        let newest = fsutil::measure(&copy).newest;
        let review = checkout::review_now(&copy, None);
        let save = || save(&copy, &review.unsaved, &into).unwrap();
        let saved = save();
        let after = dates(&copy);
        let new: Vec<_> = after
            .iter()
            .filter(|(path, date)| before.get(*path) != Some(date))
            .filter(|(path, _)| !path.starts_with(copy.join(".git/objects")))
            .collect();
        assert!(new.is_empty(), "{new:?}");
        assert_eq!(after.len(), before.len());
        assert_eq!(fsutil::measure(&copy).newest, newest);
        assert_eq!(saved, [into.join("origin/copy-2.patch")]);
        // The same work does not get a second file.
        assert_eq!(save(), saved);
        let other = fs::read(into.join("origin/copy.patch")).unwrap();
        assert_eq!(other, b"of the person");
        let mode = fs::metadata(&saved[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // Patches in the folder that goes would go with it.
        let inside = super::save(&copy, &review.unsaved, &copy.join("unmerged"));
        assert!(inside.unwrap_err().contains("is inside it"));
    }

    #[test]
    fn a_wrong_patch_and_a_late_change_are_noticed() {
        let fixture = start("patch-proof");
        let copy = fixture.clone_to("code/copy");
        fs::write(copy.join("new.rs"), b"new\n").unwrap();
        let review = checkout::review_now(&copy, None);
        let scratch = Scratch::new(&copy).unwrap();
        let mut parts = scratch.files(&review.unsaved[0]).unwrap();
        let part = &mut parts[0];
        let text = scratch.patch(&copy, part).unwrap();
        let path = fixture.root.join("work.patch");
        fs::write(&path, &text).unwrap();
        scratch.prove(part, &path).unwrap();
        let cut = String::from_utf8(text).unwrap().replace("+new", "+old");
        fs::write(&path, cut).unwrap();
        let error = scratch.prove(part, &path).unwrap_err();
        assert!(error.contains("does not give its files back"), "{error}");
        fs::write(&path, b"# only a head\n").unwrap();
        assert!(scratch.prove(part, &path).is_err());
        // Work that came while the patches were written.
        scratch.unchanged().unwrap();
        fs::write(copy.join("late.rs"), b"late").unwrap();
        assert!(scratch.unchanged().is_err());
        fs::remove_file(copy.join("late.rs")).unwrap();
        fs::write(copy.join("new.rs"), b"newer\n").unwrap();
        assert!(scratch.unchanged().is_err());
    }

    #[test]
    fn file_names_are_plain() {
        let dir = Path::new("/a/task 1/sub/app");
        assert_eq!(
            file_stem(Path::new("/a/task 1"), dir, Some("feat/$x")),
            "task-1-sub-app-feat--x"
        );
        assert_eq!(file_stem(dir, dir, None), "app");
        assert_eq!(plain("../.."), "checkout");
    }
}
