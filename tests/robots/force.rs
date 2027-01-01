//! Forces the delete of a build folder in use. The window runs in a scratch
//! home folder with two made-up projects and with only the rule for build
//! folders. A shell script works in both build folders all the time, as a build
//! does. No row starts with a tick, and "Tick all" ticks none. Then the robot
//! ticks one folder and presses Delete. The old output of that folder must go,
//! the results beside it must stay, and so must the other folder.
//!
//! cargo test --test force_robot --features robot
//! The pictures go to $CRANSWEEP_CAPTURES, or target/captures.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cranpose::{AppLauncher, Robot};

const LIMIT: Duration = Duration::from_secs(60);

// The start of the line under the title after a scan.
fn scanned() -> String {
    let computer = cransweep::system::COMPUTER;
    format!("The trash that comes back on this {computer}. Last scan")
}

fn save(robot: &Robot, name: &str) -> Result<(), String> {
    let shot = robot.screenshot()?;
    let dir = std::env::var_os("CRANSWEEP_CAPTURES")
        .map_or_else(|| PathBuf::from("target/captures"), PathBuf::from);
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let file = dir.join(format!("force-{name}.png"));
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

fn place(robot: &Robot, text: &str) -> Result<(f32, f32), String> {
    let (x, y, width, height) = robot
        .find_text_bounds_exact(text)?
        .ok_or_else(|| format!("the window has no {text}"))?;
    Ok((x + width / 2.0, y + height / 2.0))
}

fn click(robot: &Robot, text: &str) -> Result<(), String> {
    let (x, y) = place(robot, text)?;
    robot.click(x, y)?;
    robot.pump_frames(10)
}

fn wait_for(robot: &Robot, text: &str) -> Result<(), String> {
    let started = Instant::now();
    while robot.find_text_by_prefix(text)?.is_none() {
        if started.elapsed() > LIMIT {
            save(robot, "stuck")?;
            return Err(format!("no text starts with: {text}"));
        }
        robot.pump_frames(1)?;
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn target(home: &Path, project: &str) -> PathBuf {
    home.join("code").join(project).join("target")
}

// A project in git with a build folder as Cargo leaves it, and with the
// results of a test run in it.
fn add_project(home: &Path, name: &str, size: usize) -> std::io::Result<()> {
    let target = target(home, name);
    let project = home.join("code").join(name);
    for folder in ["debug/deps", "verified"] {
        fs::create_dir_all(target.join(folder))?;
    }
    fs::write(project.join("Cargo.toml"), b"[package]\nname = \"x\"\n")?;
    fs::write(project.join(".gitignore"), b"target\n")?;
    fs::write(target.join("debug/.cargo-lock"), b"")?;
    fs::write(target.join("debug/deps/old.o"), vec![1u8; size])?;
    fs::write(target.join("verified/result"), vec![1u8; 11_000_000])?;
    let status = Command::new("git")
        .args(["init", "-q"])
        .arg(&project)
        .status()?;
    assert!(status.success(), "git init failed");
    Ok(())
}

// A program that makes files in both build folders until it is stopped.
fn start_work(home: &Path) -> std::io::Result<Child> {
    let script = "while :; do for dir in \"$@\"; do mkdir -p \"$dir/deps\"; \
                  echo new > \"$dir/deps/new.o\"; done; sleep 0.01; done";
    Command::new("sh")
        .args(["-c", script, "build"])
        .args(["forced", "other"].map(|name| target(home, name).join("debug")))
        .spawn()
}

fn check(robot: &Robot, home: &Path) -> Result<(), String> {
    wait_for(robot, &scanned())?;
    robot.pump_frames(4)?;
    click(robot, "Show 4 items")?;
    place(robot, "4 items, 4 stay")?;
    click(robot, "Tick all")?;
    place(robot, "Nothing ticked")?;
    save(robot, "1-in-use")?;

    // The box of a row is left of its name.
    let (x, y, _, height) = robot
        .find_text_bounds_exact("forced  Cargo target")?
        .ok_or("the folder has no row")?;
    robot.click(x - 24.0, y + height)?;
    robot.pump_frames(10)?;
    place(robot, "4 items, 3 stay")?;
    place(robot, "In use: sh uses it. It goes all the same.")?;
    save(robot, "2-forced")?;
    let (x, y, width, height, label) = robot
        .find_text_by_prefix("Nuke ")?
        .ok_or("the tick gives no button")?;
    println!("asking: {label}");
    robot.click(x + width / 2.0, y + height / 2.0)?;
    robot.pump_frames(20)?;
    save(robot, "3-question")?;
    place(robot, "Delete 1 item from Build folders?")?;
    if robot
        .find_text_bounds("In use now: forced Cargo target (sh uses it).")?
        .is_none()
    {
        return Err("the question does not say that the folder is in use".into());
    }
    click(robot, "Delete")?;
    wait_for(robot, "Build folders: deleted 1 of 1")?;
    robot.pump_frames(10)?;
    save(robot, "4-deleted")?;

    let (forced, other) = (target(home, "forced"), target(home, "other"));
    if forced.join("debug/deps/old.o").exists() {
        return Err("the old output is still there".into());
    }
    for path in [
        forced.join("debug/.cargo-lock"),
        forced.join("verified/result"),
        other.join("debug/deps/old.o"),
        other.join("verified/result"),
    ] {
        if !path.exists() {
            return Err(format!("this had to stay: {}", path.display()));
        }
    }
    // The folder that the program fills again needs a new tick.
    place(robot, "Nothing ticked").map(|_| ())
}

fn main() -> anyhow::Result<()> {
    let home = std::env::temp_dir().join(format!("cransweep-force-robot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    add_project(&home, "forced", 14_000_000)?;
    add_project(&home, "other", 12_000_000)?;
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("CRANSWEEP_HISTORY", home.join("history.json"));
        std::env::set_var("CRANSWEEP_RULES", "builds");
    }
    let mut work = start_work(&home)?;
    let (sender, receiver) = mpsc::sync_channel(1);
    let shared = home.clone();
    let run = AppLauncher::new()
        .with_title("Cransweep force test")
        .with_application_id(cransweep::APPLICATION_ID)
        .with_size(cransweep::WINDOW.0, cransweep::WINDOW.1)
        .with_headless(true)
        .with_test_driver(move |robot| {
            let result = check(&robot, &shared);
            let _ = sender.send(result.and(robot.exit()));
        })
        .try_run(cransweep::App);
    work.kill()?;
    work.wait()?;
    let result = run
        .map_err(anyhow::Error::from)
        .and_then(|()| Ok(receiver.recv()?));
    let _ = fs::remove_dir_all(&home);
    result?.map_err(anyhow::Error::msg)
}
