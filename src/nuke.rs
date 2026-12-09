//! Deletes items.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::fsutil;
use crate::model::{Action, Item};

/// What a delete did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    /// The sizes of the items that were deleted.
    pub freed: u64,
    pub deleted: usize,
    pub errors: Vec<String>,
}

/// Deletes `items` one after another. An item that fails leaves an error
/// and the next item still runs.
pub fn nuke(items: &[Item]) -> Outcome {
    let mut outcome = Outcome::default();
    for item in items {
        match run(&item.action) {
            Ok(()) => {
                outcome.freed += item.bytes;
                outcome.deleted += 1;
            }
            Err(error) => outcome.errors.push(format!("{}: {error}", item.label)),
        }
    }
    outcome
}

fn run(action: &Action) -> Result<(), String> {
    match action {
        Action::Remove(paths) => {
            for path in paths {
                remove(path)?;
            }
            Ok(())
        }
        Action::RemoveWorktree { path, repos } => {
            remove(path)?;
            for repo in repos {
                let repo = repo.to_string_lossy();
                if fsutil::output("git", &["-C", &repo, "worktree", "prune"]).is_none() {
                    log::warn!("cransweep: git worktree prune failed in {repo}");
                }
            }
            Ok(())
        }
        Action::Run(command) => {
            let (program, args) = command.split_first().ok_or("empty command")?;
            let result = Command::new(program)
                .args(args)
                .output()
                .map_err(|error| format!("{program} did not start: {error}"))?;
            if result.status.success() {
                Ok(())
            } else {
                let stderr = String::from_utf8_lossy(&result.stderr);
                Err(format!(
                    "{} failed: {}",
                    command.join(" "),
                    stderr.lines().last().unwrap_or("no message")
                ))
            }
        }
    }
}

// Deletes `path` with everything under it, after the guard below.
fn remove(path: &Path) -> Result<(), String> {
    guard(path)?;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let result = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|error| format!("{}: {error}", fsutil::tilde(path)))
}

/// Refuses a path that is not deep inside the home folder or the per-user
/// temporary folders, so a wrong rule can't delete a whole folder tree:
/// three levels below home, two inside a hidden folder of home, four below
/// /private/var/folders.
pub fn guard(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    if path.components().any(|part| part.as_os_str() == "..") {
        return Err(format!("{} has a parent step", path.display()));
    }
    let home = fsutil::home();
    let depth = |base: &Path| {
        path.strip_prefix(base)
            .map(|rest| rest.components().count())
    };
    let allowed = match depth(&home) {
        // Two levels down only inside a hidden tool folder such as ~/.npm;
        // ~/Library/Caches or ~/develop/projects never go whole.
        Ok(2) => path
            .strip_prefix(&home)
            .ok()
            .and_then(|rest| rest.components().next())
            .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('.')),
        Ok(below_home) => below_home >= 3,
        Err(_) => {
            let temp = Path::new("/private/var/folders");
            let temp_alias = Path::new("/var/folders");
            matches!(depth(temp), Ok(below) if below >= 4)
                || matches!(depth(temp_alias), Ok(below) if below >= 4)
        }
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(guard(&home.join(".npm/_cacache")).is_ok());
        assert!(guard(&home.join("develop/../develop/x")).is_err());
        assert!(
            guard(Path::new(
                "/private/var/folders/lk/abc/X/com.google.Chrome.code_sign_clone/c1"
            ))
            .is_ok()
        );
        assert!(guard(Path::new("/private/var/folders/lk/abc")).is_err());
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
    fn remove_deletes_folders_and_files() {
        let dir = scratch("remove");
        let folder = dir.join("target/debug");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("app"), b"binary").unwrap();
        let file = dir.join("cache.bin");
        fs::write(&file, b"cache").unwrap();
        let outcome = nuke(&[item(Action::Remove(vec![dir.join("target"), file.clone()]))]);
        assert_eq!(outcome.deleted, 1, "{:?}", outcome.errors);
        assert!(!dir.join("target").exists());
        assert!(!file.exists());
        assert!(dir.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_worktree_prunes_the_repository() {
        let dir = scratch("worktree");
        let repo = dir.join("repo");
        let tree = dir.join("tree");
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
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
        assert_eq!(git(&["worktree", "list"]).lines().count(), 2);
        let outcome = nuke(&[item(Action::RemoveWorktree {
            path: tree.clone(),
            repos: vec![repo.clone()],
        })]);
        assert_eq!(outcome.deleted, 1, "{:?}", outcome.errors);
        assert!(!tree.exists());
        assert_eq!(git(&["worktree", "list"]).lines().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_command_is_an_error() {
        let outcome = nuke(&[item(Action::Run(vec!["false".into()]))]);
        assert_eq!(outcome.deleted, 0);
        assert_eq!(outcome.errors.len(), 1);
    }
}
