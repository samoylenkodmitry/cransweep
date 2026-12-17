//! Presses Delete on two cards in a row and checks that both deletes run.
//! The window runs in a scratch home folder with made-up build folders and
//! Codex worktrees, and with only the two rules that look there, so the
//! robot can't reach the data of the person.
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
const SMALL_FILES: usize = 40_000;

struct Fixture {
    home: PathBuf,
    builds: Vec<PathBuf>,
    worktrees: Vec<PathBuf>,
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
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(when)
                    .unwrap();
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
    }
    for file in 0..SMALL_FILES {
        let dir = big.join(format!("target/debug/deps/{}", file / 200));
        if file % 200 == 0 {
            fs::create_dir_all(&dir).unwrap();
        }
        fs::write(dir.join(format!("unit-{file}.o")), b"object").unwrap();
    }
    fs::write(small.join("target/debug/app"), vec![1u8; 12_000_000]).unwrap();
    let worktree = home.join(".codex/worktrees/old-task");
    fs::create_dir_all(worktree.join("src")).unwrap();
    fs::write(worktree.join("src/main.rs"), b"fn main() {}").unwrap();
    let hour_ago = SystemTime::now() - Duration::from_secs(9 * 3_600);
    backdate(&home, hour_ago);
    // Obstacles that stopped the old delete: a read-only folder and a
    // locked file. They are set last, so the backdating can still open them.
    let read_only = big.join("target/debug/deps/0");
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();
    let locked = small.join("target/debug/app");
    let status = Command::new("chflags")
        .arg("uchg")
        .arg(&locked)
        .status()
        .unwrap();
    assert!(status.success(), "chflags uchg failed");
    Fixture {
        home,
        builds: vec![big.join("target"), small.join("target")],
        worktrees: vec![worktree],
    }
}

fn center((x, y, width, height): (f32, f32, f32, f32)) -> (f32, f32) {
    (x + width / 2.0, y + height / 2.0)
}

// Clicks the Nuke button in the header row of the card titled `title`,
// then Delete in the confirmation. A Nuke button of another card is never
// clicked.
fn nuke_card(robot: &Robot, title: &str) -> Result<(), String> {
    let (_, title_y, _, _) = robot
        .find_text_bounds_exact(title)?
        .ok_or_else(|| format!("no card titled {title}"))?;
    let (x, y, width, height, label) = robot
        .find_text_by_prefix("Nuke ")?
        .ok_or_else(|| format!("no Nuke button for {title}"))?;
    if (y - title_y).abs() > 60.0 {
        return Err(format!(
            "the first Nuke button ({label}) is not in the row of {title}"
        ));
    }
    println!("{title}: {label}");
    robot.click(x + width / 2.0, y + height / 2.0)?;
    robot.pump_frames(6)?;
    let delete = robot
        .find_text_bounds_exact("Delete")?
        .ok_or("the confirmation has no Delete")?;
    let (x, y) = center(delete);
    robot.click(x, y)?;
    robot.pump_frames(4)?;
    Ok(())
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
        Ok(robot
            .find_text_by_prefix("The trash that comes back on this Mac. Last scan")?
            .is_some())
    })?;
    println!("scan took {took:.1} s");
    robot.pump_frames(3)?;
    save(robot, "1-scanned")?;
    nuke_card(robot, "Build folders")?;
    nuke_card(robot, "Codex worktrees")?;
    save(robot, "2-running")?;
    let waiting = robot.find_text_bounds_exact("Waiting")?.is_some();
    let progress = robot
        .find_text_by_prefix("Deleting Build folders")?
        .is_some()
        || robot
            .find_text_by_prefix("Checking Build folders")?
            .is_some();
    println!(
        "while the first delete ran: second card waiting {waiting}, progress shown {progress}"
    );
    let builds = fixture.builds.clone();
    let worktrees = fixture.worktrees.clone();
    let took = wait_for(robot, "both deletes", || {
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
    println!("both deletes ended after {:.1} s", took?);
    if robot
        .find_text_by_prefix("Codex worktrees: deleted 1 of 1")?
        .is_none()
    {
        return Err("the status does not show the result of the second delete".into());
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
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let fixture = make_fixture();
    let history = std::env::temp_dir().join("cransweep-delete-robot-history.json");
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HOME", &fixture.home);
        std::env::set_var("CRANSWEEP_HISTORY", &history);
        std::env::set_var("CRANSWEEP_RULES", "builds,codex-worktrees");
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let shared = Fixture {
        home: fixture.home.clone(),
        builds: fixture.builds.clone(),
        worktrees: fixture.worktrees.clone(),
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
    let _ = Command::new("chflags")
        .args(["-R", "nouchg"])
        .arg(&fixture.home)
        .status();
    let _ = Command::new("chmod")
        .args(["-R", "u+rwx"])
        .arg(&fixture.home)
        .status();
    let _ = fs::remove_dir_all(&fixture.home);
    let _ = fs::remove_file(&history);
    result.map_err(anyhow::Error::msg)?;
    Ok(())
}
