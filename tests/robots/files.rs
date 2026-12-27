//! Moves the age slider and deletes one big old file. The window runs in a
//! scratch home folder with three films, with only the rule for big files and
//! with its clock forty days ahead, so the films are old. No film starts with a
//! tick, and no button ticks them all. At five years the card has no film. At
//! one day they are back. Then the robot ticks one film and presses Delete.
//! The others must still be there.
//!
//! cargo test --test files_robot --features robot
//! The pictures go to $CRANSWEEP_CAPTURES, or target/captures.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cranpose::{AppLauncher, Robot};
use cransweep::age;

const LIMIT: Duration = Duration::from_secs(60);
const FILMS: [&str; 3] = ["Movies/first.mov", "Downloads/second.mov", "third.mov"];
const GONE: usize = 1;

// The start of the line under the title after a scan.
fn scanned() -> String {
    let computer = cransweep::system::COMPUTER;
    format!("The trash that comes back on this {computer}. Last scan")
}

fn save(robot: &Robot, name: &str) -> Result<(), String> {
    let shot = robot.screenshot()?;
    let dir = std::env::var_os("CRANSWEEP_CAPTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/captures"));
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let file = dir.join(format!("files-{name}.png"));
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

fn center((x, y, width, height): (f32, f32, f32, f32)) -> (f32, f32) {
    (x + width / 2.0, y + height / 2.0)
}

fn place(robot: &Robot, text: &str) -> Result<(f32, f32), String> {
    robot
        .find_text_bounds_exact(text)?
        .map(center)
        .ok_or_else(|| format!("the window has no {text}"))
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

fn click(robot: &Robot, text: &str) -> Result<(), String> {
    let (x, y) = place(robot, text)?;
    robot.click(x, y)?;
    robot.pump_frames(6)
}

// Drags the thumb of the slider from the age `from` to the age `to`.
fn slide(robot: &Robot, from: Duration, to: Duration) -> Result<(), String> {
    const HOUR: Duration = Duration::from_secs(3_600);
    const MONTH: Duration = Duration::from_secs(30 * 86_400);
    // The width of the thumb, and the way of the finger before it moves.
    const THUMB: f32 = 37.0;
    const FREE: f32 = 10.0;
    let (hour, y) = place(robot, "1 hour")?;
    let (month, _) = place(robot, "1 month")?;
    let way = (month - hour) / (age::position(MONTH) - age::position(HOUR));
    let start = hour + way * (age::position(from) - age::position(HOUR));
    let share = age::position(to) - age::position(from);
    let end = start + share * (way + THUMB) + FREE.copysign(share);
    // The slider is right above its marks.
    let y = y - 34.0;
    robot.touch_down(start, y)?;
    // The finger rests before it lifts, so the thumb does not run on.
    for step in 1..=20 {
        let part = (step as f32 / 10.0).min(1.0);
        robot.touch_move(start + (end - start) * part, y)?;
        robot.pump_frames(1)?;
        std::thread::sleep(Duration::from_millis(16));
    }
    robot.touch_up(end, y)?;
    robot.pump_frames(60)
}

fn check(robot: &Robot, home: &Path) -> Result<(), String> {
    wait_for(robot, &scanned())?;
    robot.pump_frames(4)?;
    save(robot, "1-scanned")?;
    place(robot, "Each card has its own age limit")?;
    place(robot, "Old here: untouched for 1 month.")?;
    place(robot, "Nothing ticked")?;
    click(robot, "Show 3 items")?;
    place(robot, "Untick all")?;
    if robot.find_text_bounds_exact("Tick all")?.is_some() {
        return Err("a button ticks all big files".into());
    }

    // The thumb starts at the limit of the checkouts, eight hours.
    let start = Duration::from_secs(8 * 3_600);
    let day = Duration::from_secs(86_400);
    let years = age::STOPS[age::STOPS.len() - 1].0;
    slide(robot, start, years)?;
    save(robot, "2-five-years")?;
    place(robot, "Old means untouched for 5 years")?;
    if robot.find_text_by_prefix("second.mov")?.is_some() {
        return Err("a film of forty days counts as old at five years".into());
    }
    slide(robot, years, day)?;
    save(robot, "3-one-day")?;
    place(robot, "Old means untouched for 1 day")?;
    let saved = fs::read_to_string(home.join("history.json")).map_err(|error| error.to_string())?;
    if !saved.contains("\"old_after\": 86400") {
        return Err(format!("the limit is not saved: {saved}"));
    }

    // The box of a row is left of its name.
    let name = Path::new(FILMS[GONE])
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let (x, y, _, height) = robot
        .find_text_bounds_exact(name)?
        .ok_or("the film has no row")?;
    robot.click(x - 24.0, y + height)?;
    robot.pump_frames(10)?;
    let (x, y, width, height, label) = robot
        .find_text_by_prefix("Nuke ")?
        .ok_or("the tick gives no button")?;
    println!("asking: {label}");
    robot.click(x + width / 2.0, y + height / 2.0)?;
    robot.pump_frames(20)?;
    save(robot, "4-question")?;
    place(robot, "Delete 1 item from Big old files?")?;
    if robot
        .find_text_bounds(&format!("without the Trash: {name}."))?
        .is_none()
    {
        return Err("the question does not name the film".into());
    }
    click(robot, "Delete")?;
    wait_for(robot, "Big old files: deleted 1 of 1")?;
    robot.pump_frames(10)?;
    save(robot, "5-deleted")?;
    for (index, film) in FILMS.iter().enumerate() {
        if home.join(film).exists() == (index == GONE) {
            return Err(format!("the delete left the wrong films, see {film}"));
        }
    }
    click(robot, "Use own limits")?;
    place(robot, "Each card has its own age limit")?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let home = std::env::temp_dir().join(format!("cransweep-files-robot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    for film in FILMS {
        let film = home.join(film);
        fs::create_dir_all(film.parent().unwrap())?;
        fs::write(&film, vec![1u8; 100_000_000])?;
    }
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("CRANSWEEP_HISTORY", home.join("history.json"));
        std::env::set_var("CRANSWEEP_RULES", "big-files");
        std::env::set_var("CRANSWEEP_LATER", (40 * 86_400).to_string());
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let shared = home.clone();
    AppLauncher::new()
        .with_title("Cransweep files test")
        .with_application_id(cransweep::APPLICATION_ID)
        .with_size(cransweep::WINDOW.0, cransweep::WINDOW.1)
        .with_headless(true)
        .with_test_driver(move |robot| {
            let result = check(&robot, &shared);
            let _ = sender.send(result.and(robot.exit()));
        })
        .try_run(cransweep::App)?;
    let result = receiver.recv()?;
    let _ = fs::remove_dir_all(&home);
    result.map_err(anyhow::Error::msg)
}
