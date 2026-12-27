//! Opens the window without showing it, waits for the scan, opens the first
//! card's items and saves a picture of each step. It reads the disk and
//! never presses a delete button.
//!
//! cargo test --test window_robot --features robot
//! The pictures go to $CRANSWEEP_CAPTURES, or target/captures.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cranpose::{AppLauncher, Robot};

const SCAN_LIMIT: Duration = Duration::from_secs(600);

// The start of the line under the title after a scan.
fn scanned() -> String {
    let computer = cransweep::system::COMPUTER;
    format!("The trash that comes back on this {computer}. Last scan")
}

fn captures() -> PathBuf {
    std::env::var_os("CRANSWEEP_CAPTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/captures"))
}

fn save(robot: &Robot, name: &str) -> Result<(), String> {
    let shot = robot.screenshot()?;
    let dir = captures();
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let file = dir.join(format!("{name}.png"));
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

fn check(robot: &Robot) -> Result<(), String> {
    // The spinner of a running scan draws every frame, so the window is
    // never idle while it scans: the robot pumps frames.
    robot.pump_frames(4)?;
    save(robot, "1-scanning")?;
    let started = Instant::now();
    loop {
        robot.pump_frames(1)?;
        if robot.find_text_by_prefix(&scanned())?.is_some() {
            break;
        }
        if started.elapsed() > SCAN_LIMIT {
            return Err("the scan did not end in time".into());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    println!("scan took {:.1} s", started.elapsed().as_secs_f32());
    robot.pump_frames(3)?;
    save(robot, "2-scanned")?;
    for name in [
        "Build folders",
        "App caches",
        "Cargo downloads",
        "CI caches",
    ] {
        if robot.find_text_bounds_exact(name)?.is_none() {
            println!("no card for {name}");
        }
    }
    let Some((x, y, width, height, label)) = robot.find_text_by_prefix("Show ")? else {
        return Err("no card lists items".into());
    };
    println!("opening: {label}");
    robot.click(x + width / 2.0, y + height / 2.0)?;
    robot.pump_frames(4)?;
    save(robot, "3-items")?;
    if robot.find_text_bounds_exact("Hide the items")?.is_none() {
        return Err("the items did not open".into());
    }
    // The confirmation: open it on a card that has something to delete,
    // look at it, and back out. Delete is never pressed.
    scroll_to_nuke(robot)?;
    if let Some((x, y, width, height, label)) = robot.find_text_by_prefix("Nuke ")? {
        println!("asking: {label}");
        robot.click(x + width / 2.0, y + height / 2.0)?;
        robot.pump_frames(6)?;
        save(robot, "5-confirm")?;
        let (x, y, width, height) = robot
            .find_text_bounds_exact("Cancel")?
            .ok_or("the confirmation has no Cancel")?;
        robot.click(x + width / 2.0, y + height / 2.0)?;
        // The confirmation fades out.
        let started = Instant::now();
        while robot.find_text_bounds_exact("Cancel")?.is_some() {
            if started.elapsed() > Duration::from_secs(5) {
                return Err("Cancel did not close the confirmation".into());
            }
            robot.pump_frames(4)?;
        }
    }
    robot.mouse_move(540.0, 600.0)?;
    for step in 1..=3 {
        robot.mouse_scroll(0.0, -700.0)?;
        robot.pump_frames(4)?;
        save(robot, &format!("4-scrolled-{step}"))?;
    }
    Ok(())
}

// Scrolls until the first button that deletes is in the window, if there is one.
fn scroll_to_nuke(robot: &Robot) -> Result<(), String> {
    let bottom = cransweep::WINDOW.1 as f32 - 40.0;
    robot.mouse_move(540.0, 600.0)?;
    for _ in 0..60 {
        let button = robot.find_text_by_prefix("Nuke ")?;
        if button.is_none_or(|(_, y, ..)| y < bottom) {
            return Ok(());
        }
        robot.mouse_scroll(0.0, -200.0)?;
        robot.pump_frames(20)?;
    }
    Err("no scroll brings the button into the window".into())
}

fn main() -> anyhow::Result<()> {
    // The robot keeps its scans out of the person's history.
    let history = std::env::temp_dir().join("cransweep-robot-history.json");
    // SAFETY: no other thread runs yet.
    unsafe { std::env::set_var("CRANSWEEP_HISTORY", &history) };
    let (sender, receiver) = mpsc::sync_channel(1);
    AppLauncher::new()
        .with_title("Cransweep test")
        .with_application_id(cransweep::APPLICATION_ID)
        .with_size(cransweep::WINDOW.0, cransweep::WINDOW.1)
        .with_headless(true)
        .with_test_driver(move |robot| {
            let result = check(&robot);
            let _ = sender.send(result.and(robot.exit()));
        })
        .try_run(cransweep::App)?;
    receiver.recv()?.map_err(anyhow::Error::msg)?;
    Ok(())
}
