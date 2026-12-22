use anyhow::{anyhow, Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbaImage};
use serde::Serialize;
use std::io::Cursor;
use std::path::Path;

/// A screenshot ready to send to a vision model, plus the monitor geometry
/// needed to map normalized coordinates back to desktop pixels.
#[derive(Debug, Clone)]
pub struct ScreenFrame {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub origin_x: i32,
    pub origin_y: i32,
    pub screen_width: u32,
    pub screen_height: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MonitorSummary {
    pub index: usize,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// Enumerate monitors with their desktop coordinates.
pub fn list_monitors() -> Result<Vec<MonitorSummary>> {
    let monitors = xcap::Monitor::all().context("failed to enumerate monitors")?;
    Ok(monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| MonitorSummary {
            index,
            name: monitor
                .name()
                .unwrap_or_else(|_| format!("Monitor {}", index + 1)),
            x: monitor.x().unwrap_or(0),
            y: monitor.y().unwrap_or(0),
            width: monitor.width().unwrap_or(0),
            height: monitor.height().unwrap_or(0),
            primary: monitor.is_primary().unwrap_or(false),
        })
        .collect())
}

/// Capture the selected monitor and encode a downscaled JPEG for the model.
pub fn capture_frame(monitor_index: usize, max_width: u32) -> Result<ScreenFrame> {
    let monitors = xcap::Monitor::all().context("failed to enumerate monitors")?;
    let monitor = monitors.get(monitor_index).ok_or_else(|| {
        anyhow!(
            "monitor index {monitor_index} not found (have {})",
            monitors.len()
        )
    })?;
    let origin_x = monitor.x().unwrap_or(0);
    let origin_y = monitor.y().unwrap_or(0);
    let screen_width = monitor.width().context("failed to read monitor width")?;
    let screen_height = monitor.height().context("failed to read monitor height")?;
    let image = monitor
        .capture_image()
        .context("failed to capture monitor")?;
    let (bytes, _, _) = encode_jpeg_frame(image, max_width)?;
    Ok(ScreenFrame {
        bytes,
        mime: "image/jpeg",
        origin_x,
        origin_y,
        screen_width,
        screen_height,
    })
}

/// Save a full-resolution PNG screenshot (used by `spokendesk capture`).
pub fn capture_png_to_file(monitor_index: usize, output: &Path) -> Result<(u32, u32, usize)> {
    let monitors = xcap::Monitor::all().context("failed to enumerate monitors")?;
    let monitor = monitors.get(monitor_index).ok_or_else(|| {
        anyhow!(
            "monitor index {monitor_index} not found (have {})",
            monitors.len()
        )
    })?;
    let image = monitor
        .capture_image()
        .context("failed to capture monitor")?;
    let width = image.width();
    let height = image.height();
    let mut bytes = Vec::new();
    DynamicImage::ImageRgba8(image)
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .context("failed to encode PNG")?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    std::fs::write(output, &bytes)
        .with_context(|| format!("failed to write {}", output.display()))?;
    Ok((width, height, bytes.len()))
}

/// Load a static image from disk as an agent frame. Useful for offline tests,
/// debugging and deterministic dry runs.
pub fn load_frame_from_path(path: &Path, max_width: u32) -> Result<ScreenFrame> {
    let image = image::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let image = image.to_rgba8();
    let (bytes, image_width, image_height) = encode_jpeg_frame(image, max_width)?;
    Ok(ScreenFrame {
        bytes,
        mime: "image/jpeg",
        origin_x: 0,
        origin_y: 0,
        screen_width: image_width,
        screen_height: image_height,
    })
}

pub fn encode_jpeg_frame(image: RgbaImage, max_width: u32) -> Result<(Vec<u8>, u32, u32)> {
    let (image, width, height) = resize_for_model(image, max_width);
    let mut bytes = Vec::new();
    let mut cursor = Cursor::new(&mut bytes);
    let mut encoder = JpegEncoder::new_with_quality(&mut cursor, 82);
    encoder
        .encode_image(&DynamicImage::ImageRgba8(image))
        .context("failed to encode JPEG")?;
    Ok((bytes, width, height))
}

fn resize_for_model(image: RgbaImage, max_width: u32) -> (RgbaImage, u32, u32) {
    let width = image.width().max(1);
    let height = image.height().max(1);
    let limit = max_width.max(1);
    let longest = width.max(height);
    if longest <= limit {
        return (image, width, height);
    }
    let scale = f64::from(limit) / f64::from(longest);
    let new_width = ((f64::from(width) * scale).round() as u32).max(1);
    let new_height = ((f64::from(height) * scale).round() as u32).max(1);
    let resized = image::imageops::resize(
        &image,
        new_width,
        new_height,
        image::imageops::FilterType::Triangle,
    );
    (resized, new_width, new_height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn resizes_longest_side_and_preserves_aspect() {
        let image = RgbaImage::from_pixel(2000, 1000, Rgba([1, 2, 3, 255]));
        let (resized, width, height) = resize_for_model(image, 1000);
        assert_eq!((width, height), (1000, 500));
        assert_eq!(resized.dimensions(), (1000, 500));
    }

    #[test]
    fn small_image_is_not_resized() {
        let image = RgbaImage::from_pixel(320, 200, Rgba([1, 2, 3, 255]));
        let (_, width, height) = resize_for_model(image, 1280);
        assert_eq!((width, height), (320, 200));
    }

    #[test]
    fn encodes_frame_as_jpeg() {
        let image = RgbaImage::from_pixel(64, 48, Rgba([10, 20, 30, 255]));
        let (bytes, width, height) = encode_jpeg_frame(image, 1280).unwrap();
        assert_eq!((width, height), (64, 48));
        assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
        assert!(bytes.len() > 10);
    }
}
