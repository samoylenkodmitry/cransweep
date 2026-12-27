//! Opens a card with more rows than one GPU texture can hold and checks that
//! the window draws every row where its texts and its tick box are, down to
//! the last one. Then it takes rows away and checks the shorter card.
//! The window runs in a scratch home folder with made-up Codex worktrees. It
//! never presses a delete button.
//!
//! cargo test --test rows_robot --features robot
//! The pictures go to $CRANSWEEP_CAPTURES, or target/captures.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use cranpose::{AppLauncher, Robot, SemanticElement};

// A row takes 68 points and a texture ends at 8192 pixels.
const ROWS: usize = 130;
const LEFT: usize = 40;
// The distances from the top of a row to the top of its name and to its end,
// and the space between two rows.
const NAME_TOP: f32 = 13.0;
const ROW_HEIGHT: f32 = 64.0;
const ROW_SPACE: f32 = 4.0;
// The space from the end of the last row to the text under the cards: the
// padding of the card and the space under it.
const AFTER_ROWS: f32 = 36.0;
// A place in a row without texts.
const PLAIN_X: f32 = 700.0;

// The start of the line under the title after a scan.
fn scanned() -> String {
    let computer = cransweep::system::COMPUTER;
    format!("The trash that comes back on this {computer}. Last scan")
}

fn save(robot: &Robot, name: &str) -> Result<cranpose::RobotScreenshot, String> {
    let shot = robot.screenshot()?;
    let dir = std::env::var_os("CRANSWEEP_CAPTURES")
        .map_or_else(|| PathBuf::from("target/captures"), PathBuf::from);
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let file = dir.join(format!("rows-{name}.png"));
    image::save_buffer(
        &file,
        &shot.pixels,
        shot.width,
        shot.height,
        image::ColorType::Rgba8,
    )
    .map_err(|error| error.to_string())?;
    println!("saved {}", file.display());
    Ok(shot)
}

fn task(home: &Path, number: usize) -> PathBuf {
    home.join(format!(".codex/worktrees/task-{number:03}"))
}

fn add_task(home: &Path, number: usize) {
    let dir = task(home, number);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("main.rs"), b"fn main() {}").unwrap();
    let hours_ago = SystemTime::now() - Duration::from_secs(20 * 3_600);
    for path in [dir.join("main.rs"), dir] {
        fs::File::open(path)
            .unwrap()
            .set_modified(hours_ago)
            .unwrap();
    }
}

fn walk(elements: &[SemanticElement], visit: &mut impl FnMut(&SemanticElement)) {
    for element in elements {
        visit(element);
        walk(&element.children, visit);
    }
}

/// The tops of the rows from the first to the last and the top of the text
/// under the cards, once they stand still. A page pulled past its end waits a
/// moment before it springs back.
fn layout(robot: &Robot) -> Result<(Vec<f32>, f32), String> {
    let read = || {
        let (mut rows, mut below) = (Vec::new(), None);
        walk(
            &robot.get_semantics()?,
            &mut |element| match element.text.as_deref() {
                Some(text) if text.starts_with("task-") => {
                    rows.push(element.bounds.y - NAME_TOP);
                }
                Some(text) if text.starts_with("Cransweep deletes only what") => {
                    below = Some(element.bounds.y);
                }
                _ => {}
            },
        );
        rows.sort_by(f32::total_cmp);
        rows.dedup();
        Ok::<_, String>((rows, below.ok_or("no text under the cards")?))
    };
    let started = Instant::now();
    let (mut before, mut still) = (read()?, 0);
    while started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
        robot.pump_frames(6)?;
        let now = read()?;
        still = if now == before { still + 1 } else { 0 };
        if still == 12 {
            return Ok(now);
        }
        before = now;
    }
    Err("the cards did not come to rest".into())
}

// Checks that `count` rows end where the card ends, and that the picture has
// each row in view where the layout has it.
fn check_rows(robot: &Robot, name: &str, count: usize) -> Result<(), String> {
    let (rows, below) = layout(robot)?;
    let last = rows.last().ok_or("no rows")?;
    let after = below - last - ROW_HEIGHT;
    println!("{name}: {} rows, {after} points after the last", rows.len());
    if rows.len() != count || (after - AFTER_ROWS).abs() > 1.0 {
        return Err(format!("{name}: the card does not end after {count} rows"));
    }
    let shot = save(robot, name)?;
    let scale = shot.width as f32 / cransweep::WINDOW.0 as f32;
    let height = shot.height as f32 / scale;
    let pixel = |y: f32| {
        let (x, y) = ((PLAIN_X * scale) as usize, (y * scale) as usize);
        let at = (y * shot.width as usize + x) * 4;
        [shot.pixels[at], shot.pixels[at + 1], shot.pixels[at + 2]]
    };
    let same = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 4);
    let mut seen = 0;
    for &top in rows
        .iter()
        .filter(|&&top| top > ROW_SPACE && top + ROW_HEIGHT < height)
    {
        seen += 1;
        let (space, start, end) = (
            pixel(top - ROW_SPACE / 2.0),
            pixel(top + 3.0),
            pixel(top + ROW_HEIGHT - 3.0),
        );
        if same(space, start) || !same(start, end) {
            return Err(format!(
                "{name}: the row at {top} is drawn at another place: \
                 {space:?} above it, {start:?} at its start, {end:?} at its end"
            ));
        }
    }
    if seen == 0 {
        return Err(format!("{name}: no row is in view"));
    }
    Ok(())
}

fn wait_scan(robot: &Robot) -> Result<(), String> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60) {
        robot.pump_frames(2)?;
        if robot.find_text_by_prefix(&scanned())?.is_some() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Err("the scan did not end in time".into())
}

fn scroll(robot: &Robot, by: f32) -> Result<(), String> {
    robot.mouse_move(540.0, 400.0)?;
    robot.mouse_scroll(0.0, by)
}

fn check(robot: &Robot, home: &Path) -> Result<(), String> {
    wait_scan(robot)?;
    let (x, y, width, height, label) = robot
        .find_text_by_prefix("Show ")?
        .ok_or("no card lists items")?;
    println!("opening: {label}");
    robot.click(x + width / 2.0, y + height / 2.0)?;
    robot.pump_frames(6)?;
    check_rows(robot, "1-top", ROWS)?;
    scroll(robot, -4_000.0)?;
    check_rows(robot, "2-middle", ROWS)?;
    scroll(robot, -20_000.0)?;
    check_rows(robot, "3-end", ROWS)?;
    for number in LEFT..ROWS {
        fs::remove_dir_all(task(home, number)).map_err(|error| error.to_string())?;
    }
    scroll(robot, 20_000.0)?;
    layout(robot)?;
    let (x, y, width, height) = robot
        .find_text_bounds_exact("Scan")?
        .ok_or("no Scan button")?;
    robot.click(x + width / 2.0, y + height / 2.0)?;
    wait_scan(robot)?;
    scroll(robot, -20_000.0)?;
    check_rows(robot, "4-shorter", LEFT)
}

fn main() -> anyhow::Result<()> {
    let home = std::env::temp_dir().join(format!("cransweep-rows-robot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    for number in 0..ROWS {
        add_task(&home, number);
    }
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("CRANSWEEP_HISTORY", home.join("history.json"));
        std::env::set_var("CRANSWEEP_RULES", "codex-worktrees");
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let shared = home.clone();
    AppLauncher::new()
        .with_title("Cransweep rows test")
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
    result.map_err(anyhow::Error::msg)?;
    Ok(())
}
