//! Renders the app icon with Cranpose and writes assets/icon.png: a
//! 1024-pixel picture with the rounded square at 824 pixels in the middle
//! and clear corners, the size macOS draws app icons at.
//!
//! cargo test --test icon_robot --features robot

use std::sync::mpsc;

use cranpose::{AppLauncher, Robot};
use image::{ImageBuffer, Rgba, imageops};

const SIDE: f32 = 512.0;
const CANVAS: u32 = 1024;
const ART: u32 = 824;

fn render(robot: &Robot) -> Result<(), String> {
    robot.pump_frames(4)?;
    let shot = robot.screenshot_with_scale(2.0)?;
    let art = ImageBuffer::<Rgba<u8>, _>::from_raw(shot.width, shot.height, shot.pixels)
        .ok_or("the capture has the wrong size")?;
    let mut art = imageops::resize(&art, ART, ART, imageops::FilterType::Lanczos3);
    clear_corners(&mut art, ART as f32 * 0.225);
    let mut icon = ImageBuffer::from_pixel(CANVAS, CANVAS, Rgba([0, 0, 0, 0]));
    let margin = i64::from((CANVAS - ART) / 2);
    imageops::overlay(&mut icon, &art, margin, margin);
    icon.save("assets/icon.png")
        .map_err(|error| error.to_string())?;
    println!("saved assets/icon.png");
    Ok(())
}

// Makes the pixels outside the rounded square clear, with a soft edge.
fn clear_corners(art: &mut ImageBuffer<Rgba<u8>, Vec<u8>>, radius: f32) {
    let side = art.width() as f32;
    for (x, y, pixel) in art.enumerate_pixels_mut() {
        let px = x as f32 + 0.5;
        let py = y as f32 + 0.5;
        let cx = px.clamp(radius, side - radius);
        let cy = py.clamp(radius, side - radius);
        let distance = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
        let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
        pixel.0[3] = (f32::from(pixel.0[3]) * coverage) as u8;
    }
}

fn main() -> anyhow::Result<()> {
    cransweep::avoid_pipeline_cache_crash();
    let (sender, receiver) = mpsc::sync_channel(1);
    AppLauncher::new()
        .with_title("Cransweep icon")
        .with_size(SIDE as u32, SIDE as u32)
        .with_headless(true)
        .with_test_driver(move |robot| {
            let result = render(&robot);
            let _ = sender.send(result.and(robot.exit()));
        })
        .try_run(|| cransweep::ui::AppIconArt(SIDE))?;
    receiver.recv()?.map_err(anyhow::Error::msg)?;
    Ok(())
}
