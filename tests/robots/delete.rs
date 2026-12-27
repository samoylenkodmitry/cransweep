//! Presses Delete on three cards in a row and checks that the deletes run and
//! that the cards stay in place when the confirmation closes.
//! The window runs in a scratch home folder with made-up build folders, Codex
//! worktrees and git worktrees, and with only the rules that look there, so
//! the robot can't reach the data of the person. A worktree with a file that
//! is not committed and one that is not merged must still be there. Then the
//! robot ticks them and presses Delete once more. The file must be in a patch
//! in the scratch home folder.
//!
//! cargo test --test delete_robot --features robot
//! The pictures go to $CRANSWEEP_CAPTURES, or target/captures.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use cranpose::{AppLauncher, Robot};

const LIMIT: Duration = Duration::from_secs(120);
// Enough small files that the first delete still runs while the robot
// asks for the second one.
const SMALL_FILES: usize = if cfg!(target_os = "macos") {
    40_000
} else {
    200_000
};
// Projects whose rows make the list taller than the window.
const MORE_PROJECTS: usize = 10;

struct Fixture {
    home: PathBuf,
    builds: Vec<PathBuf>,
    worktrees: Vec<PathBuf>,
    kept: Vec<PathBuf>,
}

// The start of the line under the title after a scan.
fn scanned() -> String {
    let computer = cransweep::system::COMPUTER;
    format!("The trash that comes back on this {computer}. Last scan")
}

fn git(dir: &Path, args: &[&str]) {
    let result = Command::new("git")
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

fn captures() -> PathBuf {
    std::env::var_os("CRANSWEEP_CAPTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/captures"))
}

fn save(robot: &Robot, name: &str) -> Result<(), String> {
    let shot = robot.screenshot()?;
    let dir = captures();
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let file = dir.join(format!("delete-{name}.png"));
    image::save_buffer(
        &file,
        &shot.pixels,
        shot.width,
        shot.height,
        image::ColorType::Rgba8,
    )
    .map_err(|error| error.to_string())?;
    println!("saved {}", file.display());
    Ok(())
}

// Sets the change time of everything under `root` an hour back, so no
// rule counts it as in use.
fn backdate(root: &Path, when: SystemTime) {
    let mut stack = vec![root.to_path_buf()];
    let mut dirs = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                stack.push(path);
            } else {
                fs::File::open(&path).unwrap().set_modified(when).unwrap();
            }
        }
        dirs.push(dir);
    }
    for dir in dirs.iter().rev() {
        fs::File::open(dir).unwrap().set_modified(when).unwrap();
    }
}

fn make_fixture() -> Fixture {
    let home = std::env::temp_dir().join(format!("cransweep-delete-robot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let projects = home.join("develop");
    let big = projects.join("big");
    let small = projects.join("small");
    for project in [&big, &small] {
        fs::create_dir_all(project.join("target/debug")).unwrap();
        fs::write(project.join("Cargo.toml"), b"[package]\nname = \"x\"\n").unwrap();
        // A build folder of a project outside git has no tick.
        fs::write(project.join(".gitignore"), b"target\n").unwrap();
        git(project, &["init", "-q"]);
    }
    for file in 0..SMALL_FILES {
        let dir = big.join(format!("target/debug/deps/{}", file / 200));
        if file % 200 == 0 {
            fs::create_dir_all(&dir).unwrap();
        }
        fs::write(dir.join(format!("unit-{file}.o")), b"object").unwrap();
    }
    fs::write(small.join("target/debug/app"), vec![1u8; 12_000_000]).unwrap();
    let mut builds = vec![big.join("target"), small.join("target")];
    for number in 0..MORE_PROJECTS {
        let project = projects.join(format!("more-{number}"));
        fs::create_dir_all(project.join("target/debug")).unwrap();
        fs::write(project.join("Cargo.toml"), b"[package]\nname = \"x\"\n").unwrap();
        fs::write(project.join(".gitignore"), b"target\n").unwrap();
        fs::write(project.join("target/debug/app"), vec![1u8; 10_100_000]).unwrap();
        git(&project, &["init", "-q"]);
        builds.push(project.join("target"));
    }
    let worktree = home.join(".codex/worktrees/old-task");
    fs::create_dir_all(worktree.join("src")).unwrap();
    fs::write(worktree.join("src/main.rs"), b"fn main() {}").unwrap();
    let code = projects.join("code");
    let repo = code.join("app");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), b"a").unwrap();
    fs::write(repo.join("Cargo.toml"), b"[package]\nname = \"x\"\n").unwrap();
    fs::write(repo.join(".gitignore"), b"target\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "a"]);
    let trees = ["merged", "dirty", "ahead"].map(|branch| {
        let tree = code.join(branch);
        let path = tree.to_str().unwrap().to_owned();
        git(&repo, &["worktree", "add", "-q", "-b", branch, &path]);
        tree
    });
    let [merged, dirty, ahead] = trees;
    fs::write(dirty.join("new.rs"), b"not committed").unwrap();
    // The delete of this build folder must not make its worktree look new.
    fs::create_dir_all(merged.join("target/debug")).unwrap();
    fs::write(merged.join("target/debug/app"), vec![1u8; 12_000_000]).unwrap();
    builds.push(merged.join("target"));
    git(&ahead, &["commit", "-q", "--allow-empty", "-m", "more"]);
    let hours_ago = SystemTime::now() - Duration::from_secs(9 * 3_600);
    backdate(&home, hours_ago);
    // Obstacles that stopped the old delete: a read-only folder and a
    // locked file. They are set last, so the backdating can still open them.
    let read_only = big.join("target/debug/deps/0");
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
    // Only root can lock a file on Linux.
    if cfg!(target_os = "macos") {
        let locked = small.join("target/debug/app");
        let status = Command::new("chflags").arg("uchg").arg(&locked).status();
        assert!(status.unwrap().success(), "chflags uchg failed");
    }
    Fixture {
        home,
        builds,
        worktrees: vec![worktree, merged],
        kept: vec![repo, dirty.join("new.rs"), ahead],
    }
}

fn center((x, y, width, height): (f32, f32, f32, f32)) -> (f32, f32) {
    (x + width / 2.0, y + height / 2.0)
}

fn card_top(robot: &Robot, title: &str) -> Result<f32, String> {
    let (_, y, _, _) = robot
        .find_text_bounds_exact(title)?
        .ok_or_else(|| format!("no card titled {title}"))?;
    Ok(y)
}

// Scrolls the card titled `title` to the upper part of the window, clicks the
// Nuke button in its header row, then the button `answer` of the confirmation.
// A Nuke button of another card is never clicked. Returns how far the card
// moved while the confirmation was open and closed.
fn nuke_card(robot: &Robot, title: &str, answer: &str) -> Result<f32, String> {
    robot.mouse_move(540.0, 400.0)?;
    robot.mouse_scroll(0.0, 220.0 - card_top(robot, title)?)?;
    robot.pump_frames(6)?;
    let top = card_top(robot, title)?;
    let (x, y, width, height, label) = robot
        .find_text_by_prefix("Nuke ")?
        .ok_or_else(|| format!("no Nuke button for {title}"))?;
    if (y - top).abs() > 60.0 {
        return Err(format!(
            "the first Nuke button ({label}) is not in the row of {title}"
        ));
    }
    println!("{title}: {label}, {answer}");
    robot.click(x + width / 2.0, y + height / 2.0)?;
    robot.pump_frames(6)?;
    let button = robot
        .find_text_bounds_exact(answer)?
        .ok_or_else(|| format!("the confirmation has no {answer}"))?;
    let (x, y) = center(button);
    robot.click(x, y)?;
    // The cards are out of reach while the confirmation fades out.
    let end = Instant::now() + Duration::from_secs(5);
    while card_top(robot, title).is_err() && Instant::now() < end {
        robot.pump_frames(4)?;
    }
    robot.pump_frames(6)?;
    Ok(card_top(robot, title)? - top)
}

fn wait_for(
    robot: &Robot,
    what: &str,
    done: impl Fn() -> Result<bool, String>,
) -> Result<f32, String> {
    let started = Instant::now();
    loop {
        robot.pump_frames(1)?;
        if done()? {
            return Ok(started.elapsed().as_secs_f32());
        }
        if started.elapsed() > LIMIT {
            return Err(format!("{what} did not happen in time"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn check(robot: &Robot, fixture: &Fixture) -> Result<(), String> {
    robot.pump_frames(4)?;
    let took = wait_for(robot, "the scan", || {
        Ok(robot.find_text_by_prefix(&scanned())?.is_some())
    })?;
    println!("scan took {took:.1} s");
    robot.pump_frames(3)?;
    save(robot, "1-scanned")?;
    // The rows of the first card push the button at the top of the window out
    // of view: a jump to it moves the cards.
    let (x, y, width, height, label) = robot
        .find_text_by_prefix("Show ")?
        .ok_or("no card lists items")?;
    println!("opening: {label}");
    robot.click(x + width / 2.0, y + height / 2.0)?;
    robot.pump_frames(4)?;
    for answer in ["Cancel", "Delete"] {
        let moved = nuke_card(robot, "Build folders", answer)?;
        if moved.abs() > 0.5 {
            save(robot, "2-moved")?;
            return Err(format!("{answer} moved the cards by {moved} points"));
        }
    }
    let progress = robot
        .find_text_by_prefix("Deleting Build folders")?
        .is_some()
        || robot
            .find_text_by_prefix("Checking Build folders")?
            .is_some();
    nuke_card(robot, "Codex worktrees", "Delete")?;
    let waiting = robot.find_text_bounds_exact("Waiting")?.is_some();
    nuke_card(robot, "Old git worktrees", "Delete")?;
    save(robot, "2-running")?;
    println!(
        "while the first delete ran: second card waiting {waiting}, progress shown {progress}"
    );
    let builds = fixture.builds.clone();
    let worktrees = fixture.worktrees.clone();
    let took = wait_for(robot, "the deletes", || {
        let gone = builds.iter().chain(&worktrees).all(|path| !path.exists());
        Ok(gone
            && robot.find_text_bounds_exact("Waiting")?.is_none()
            && robot.find_text_by_prefix("Measuring")?.is_none()
            && robot.find_text_by_prefix("Deleting")?.is_none())
    });
    robot.pump_frames(4)?;
    save(robot, "3-done")?;
    let left: Vec<String> = fixture
        .builds
        .iter()
        .chain(&fixture.worktrees)
        .filter(|path| path.exists())
        .map(|path| path.display().to_string())
        .collect();
    if !left.is_empty() {
        return Err(format!("these were not deleted: {left:?}"));
    }
    println!("the deletes ended after {:.1} s", took?);
    let lost: Vec<String> = fixture
        .kept
        .iter()
        .filter(|path| !path.exists())
        .map(|path| path.display().to_string())
        .collect();
    if !lost.is_empty() {
        return Err(format!("these had to stay: {lost:?}"));
    }
    if robot
        .find_text_by_prefix("Old git worktrees: deleted 1 of 1")?
        .is_none()
    {
        return Err("the status does not show the result of the last delete".into());
    }
    if robot
        .find_text_by_prefix("The last delete removed")?
        .is_none()
    {
        return Err("no card shows the result of its delete".into());
    }
    if !waiting || !progress {
        return Err(format!(
            "the window did not show the queue and the progress: waiting {waiting}, progress {progress}"
        ));
    }
    delete_with_a_patch(robot, fixture)
}

// Ticks the two worktrees that stayed and deletes them. One holds a file
// that is not committed.
fn delete_with_a_patch(robot: &Robot, fixture: &Fixture) -> Result<(), String> {
    let title = "Old git worktrees";
    robot.mouse_move(540.0, 400.0)?;
    robot.mouse_scroll(0.0, 220.0 - card_top(robot, title)?)?;
    robot.pump_frames(6)?;
    for text in ["Show 2 items", "Tick all"] {
        let button = robot
            .find_text_bounds_exact(text)?
            .ok_or_else(|| format!("{title} has no {text}"))?;
        let (x, y) = center(button);
        robot.click(x, y)?;
        robot.pump_frames(6)?;
    }
    for text in ["Only here: 1 file is not committed.", "Branch dirty stays"] {
        if robot.find_text_bounds(text)?.is_none() {
            save(robot, "4-ticked")?;
            return Err(format!("no row says: {text}"));
        }
    }
    save(robot, "4-ticked")?;
    let dirty = fixture.kept[1].clone();
    nuke_card(robot, title, "Delete")?;
    wait_for(robot, "the delete with a patch", || {
        Ok(!dirty.exists()
            && robot
                .find_text_by_prefix("Old git worktrees: deleted 2 of 2")?
                .is_some())
    })?;
    robot.pump_frames(4)?;
    save(robot, "5-saved")?;
    let patch = fixture.home.join("unmerged/app/dirty.patch");
    let text = fs::read_to_string(&patch).map_err(|error| format!("no patch: {error}"))?;
    if !text.contains("+not committed") || !text.contains("b/new.rs") {
        return Err(format!("the patch lacks the file: {text}"));
    }
    if robot.find_text_by_prefix("Saved: ")?.is_none() {
        return Err("the card does not name the patch".into());
    }
    println!("saved the work in {}", patch.display());
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let fixture = make_fixture();
    let history = std::env::temp_dir().join("cransweep-delete-robot-history.json");
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HOME", &fixture.home);
        std::env::set_var("CRANSWEEP_HISTORY", &history);
        std::env::set_var("CRANSWEEP_RULES", "builds,codex-worktrees,worktrees");
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let shared = Fixture {
        home: fixture.home.clone(),
        builds: fixture.builds.clone(),
        worktrees: fixture.worktrees.clone(),
        kept: fixture.kept.clone(),
    };
    AppLauncher::new()
        .with_title("Cransweep delete test")
        .with_application_id(cransweep::APPLICATION_ID)
        .with_size(cransweep::WINDOW.0, cransweep::WINDOW.1)
        .with_headless(true)
        .with_test_driver(move |robot| {
            let result = check(&robot, &shared);
            let _ = sender.send(result.and(robot.exit()));
        })
        .try_run(cransweep::App)?;
    let result = receiver.recv()?;
    if cfg!(target_os = "macos") {
        let _ = Command::new("chflags")
            .args(["-R", "nouchg"])
            .arg(&fixture.home)
            .status();
    }
    let _ = Command::new("chmod")
        .args(["-R", "u+rwx"])
        .arg(&fixture.home)
        .status();
    let _ = fs::remove_dir_all(&fixture.home);
    let _ = fs::remove_file(&history);
    result.map_err(anyhow::Error::msg)?;
    Ok(())
}
