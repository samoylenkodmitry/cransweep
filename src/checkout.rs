//! Git checkouts, and what a delete of one would lose. Every git call here
//! only reads: `--no-optional-locks` keeps `git status` from writing the
//! index, which would make each scan look like work in the checkout.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::fsutil::{self, name, subdirs};
use crate::patch;
use crate::rules::build_kind;

/// What a folder with a `.git` entry is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A repository of its own.
    Clone,
    /// A folder that `git worktree add` made. `gitdir` holds its HEAD and
    /// index inside the repository `repo`.
    Worktree { gitdir: PathBuf, repo: PathBuf },
    /// A repository without files of a checkout.
    Bare,
}

/// Work that exists only in a checkout and that a patch can hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsaved {
    /// The checkout with the work.
    pub dir: PathBuf,
    /// The branch or the tag whose commits have no copy. `None` stands for
    /// the files that are not committed.
    pub name: Option<String>,
    /// The last commit of the work, HEAD for files.
    pub tip: String,
    /// The commit where the patch starts. It does not go with the checkout:
    /// the server, the clone that stays or the repository of the worktree
    /// has it.
    pub base: String,
    /// One line for the window.
    pub reason: String,
}

/// What git says about a delete of a checkout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Review {
    /// Work that exists only here and that no patch can hold. Cransweep does
    /// not delete the checkout.
    pub blocker: Option<String>,
    /// Work that exists only here. A delete saves it as patches first.
    pub unsaved: Vec<Unsaved>,
    /// Files that git does not keep, that no build makes again and that the
    /// other checkout does not have.
    pub only_here: Vec<String>,
}

impl Review {
    fn blocked(reason: impl Into<String>) -> Self {
        Self {
            blocker: Some(reason.into()),
            ..Self::default()
        }
    }

    /// What of `unsaved` and `only_here` the person should know before a
    /// delete.
    pub fn note(&self) -> Option<String> {
        let mut note = Vec::new();
        if !self.unsaved.is_empty() {
            note.push(format!(
                "Only here: {}. The delete saves this work as patches in ~/{} first.",
                self.reasons(),
                patch::FOLDER
            ));
        }
        if !self.only_here.is_empty() {
            note.push(format!(
                "Git has no copy of these ignored files: {}.",
                some(self.only_here.iter().map(String::as_str))
            ));
            if !self.unsaved.is_empty() {
                note.push("The patches leave them out.".to_owned());
            }
        }
        (!note.is_empty()).then(|| note.join(" "))
    }

    /// The work of `unsaved` in one line.
    pub fn reasons(&self) -> String {
        some(self.unsaved.iter().map(|work| work.reason.as_str()))
    }
}

// The first of `lines` and how many more there are.
fn some<'a>(lines: impl ExactSizeIterator<Item = &'a str>) -> String {
    const SHOWN: usize = 3;
    let more = lines.len().saturating_sub(SHOWN);
    let shown = lines.take(SHOWN).collect::<Vec<_>>().join(", ");
    if more > 0 {
        format!("{shown} and {more} more")
    } else {
        shown
    }
}

/// Git in `dir`, without the monitor daemon and without a new index after a
/// read.
pub fn command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(dir);
    command
}

/// The output of git in `dir`, or `None` when it fails.
pub fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let result = command(dir).args(args).output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).into_owned())
}

/// The exit code and the answer of git in `dir` to `input`.
pub fn ask(dir: &Path, args: &[&str], input: &str) -> Option<(i32, String)> {
    let mut child = command(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;
    let text = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input.as_bytes()));
        let mut text = Vec::new();
        stdout.read_to_end(&mut text).ok().map(|_| text)
    });
    let code = child.wait().ok()?.code()?;
    Some((code, String::from_utf8_lossy(&text?).into_owned()))
}

/// The kind of the checkout at `dir`. `None` for a folder that is no
/// repository and for a submodule, which belongs to the checkout around it.
pub fn kind(dir: &Path) -> Option<Kind> {
    let dot_git = dir.join(".git");
    let Ok(meta) = fs::symlink_metadata(&dot_git) else {
        let bare =
            dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir();
        return bare.then_some(Kind::Bare);
    };
    if meta.is_dir() {
        // Git takes a folder without HEAD for no repository. macOS leaves
        // such ones in /private/tmp, where it deletes old files.
        return dot_git.join("HEAD").exists().then_some(Kind::Clone);
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let gitdir = dir.join(text.trim().strip_prefix("gitdir:")?.trim());
    // <repo>/.git/worktrees/<name>, or <repo>.git/worktrees/<name> when the
    // repository is bare.
    let worktrees = gitdir.parent()?;
    if name(worktrees) != "worktrees" {
        return None;
    }
    let common = worktrees.parent()?;
    let repo = if name(common) == ".git" {
        common.parent()?.to_path_buf()
    } else {
        common.to_path_buf()
    };
    Some(Kind::Worktree { gitdir, repo })
}

/// What a delete of `folder` would lose. `repositories` are the ones that
/// `fsutil::measure` found in it. `kept` is another clone of the repository
/// at `folder`, which stays.
pub fn review(folder: &Path, repositories: &[PathBuf], kept: Option<&Path>) -> Review {
    let mut review = Review::default();
    for dir in repositories {
        let path = dir.strip_prefix(folder).unwrap_or(dir);
        let own = path.as_os_str().is_empty();
        let part = match kind(dir) {
            Some(Kind::Worktree { gitdir, repo }) => review_worktree(dir, &gitdir, &repo),
            Some(Kind::Clone) => review_clone(folder, dir, kept.filter(|_| own)),
            Some(Kind::Bare) => review_bare(dir),
            None => continue,
        };
        let place = |text: String, joint: &str| {
            if own {
                text
            } else {
                format!("{}{joint}{text}", path.display())
            }
        };
        if review.blocker.is_none() {
            review.blocker = part.blocker.map(|reason| place(reason, ": "));
        }
        review
            .unsaved
            .extend(part.unsaved.into_iter().map(|work| Unsaved {
                reason: place(work.reason, ": "),
                ..work
            }));
        review
            .only_here
            .extend(part.only_here.into_iter().map(|file| place(file, "/")));
    }
    review
}

/// `review` after a new walk of `folder`.
pub fn review_now(folder: &Path, kept: Option<&Path>) -> Review {
    review(folder, &fsutil::measure(folder).repositories, kept)
}

// A bare repository does not record what it pushed. One with a commit can
// hold the only copy.
fn review_bare(dir: &Path) -> Review {
    match git(dir, &["for-each-ref", "--count=1"]) {
        Some(refs) if refs.trim().is_empty() => Review::default(),
        _ => Review::blocked("a bare repository can hold the only copy of its commits"),
    }
}

/// What a delete of the worktree at `dir` would lose. Commits on a branch
/// are not lost: the branch stays in the repository.
pub fn review_worktree(dir: &Path, gitdir: &Path, repo: &Path) -> Review {
    if !gitdir.is_dir() {
        return Review::blocked("its repository is gone, so git can't say what is saved");
    }
    if gitdir.join("locked").exists() {
        return Review::blocked("git worktree lock holds it");
    }
    if !subdirs(&gitdir.join("modules")).is_empty() {
        return Review::blocked("git keeps the commits of its submodules only here");
    }
    if let Some(reason) = unfinished(gitdir) {
        return Review::blocked(reason);
    }
    let Some(head) = commit(dir, "HEAD") else {
        return Review::blocked("git can't read its commit");
    };
    if branch(dir).is_some() || on_a_ref(dir, "HEAD", ALL_REFS) {
        return review_files(dir, Some(repo), Vec::new(), &head, &head);
    }
    let reason = "its commits are on no branch";
    let refs = ["--branches", "--remotes", "--tags"];
    match unsaved_commits(dir, "HEAD", &head, &refs, reason) {
        Ok(work) => {
            let base = work.base.clone();
            review_files(dir, Some(repo), vec![work], &head, &base)
        }
        Err(blocker) => Review::blocked(blocker),
    }
}

// The commit that `name` names.
fn commit(dir: &Path, name: &str) -> Option<String> {
    let text = git(
        dir,
        &["rev-parse", "--verify", "-q", &format!("{name}^{{commit}}")],
    )?;
    Some(text.trim().to_owned())
}

// The commits up to `tip` that no ref of the kinds `refs` has, as work that
// a patch can hold. The error says why no patch can.
fn unsaved_commits(
    dir: &Path,
    name: &str,
    tip: &str,
    refs: &[&str],
    reason: &str,
) -> Result<Unsaved, String> {
    // The boundary holds the commits of `refs` where the others start. The
    // newest one gives the smallest patch.
    let mut args = vec!["rev-list", "--ignore-missing", "--boundary", tip, "--not"];
    args.extend(refs);
    let listed = git(dir, &args).ok_or("git can't list its commits")?;
    let mut args = vec!["rev-list", "--no-walk=sorted", "--max-count=1"];
    args.extend(listed.lines().filter_map(|line| line.strip_prefix('-')));
    let base = (args.len() > 3)
        .then(|| git(dir, &args))
        .flatten()
        .map(|base| base.trim().to_owned())
        .filter(|base| !base.is_empty())
        // Without a common commit a patch would be the whole project.
        .ok_or(reason)?;
    let tree = |commit: &str| git(dir, &["rev-parse", &format!("{commit}^{{tree}}")]);
    match (tree(tip), tree(&base)) {
        (Some(new), Some(old)) if new != old => Ok(Unsaved {
            dir: dir.to_path_buf(),
            name: Some(name.to_owned()),
            tip: tip.to_owned(),
            base,
            reason: reason.to_owned(),
        }),
        (Some(_), Some(_)) => Err(format!("{reason} and change no file")),
        _ => Err("git can't read its commit".to_owned()),
    }
}

/// What a delete of `folder` with the clone at `dir` in it would lose of the
/// clone. `kept` is another clone of the same repository, which stays.
pub fn review_clone(folder: &Path, dir: &Path, kept: Option<&Path>) -> Review {
    let gitdir = dir.join(".git");
    let worktrees = subdirs(&gitdir.join("worktrees")).len();
    if worktrees > 0 {
        return Review::blocked(format!("{worktrees} worktrees use it"));
    }
    if !subdirs(&gitdir.join("modules")).is_empty() {
        return Review::blocked("git keeps the commits of its submodules only here");
    }
    if let Some(reason) = unfinished(&gitdir) {
        return Review::blocked(reason);
    }
    if git(dir, &["rev-parse", "--verify", "-q", "HEAD^{commit}"]).is_none() {
        // A `git init` without a commit is a plain folder: git keeps
        // nothing of it.
        let empty = git(dir, &["for-each-ref", "--count=1"]).is_some_and(|refs| refs.is_empty());
        if empty && kept.is_none() {
            return Review::default();
        }
        return Review::blocked("git can't read its commit");
    }
    match git(dir, &["stash", "list"]) {
        Some(list) if list.trim().is_empty() => {}
        Some(list) => {
            return Review::blocked(match list.lines().count() {
                1 => "it holds 1 stash".to_owned(),
                count => format!("it holds {count} stashes"),
            });
        }
        None => return Review::blocked("git can't list its stashes"),
    }
    // The commits that no branch of the server had at the last fetch.
    let pushed = pushed(folder, dir);
    let pushed: Vec<&str> = pushed.iter().map(String::as_str).collect();
    let mut args = vec!["rev-list", "--ignore-missing", "--all", "HEAD", "--not"];
    args.extend(&pushed);
    let Some(unsaved) = git(dir, &args) else {
        return Review::blocked("git can't list its commits");
    };
    let unsaved: HashSet<&str> = unsaved.lines().collect();
    let Some(refs) = git(
        dir,
        &[
            "for-each-ref",
            "--format=%(objectname) %(*objectname) %(refname)",
        ],
    ) else {
        return Review::blocked("git can't list its branches");
    };
    let Some(head) = commit(dir, "HEAD") else {
        return Review::blocked("git can't read its commit");
    };
    let tips = refs
        .lines()
        .filter_map(|line| {
            let mut words = line.split(' ');
            let (object, peeled, name) = (words.next()?, words.next()?, words.next()?);
            // An annotated tag is an object of its own that names a commit.
            Some((if peeled.is_empty() { object } else { peeled }, name))
        })
        .filter(|(_, name)| !name.starts_with("refs/remotes/"))
        .chain(std::iter::once((head.as_str(), "HEAD")));
    let mut seen = HashSet::new();
    let lost: Vec<(&str, &str)> = tips
        .filter(|(commit, _)| {
            unsaved.contains(commit)
                && seen.insert(*commit)
                && !kept.is_some_and(|kept| on_a_ref(kept, commit, ALL_REFS))
        })
        .collect();
    if lost.len() > MOST_TIPS {
        return Review::blocked(format!(
            "{} branches and tags have commits that are not pushed",
            lost.len()
        ));
    }
    let mut work = Vec::new();
    for (tip, name) in lost {
        let name = name
            .trim_start_matches("refs/heads/")
            .trim_start_matches("refs/tags/");
        let reason = format!("{name} has commits that are not pushed");
        match unsaved_commits(dir, name, tip, &pushed, &reason) {
            Ok(commits) => work.push(commits),
            Err(blocker) => return Review::blocked(blocker),
        }
    }
    let base = work
        .iter()
        .find(|commits| commits.tip == head)
        .map_or(&head, |commits| &commits.base)
        .clone();
    review_files(dir, kept, work, &head, &base)
}

const ALL_REFS: &[&str] = &["refs/heads", "refs/remotes", "refs/tags"];

// The commits that stay on a server when `folder` goes with the clone at
// `dir`, as arguments for `git rev-list --ignore-missing`. A clone of a
// folder on this Mac has that folder for a server. Such a folder can go too,
// or it can have dropped a commit since the last fetch.
fn pushed(folder: &Path, dir: &Path) -> Vec<String> {
    // A chain of folders that are clones of each other ends here.
    const DEPTH: usize = 4;
    if local_sources(dir).is_empty() {
        return vec!["--remotes".to_owned()];
    }
    let folder = folder.canonicalize();
    let folder = folder.as_deref().unwrap_or(Path::new("/"));
    pushed_commits(folder, dir, DEPTH).into_iter().collect()
}

fn pushed_commits(folder: &Path, dir: &Path, depth: usize) -> HashSet<String> {
    if depth == 0 {
        return HashSet::new();
    }
    // The commits that each source keeps when `folder` goes.
    let sources: Vec<(String, PathBuf, Vec<String>)> = local_sources(dir)
        .into_iter()
        .map(|(name, source)| {
            let goes = source
                .canonicalize()
                .is_ok_and(|real| real.starts_with(folder));
            let kept = if goes {
                pushed_commits(folder, &source, depth - 1)
            } else {
                tips(&source, ALL_REFS)
            };
            let prefix = format!("refs/remotes/{name}/");
            (prefix, source, kept.into_iter().collect())
        })
        .collect();
    let refs = git(
        dir,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/remotes",
        ],
    )
    .unwrap_or_default();
    let mut pushed: HashSet<String> = refs
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(commit, name)| {
            sources
                .iter()
                .filter(|(prefix, ..)| name.starts_with(prefix.as_str()))
                .all(|(_, source, kept)| has_below(source, commit, kept))
        })
        .map(|(commit, _)| commit.to_owned())
        .collect();
    pushed.extend(sources.into_iter().flat_map(|(.., kept)| kept));
    pushed
}

// Whether the repository at `dir` has `wanted` as one of `tips` or below them.
fn has_below(dir: &Path, wanted: &str, tips: &[String]) -> bool {
    if tips.iter().any(|tip| tip == wanted) {
        return true;
    }
    if tips.is_empty() || commit(dir, wanted).is_none() {
        return false;
    }
    let mut args = vec![
        "rev-list",
        "--ignore-missing",
        "--max-count=1",
        wanted,
        "--not",
    ];
    args.extend(tips.iter().map(String::as_str));
    git(dir, &args).is_some_and(|above| above.trim().is_empty())
}

// The commits of the refs under `refs` in the repository at `dir`.
fn tips(dir: &Path, refs: &[&str]) -> HashSet<String> {
    let mut args = vec!["for-each-ref", "--format=%(objectname)"];
    args.extend(refs);
    git(dir, &args)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

// The remotes of `dir` that are folders on this Mac, by name.
fn local_sources(dir: &Path) -> Vec<(String, PathBuf)> {
    git(dir, &["config", "-z", "--get-regexp", r"^remote\..*\.url$"])
        .unwrap_or_default()
        .split('\0')
        .filter_map(|entry| {
            let (key, url) = entry.split_once('\n')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            let path = match url.split_once("://") {
                Some(("file", path)) => path,
                Some(_) => return None,
                // host:path is an address for ssh, unless a slash comes first.
                None if url.split('/').next()?.contains(':') => return None,
                None => url,
            };
            Some((name.to_owned(), dir.join(path)))
        })
        .collect()
}

// A clone with more branches and tags without a copy stays: nobody reads so
// many patches.
const MOST_TIPS: usize = 50;

/// The full name of the branch that is checked out at `dir`.
pub fn branch(dir: &Path) -> Option<String> {
    let text = git(dir, &["symbolic-ref", "-q", "--short", "HEAD"])?;
    Some(text.trim().to_owned())
}

/// How the branch at `dir` stands against the main branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// The main branch has every commit.
    Merged { main: String },
    /// The branch was pushed and the server deleted it since.
    Gone,
    /// The main branch lacks this many commits.
    Ahead { main: String, commits: usize },
    /// There is no main branch to compare with.
    Unknown,
}

pub fn progress(dir: &Path) -> Progress {
    let gone = branch(dir).is_some_and(|branch| {
        git(
            dir,
            &[
                "for-each-ref",
                "--format=%(upstream:track)",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_some_and(|track| track.trim() == "[gone]")
    });
    let main = git(
        dir,
        &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
    )
    .map(|text| text.trim().to_owned())
    .into_iter()
    .chain(["origin/main", "origin/master", "main", "master"].map(str::to_owned))
    .find(|main| {
        let commit = format!("{main}^{{commit}}");
        git(dir, &["rev-parse", "--verify", "-q", &commit]).is_some()
    });
    let Some(main) = main else {
        return if gone {
            Progress::Gone
        } else {
            Progress::Unknown
        };
    };
    let ahead = git(dir, &["rev-list", "--count", "HEAD", "--not", &main, "--"])
        .and_then(|count| count.trim().parse::<usize>().ok());
    match ahead {
        Some(0) => Progress::Merged { main },
        _ if gone => Progress::Gone,
        Some(commits) => Progress::Ahead { main, commits },
        None => Progress::Unknown,
    }
}

/// The server and path of the origin of `dir`, written one way for ssh and
/// https addresses: `github.com/owner/repo`.
pub fn origin(dir: &Path) -> Option<String> {
    normal_url(git(dir, &["config", "--get", "remote.origin.url"])?.trim())
}

fn normal_url(url: &str) -> Option<String> {
    let rest = match url.split_once("://") {
        Some(("file", _)) => return None,
        Some((_, rest)) => rest.to_owned(),
        // git@host:owner/repo
        None if url.contains(':') && !url.starts_with(['/', '.', '~']) => url.replacen(':', "/", 1),
        None => return None,
    };
    let rest = match rest.split_once('/') {
        Some((host, path)) => {
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("{host}/{path}")
        }
        None => return None,
    };
    let rest = rest.trim_end_matches('/');
    Some(
        rest.strip_suffix(".git")
            .unwrap_or(rest)
            .to_ascii_lowercase(),
    )
}

// A rebase, merge, pick, revert or bisect that waits for the person.
fn unfinished(gitdir: &Path) -> Option<String> {
    [
        ("rebase-merge", "a rebase"),
        ("rebase-apply", "a rebase"),
        ("MERGE_HEAD", "a merge"),
        ("CHERRY_PICK_HEAD", "a cherry-pick"),
        ("REVERT_HEAD", "a revert"),
        ("BISECT_LOG", "a bisect"),
    ]
    .iter()
    .find(|(file, _)| gitdir.join(file).exists())
    .map(|(_, what)| format!("{what} is not finished"))
}

// Whether a ref under one of `refs` in the repository at `dir` contains
// `commit`. False when the repository does not have the commit.
fn on_a_ref(dir: &Path, commit: &str, refs: &[&str]) -> bool {
    let mut args = vec!["for-each-ref", "--count=1", "--contains", commit];
    args.extend(refs);
    git(dir, &args).is_some_and(|found| !found.trim().is_empty())
}

// Whether git left files of the commit out of the folder. A patch of such a
// checkout would delete them.
fn is_sparse(dir: &Path) -> bool {
    let index = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    if !index.is_some_and(|index| Path::new(index.trim_end_matches('\n')).exists()) {
        return true;
    }
    git(dir, &["ls-files", "-v", "-z"]).is_none_or(|listed| {
        listed
            .split('\0')
            .filter_map(|entry| entry.strip_prefix("S "))
            .any(|path| fs::symlink_metadata(dir.join(path)).is_err())
    })
}

/// What `git status` tells about the files of a checkout.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// The two letters of each changed or new file: its state in the index
    /// and in the folder.
    pub changed: Vec<String>,
    /// The ignored files.
    pub ignored: Vec<String>,
}

impl Status {
    pub const ARGS: &[&str] = &[
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=normal",
        "--ignored=traditional",
        "--ignore-submodules=none",
    ];

    /// Reads the output of git with `ARGS`.
    pub fn read(text: &str) -> Self {
        let mut status = Self::default();
        let mut entries = text.split('\0').filter(|entry| !entry.is_empty());
        while let Some(entry) = entries.next() {
            if let Some(path) = entry.strip_prefix("!! ") {
                status.ignored.push(path.to_owned());
                continue;
            }
            status.changed.push(entry.chars().take(2).collect());
            // A rename or a copy names the old path in an entry of its own.
            if entry.starts_with(['R', 'C']) {
                entries.next();
            }
        }
        status
    }

    // A merge or a stash left two versions of a file.
    fn conflict(&self) -> bool {
        self.changed
            .iter()
            .any(|letters| letters.contains('U') || letters == "AA" || letters == "DD")
    }
}

// The files of `dir` that no commit has: changed and new ones join the
// `unsaved` work, ignored ones are listed unless a build makes them again or
// `other` has the same file. A patch of the files starts at `base`.
fn review_files(
    dir: &Path,
    other: Option<&Path>,
    mut unsaved: Vec<Unsaved>,
    head: &str,
    base: &str,
) -> Review {
    let Some(status) = git(dir, Status::ARGS) else {
        return Review::blocked("git status failed");
    };
    let status = Status::read(&status);
    if !status.changed.is_empty() {
        let reason = match status.changed.len() {
            1 => "1 file is not committed".to_owned(),
            count => format!("{count} files are not committed"),
        };
        if status.conflict() {
            return Review::blocked("a file has a merge conflict");
        }
        if is_sparse(dir) {
            return Review::blocked(format!("{reason} and git left out some of its files"));
        }
        if let Some(obstacle) = patch::obstacle(dir) {
            return Review::blocked(format!("{reason} and {obstacle}"));
        }
        unsaved.push(Unsaved {
            dir: dir.to_path_buf(),
            name: None,
            tip: head.to_owned(),
            base: base.to_owned(),
            reason,
        });
    }
    let Some(hidden) = hidden_files(dir) else {
        return Review::blocked("git can't list its files");
    };
    let mut only_here = status.ignored;
    only_here.extend(hidden);
    only_here.retain(|path| !comes_back(dir, path) && !same_file(dir, other, path));
    Review {
        blocker: None,
        unsaved,
        only_here,
    }
}

// Files that `git update-index` marked as unchanged or left out of the
// checkout: `git status` says nothing about a change of them.
fn hidden_files(dir: &Path) -> Option<Vec<String>> {
    let listed = git(dir, &["ls-files", "-v", "-z"])?;
    Some(
        listed
            .split('\0')
            .filter_map(|entry| entry.split_once(' '))
            .filter(|(tag, _)| *tag == "S" || tag.starts_with(|c: char| c.is_ascii_lowercase()))
            .filter(|(_, path)| fs::symlink_metadata(dir.join(path)).is_ok())
            .map(|(_, path)| path.to_owned())
            .collect(),
    )
}

const JUNK: &[&str] = &[
    ".DS_Store",
    "__pycache__",
    ".gradle",
    ".kotlin",
    ".pytest_cache",
    ".ruff_cache",
    ".mypy_cache",
];

// Whether a build or a tool writes the ignored entry `path` again.
fn comes_back(dir: &Path, path: &str) -> bool {
    let full = dir.join(path.trim_end_matches('/'));
    let entry = name(&full);
    JUNK.contains(&entry.as_str())
        || entry.ends_with(".log")
        || entry.ends_with(".pyc")
        || full
            .parent()
            .is_some_and(|parent| build_kind(parent, &entry).is_some())
}

// Whether `other` has the file `path` of `dir` with the same contents.
fn same_file(dir: &Path, other: Option<&Path>, path: &str) -> bool {
    const COMPARED: u64 = 4_000_000;
    let Some(other) = other else {
        return false;
    };
    let (here, there) = (dir.join(path), other.join(path));
    let size = |file: &Path| {
        fs::symlink_metadata(file)
            .ok()
            .filter(|meta| meta.is_file())
            .map(|meta| meta.len())
    };
    let (Some(a), Some(b)) = (size(&here), size(&there)) else {
        return false;
    };
    a == b
        && a <= COMPARED
        && matches!((fs::read(&here), fs::read(&there)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A repository with an origin and one pushed commit, in a scratch
    /// folder that the guard of a delete allows.
    pub struct Fixture {
        pub root: PathBuf,
        pub repo: PathBuf,
    }

    impl Fixture {
        pub fn new(label: &str) -> Self {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(format!("cransweep-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let repo = root.join("code/app");
            fs::create_dir_all(&repo).unwrap();
            let origin = root.join("origin.git");
            run(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
            run(&repo, &["init", "-q", "-b", "main"]);
            fs::write(repo.join("Cargo.toml"), b"[package]\n").unwrap();
            fs::write(repo.join(".gitignore"), b"target\n*.key\nlocal.txt\n").unwrap();
            commit(&repo, "first");
            run(
                &repo,
                &["remote", "add", "origin", origin.to_str().unwrap()],
            );
            run(&repo, &["push", "-q", "-u", "origin", "main"]);
            Self { root, repo }
        }

        pub fn worktree(&self, label: &str) -> PathBuf {
            let dir = self.root.join("code").join(label);
            run(
                &self.repo,
                &["worktree", "add", "-q", "-b", label, dir.to_str().unwrap()],
            );
            dir
        }

        fn review(&self, dir: &Path) -> Review {
            match kind(dir) {
                Some(Kind::Worktree { gitdir, repo }) => {
                    assert_eq!(repo, self.repo);
                    review_worktree(dir, &gitdir, &repo)
                }
                other => panic!("{} is {other:?}", dir.display()),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    pub fn run(dir: &Path, args: &[&str]) {
        let result = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "core.fsmonitor=false"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "git {args:?}: {result:?}");
    }

    /// The work of `review`, which a patch can hold.
    fn savable(review: &Review) -> String {
        assert_eq!(review.blocker, None);
        review.reasons()
    }

    pub fn commit(dir: &Path, message: &str) {
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    }

    #[test]
    fn a_clean_worktree_loses_nothing() {
        let fixture = Fixture::new("clean");
        let dir = fixture.worktree("done");
        fs::create_dir_all(dir.join("target/debug")).unwrap();
        fs::write(dir.join("target/debug/app"), b"binary").unwrap();
        assert_eq!(fixture.review(&dir), Review::default());
        assert!(matches!(progress(&dir), Progress::Merged { .. }));
        commit(&dir, "second");
        assert_eq!(fixture.review(&dir), Review::default());
        assert_eq!(
            progress(&dir),
            Progress::Ahead {
                main: "origin/main".into(),
                commits: 1
            }
        );
    }

    #[test]
    fn work_that_is_only_here_is_named() {
        let fixture = Fixture::new("dirty");
        let dir = fixture.worktree("dirty");
        fs::write(dir.join("new.rs"), b"new").unwrap();
        assert_eq!(savable(&fixture.review(&dir)), "1 file is not committed");
        commit(&dir, "saved");
        assert_eq!(fixture.review(&dir).blocker, None);
        run(&dir, &["checkout", "-q", "--detach"]);
        assert_eq!(fixture.review(&dir).blocker, None);
        commit(&dir, "on no branch");
        // A patch of no change would lose the commit without a word.
        assert_eq!(
            fixture.review(&dir).blocker.as_deref(),
            Some("its commits are on no branch and change no file")
        );
        fs::write(dir.join("more.rs"), b"more").unwrap();
        commit(&dir, "on no branch");
        assert_eq!(
            savable(&fixture.review(&dir)),
            "its commits are on no branch"
        );
    }

    #[test]
    fn files_that_no_patch_can_hold_block() {
        let fixture = Fixture::new("obstacle");
        let dir = fixture.worktree("obstacle");
        let blocker = || fixture.review(&dir).blocker.unwrap_or_default();
        let data = fs::File::create(dir.join("data.bin")).unwrap();
        data.set_len(60_000_000).unwrap();
        assert!(blocker().contains("too large for a patch"), "{}", blocker());
        fs::remove_file(dir.join("data.bin")).unwrap();
        fs::write(dir.join(".gitattributes"), b"*.psd filter=lfs\n").unwrap();
        assert_eq!(blocker(), "");
        fs::write(dir.join("art.psd"), b"art").unwrap();
        assert!(blocker().contains("a git filter"), "{}", blocker());
        fs::remove_file(dir.join("art.psd")).unwrap();
        fs::remove_file(dir.join(".gitattributes")).unwrap();
        // A sparse checkout lacks files, and a patch would delete them.
        run(&dir, &["update-index", "--skip-worktree", "Cargo.toml"]);
        fs::remove_file(dir.join("Cargo.toml")).unwrap();
        assert_eq!(blocker(), "");
        fs::write(dir.join("new.rs"), b"new").unwrap();
        assert!(blocker().contains("left out"), "{}", blocker());
        fs::remove_file(dir.join("new.rs")).unwrap();
        run(&dir, &["update-index", "--no-skip-worktree", "Cargo.toml"]);
        // A stash that does not apply leaves two versions and no mark of a
        // merge.
        fs::write(dir.join("Cargo.toml"), b"[package]\n# a\n").unwrap();
        run(&dir, &["stash", "-q"]);
        fs::write(dir.join("Cargo.toml"), b"[package]\n# b\n").unwrap();
        commit(&dir, "b");
        assert_eq!(fixture.review(&dir), Review::default());
        let _ = git(&dir, &["stash", "pop", "-q"]);
        assert_eq!(blocker(), "a file has a merge conflict");
    }

    #[test]
    fn locked_and_orphan_worktrees_block() {
        let fixture = Fixture::new("locked-tree");
        let dir = fixture.worktree("held");
        run(&fixture.repo, &["worktree", "lock", dir.to_str().unwrap()]);
        assert!(fixture.review(&dir).blocker.unwrap().contains("lock"));
        fs::remove_dir_all(fixture.repo.join(".git/worktrees/held")).unwrap();
        assert!(fixture.review(&dir).blocker.unwrap().contains("is gone"));
    }

    #[test]
    fn ignored_files_without_a_copy_are_named() {
        let fixture = Fixture::new("ignored");
        let dir = fixture.worktree("ignored");
        fs::write(dir.join("release.key"), b"secret").unwrap();
        fs::write(dir.join("local.txt"), b"same").unwrap();
        fs::write(fixture.repo.join("local.txt"), b"same").unwrap();
        let review = fixture.review(&dir);
        assert_eq!(review.blocker, None);
        assert_eq!(review.only_here, vec!["release.key".to_owned()]);
        fs::write(dir.join("local.txt"), b"else").unwrap();
        assert_eq!(fixture.review(&dir).only_here.len(), 2);
    }

    #[test]
    fn a_review_does_not_write_the_index() {
        let fixture = Fixture::new("index");
        let dir = fixture.worktree("still");
        // The same contents with a new time: a plain git status would write
        // the new time into the index.
        fs::write(dir.join("Cargo.toml"), b"[package]\n").unwrap();
        let index = fixture.repo.join(".git/worktrees/still/index");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
        fs::File::open(&index).unwrap().set_modified(old).unwrap();
        assert_eq!(fixture.review(&dir), Review::default());
        let after = fs::metadata(&index).unwrap().modified().unwrap();
        assert_eq!(after, old);
    }

    #[test]
    fn a_clone_needs_every_branch_elsewhere() {
        let fixture = Fixture::new("clone");
        let copy = fixture.root.join("code/copy");
        let origin = fixture.root.join("origin.git");
        run(
            &fixture.root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                copy.to_str().unwrap(),
            ],
        );
        assert_eq!(review_clone(&copy, &copy, None), Review::default());
        run(&copy, &["checkout", "-q", "-b", "idea"]);
        fs::write(copy.join("idea.rs"), b"idea").unwrap();
        commit(&copy, "idea");
        run(&copy, &["checkout", "-q", "main"]);
        assert_eq!(
            savable(&review_clone(&copy, &copy, Some(&fixture.repo))),
            "idea has commits that are not pushed"
        );
        run(
            &fixture.repo,
            &["fetch", "-q", copy.to_str().unwrap(), "idea:idea"],
        );
        assert_eq!(
            review_clone(&copy, &copy, Some(&fixture.repo)),
            Review::default()
        );
        fs::write(copy.join("Cargo.toml"), b"[package]\n# x\n").unwrap();
        run(&copy, &["stash", "-q"]);
        assert_eq!(
            review_clone(&copy, &copy, Some(&fixture.repo))
                .blocker
                .as_deref(),
            Some("it holds 1 stash")
        );
        assert_eq!(
            savable(&review_clone(&fixture.repo, &fixture.repo, None)),
            "idea has commits that are not pushed"
        );
    }

    #[test]
    fn a_source_that_goes_too_is_no_server() {
        let fixture = Fixture::new("source");
        let task = fixture.root.join("code/task");
        let (source, copy) = (task.join("source"), task.join("copy"));
        fs::create_dir_all(&task).unwrap();
        let clone = |from: &Path, to: &Path| {
            let paths = [from.to_str().unwrap(), to.to_str().unwrap()];
            run(&fixture.root, &["clone", "-q", paths[0], paths[1]]);
        };
        clone(&fixture.root.join("origin.git"), &source);
        let server = super::commit(&source, "HEAD").unwrap();
        clone(&source, &copy);
        // The server of the source has all commits of both.
        assert_eq!(review_now(&task, None), Review::default());
        fs::write(source.join("x.rs"), b"x").unwrap();
        commit(&source, "x");
        run(&copy, &["pull", "-q"]);
        // The source drops the commit. Only the copy has it now.
        run(&source, &["reset", "-q", "--hard", "HEAD~1"]);
        fs::write(copy.join("y.rs"), b"y").unwrap();
        for folder in [&task, &copy] {
            let review = review_now(folder, None);
            assert!(savable(&review).contains("main has commits that are not pushed"));
            assert_eq!(review.unsaved.len(), 2);
            for work in &review.unsaved {
                assert_eq!(work.base, server, "{}", work.reason);
            }
        }
        // A source that stays and has the commit is a server.
        run(&source, &["merge", "-q", "--ff-only", "HEAD@{1}"]);
        let review = review_now(&copy, None);
        assert_eq!(savable(&review), "1 file is not committed");
        assert_ne!(review.unsaved[0].base, server);
        // One that is gone is none.
        fs::rename(&source, task.join("away")).unwrap();
        let blocker = review_now(&copy, None).blocker.unwrap();
        assert_eq!(blocker, "main has commits that are not pushed");
    }

    #[test]
    fn remotes_on_this_mac_are_known() {
        let fixture = Fixture::new("remotes");
        let repo = &fixture.repo;
        for (name, url) in [
            ("a", "https://example.com/a.git"),
            ("b", "git@example.com:b.git"),
            ("c", "file:///srv/c"),
            ("d", "../d"),
            ("e", "/srv/x:y"),
        ] {
            run(repo, &["remote", "add", name, url]);
        }
        let mut found = local_sources(repo);
        found.retain(|(name, _)| name != "origin");
        assert_eq!(
            found,
            [
                ("c".to_owned(), PathBuf::from("/srv/c")),
                ("d".to_owned(), repo.join("../d")),
                ("e".to_owned(), PathBuf::from("/srv/x:y")),
            ]
        );
    }

    #[test]
    fn a_task_folder_names_the_checkout_with_work() {
        let fixture = Fixture::new("task");
        let task = fixture.root.join("code/task");
        fs::create_dir_all(&task).unwrap();
        let dir = task.join("app");
        run(
            &fixture.repo,
            &["worktree", "add", "-q", "-b", "t", dir.to_str().unwrap()],
        );
        assert_eq!(review_now(&task, None), Review::default());
        fs::write(dir.join("new.rs"), b"new").unwrap();
        assert_eq!(
            savable(&review_now(&task, None)),
            "app: 1 file is not committed"
        );
    }

    #[test]
    fn a_task_folder_finds_deep_and_nested_checkouts() {
        let fixture = Fixture::new("deep");
        let task = fixture.root.join("code/task");
        let deep = task.join("a/b/c/d/e");
        fs::create_dir_all(deep.parent().unwrap()).unwrap();
        run(
            &fixture.repo,
            &["worktree", "add", "-q", "-b", "e", deep.to_str().unwrap()],
        );
        // Git ignores this folder of the first worktree, and the second
        // worktree is in it.
        let nested = deep.join("local.txt/nested");
        run(
            &fixture.repo,
            &["worktree", "add", "-q", "-b", "n", nested.to_str().unwrap()],
        );
        assert_eq!(savable(&review_now(&task, None)), "");
        fs::write(nested.join("new.rs"), b"new").unwrap();
        assert_eq!(
            savable(&review_now(&task, None)),
            "a/b/c/d/e/local.txt/nested: 1 file is not committed"
        );
    }

    #[test]
    fn a_repository_without_commits_does_not_hold_a_task_folder() {
        let fixture = Fixture::new("empty-repo");
        let task = fixture.root.join("code/task");
        let empty = task.join("repo");
        fs::create_dir_all(&empty).unwrap();
        run(&empty, &["init", "-q", "-b", "main"]);
        assert_eq!(review_now(&task, None), Review::default());
        fs::create_dir_all(task.join("rest/.git/objects")).unwrap();
        assert_eq!(kind(&task.join("rest")), None);
        assert_eq!(review_now(&task, None), Review::default());
        commit(&empty, "first");
        assert_eq!(
            review_now(&task, None).blocker.as_deref(),
            Some("repo: main has commits that are not pushed")
        );
    }

    #[test]
    fn a_checkout_in_build_output_counts() {
        let fixture = Fixture::new("in-target");
        let outer = fixture.worktree("outer");
        let inner = outer.join("target/inner");
        run(
            &fixture.repo,
            &["worktree", "add", "-q", "-b", "i", inner.to_str().unwrap()],
        );
        assert_eq!(review_now(&outer, None), Review::default());
        fs::write(inner.join("new.rs"), b"new").unwrap();
        for folder in [outer.clone(), outer.join("target")] {
            let work = savable(&review_now(&folder, None));
            assert!(work.ends_with("inner: 1 file is not committed"), "{work}");
        }
    }

    #[test]
    fn a_bare_repository_blocks() {
        let fixture = Fixture::new("bare");
        let task = fixture.root.join("code/task");
        fs::create_dir_all(&task).unwrap();
        run(&task, &["init", "-q", "--bare", "store.git"]);
        assert_eq!(review_now(&task, None), Review::default());
        let origin = fixture.root.join("origin.git");
        run(
            &task,
            &[
                "clone",
                "-q",
                "--bare",
                origin.to_str().unwrap(),
                "copy.git",
            ],
        );
        let blocker = review_now(&task, None).blocker.unwrap();
        assert!(blocker.starts_with("copy.git: a bare"), "{blocker}");
    }

    #[test]
    fn a_commit_that_only_a_tag_holds_is_work() {
        let fixture = Fixture::new("tagged");
        run(&fixture.repo, &["checkout", "-q", "--detach"]);
        fs::write(fixture.repo.join("tagged.rs"), b"tagged").unwrap();
        commit(&fixture.repo, "tagged");
        run(&fixture.repo, &["tag", "-a", "-m", "x", "keep"]);
        run(&fixture.repo, &["checkout", "-q", "main"]);
        assert_eq!(
            savable(&review_clone(&fixture.repo, &fixture.repo, None)),
            "keep has commits that are not pushed"
        );
        run(
            &fixture.repo,
            &["push", "-q", "origin", "keep^{}:refs/heads/kept"],
        );
        run(&fixture.repo, &["fetch", "-q", "origin"]);
        assert_eq!(
            review_clone(&fixture.repo, &fixture.repo, None),
            Review::default()
        );
    }

    #[test]
    fn addresses_of_one_repository_are_equal() {
        let expected = Some("github.com/owner/repo".to_owned());
        for url in [
            "https://github.com/Owner/Repo.git",
            "https://user:token@github.com/owner/repo",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo.git/",
        ] {
            assert_eq!(normal_url(url), expected, "{url}");
        }
        assert_eq!(normal_url("/srv/git/repo.git"), None);
        assert_eq!(normal_url("file:///srv/git/repo.git"), None);
    }
}
