//! Stops a program. The robot starts three copies of itself as helpers: two
//! whose file is gone, and one that keeps a processor core busy. Its window
//! shows only them, as if they had run for two hours. No row starts with a
//! tick. Then the robot ticks one of the first two and presses Stop. That one
//! must end, and the other two must still run.
//!
//! cargo test --test programs_robot --features robot
//! The pictures go to $CRANSWEEP_CAPTURES, or target/captures.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cranpose::{AppLauncher, Robot};
use cransweep::system;

const LIMIT: Duration = Duration::from_secs(60);
const NAMES: [&str; 3] = ["cs-robot-one", "cs-robot-two", "cs-robot-spin"];

// The start of the line under the title after a scan.
fn scanned() -> String {
    let computer = system::COMPUTER;
    format!("The trash that comes back on this {computer}. Last scan")
}

fn save(robot: &Robot, name: &str) -> Result<(), String> {
    let shot = robot.screenshot()?;
    let dir = std::env::var_os("CRANSWEEP_CAPTURES")
        .map_or_else(|| PathBuf::from("target/captures"), PathBuf::from);
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let file = dir.join(format!("programs-{name}.png"));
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

// A helper: it sleeps or keeps a core busy, for two minutes at most.
fn help(kind: &str, ready: &Path) {
    fs::write(ready, b"").unwrap();
    let begin = Instant::now();
    while begin.elapsed() < 2 * LIMIT {
        if kind != NAMES[2] {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

// Starts a copy of this program under the name `name`. The shell that starts it
// ends at once, so nothing looks after it.
fn start(dir: &Path, name: &str) -> anyhow::Result<(u32, u64)> {
    let file = dir.join(name);
    fs::copy(std::env::current_exe()?, &file)?;
    let ready = dir.join(format!("{name}.ready"));
    let result = Command::new("sh")
        .args(["-c", "\"$0\" \"$@\" >/dev/null 2>&1 & echo $!"])
        .arg(&file)
        .args(["help", name])
        .arg(&ready)
        .stdin(Stdio::null())
        .output()?;
    let pid: u32 = String::from_utf8(result.stdout)?.trim().parse()?;
    // macOS kills a program whose file goes while it starts.
    let begin = Instant::now();
    while !ready.exists() {
        anyhow::ensure!(begin.elapsed() < LIMIT, "{name} does not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let started = system::started(pid).ok_or_else(|| anyhow::anyhow!("{name} ended"))?;
    Ok((pid, started))
}

fn check(robot: &Robot, helpers: &[(u32, u64)]) -> Result<(), String> {
    let runs = |index: usize| system::started(helpers[index].0) == Some(helpers[index].1);
    wait_for(robot, &scanned())?;
    robot.pump_frames(4)?;
    place(robot, "memory of 2 programs")?;
    place(robot, "memory of 1 program")?;
    if robot.find_text_by_prefix("Stop ")?.is_some() {
        return Err("a program starts with a tick".into());
    }
    click(robot, "Show 1 program")?;
    wait_for(robot, "It keeps ")?;
    click(robot, "Show 2 programs")?;
    if robot.find_text_bounds_exact("Tick all")?.is_some() {
        return Err("one click ticks all programs".into());
    }
    save(robot, "1-rows")?;

    // The box of a row is left of its name.
    let (x, y, _, height) = robot
        .find_text_bounds_exact(NAMES[0])?
        .ok_or("the leftover program has no row")?;
    robot.click(x - 24.0, y + height)?;
    robot.pump_frames(10)?;
    save(robot, "2-ticked")?;
    click(robot, "Stop 1 program")?;
    robot.pump_frames(20)?;
    save(robot, "3-question")?;
    place(robot, "Stop 1 program?")?;
    if !runs(0) {
        return Err("the program ended before the answer".into());
    }
    click(robot, "Stop")?;
    wait_for(robot, "Leftover programs: stopped 1 of 1.")?;
    robot.pump_frames(10)?;
    save(robot, "4-stopped")?;
    if runs(0) {
        return Err("the ticked program still runs".into());
    }
    if !runs(1) || !runs(2) {
        return Err("a program without a tick ended".into());
    }
    place(robot, "memory of 1 program").map(|_| ())
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let [_, help_word, kind, ready] = &args[..]
        && help_word == "help"
    {
        help(kind, Path::new(ready));
        return Ok(());
    }
    let home =
        std::env::temp_dir().join(format!("cransweep-programs-robot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home)?;
    let helpers: Vec<(u32, u64)> = NAMES
        .iter()
        .map(|name| start(&home, name))
        .collect::<anyhow::Result<_>>()?;
    for name in &NAMES[..2] {
        fs::remove_file(home.join(name))?;
    }
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("CRANSWEEP_HISTORY", home.join("history.json"));
        std::env::set_var("CRANSWEEP_RULES", "leftover-programs,hungry-programs");
        std::env::set_var("CRANSWEEP_PROGRAMS", "cs-robot-");
        std::env::set_var("CRANSWEEP_LATER", "7200");
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let seen = helpers.clone();
    let run = AppLauncher::new()
        .with_title("Cransweep programs test")
        .with_application_id(cransweep::APPLICATION_ID)
        .with_size(cransweep::WINDOW.0, cransweep::WINDOW.1)
        .with_headless(true)
        .with_test_driver(move |robot| {
            let result = check(&robot, &seen);
            let _ = sender.send(result.and(robot.exit()));
        })
        .try_run(cransweep::App);
    for (pid, started) in helpers {
        if system::started(pid) == Some(started) {
            Command::new("kill").arg(pid.to_string()).status()?;
        }
    }
    let result = run
        .map_err(anyhow::Error::from)
        .and_then(|()| Ok(receiver.recv()?));
    let _ = fs::remove_dir_all(&home);
    result?.map_err(anyhow::Error::msg)
}
