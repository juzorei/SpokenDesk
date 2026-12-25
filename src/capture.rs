use anyhow::{anyhow, Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbaImage};
use std::io::Cursor;
use std::path::Path;
#[cfg(target_os = "linux")]
use x11rb::protocol::randr::MonitorInfo as RandrMonitor;
#[cfg(all(test, not(target_os = "linux")))]
use x11rb_protocol::protocol::randr::MonitorInfo as RandrMonitor;

/// Model pixels are not a coordinate system for desktop input.
#[derive(Debug, Clone)]
pub struct ScreenFrame {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub source_size: (u32, u32),
    pub desktop: Option<MonitorGeometry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorGeometry {
    output: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl MonitorGeometry {
    pub fn new(output: u32, x: i32, y: i32, width: u32, height: u32) -> Option<Self> {
        x.checked_add_unsigned(width.checked_sub(1)?)?;
        y.checked_add_unsigned(height.checked_sub(1)?)?;
        Some(Self {
            output,
            x,
            y,
            width,
            height,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn from_monitor(monitor: &xcap::Monitor) -> Option<Self> {
        Self::new(
            monitor.id().ok()?,
            monitor.x().ok()?,
            monitor.y().ok()?,
            monitor.width().ok()?,
            monitor.height().ok()?,
        )
    }

    #[cfg(target_os = "linux")]
    fn from_monitor(monitor: &xcap::Monitor) -> Option<Self> {
        use x11rb::{connection::Connection, protocol::randr::ConnectionExt};
        // XWayland and independent roots do not establish a single XTest coordinate space.
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty())
            || std::env::var_os("WAYLAND_SOCKET").is_some()
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
        {
            return None;
        }
        let (conn, screen) = x11rb::connect(None).ok()?;
        let roots = &conn.setup().roots;
        if roots.len() != 1 {
            return None;
        }
        let reply = conn
            .randr_get_monitors(roots.get(screen)?.root, true)
            .ok()?
            .reply()
            .ok()?;
        Self::from_randr(monitor.id().ok()?, &reply.monitors)
    }

    // xcap 0.10.2 exposes the XRandR output ID, but divides the rectangle by
    // Xft.dpi/96 and truncates it. Use the raw rectangle used for capture instead.
    #[cfg(any(target_os = "linux", test))]
    fn from_randr(output: u32, monitors: &[RandrMonitor]) -> Option<Self> {
        let mut matches = monitors.iter().filter(|m| m.outputs.contains(&output));
        let m = matches.next()?;
        if output == 0 || matches.next().is_some() {
            return None;
        }
        // XTest takes signed 16-bit root coordinates, including the last pixel.
        m.x.checked_add_unsigned(m.width.checked_sub(1)?)?;
        m.y.checked_add_unsigned(m.height.checked_sub(1)?)?;
        Self::new(
            output,
            m.x.into(),
            m.y.into(),
            m.width.into(),
            m.height.into(),
        )
    }
}

fn verified_mapping(
    before: Option<MonitorGeometry>,
    after: Option<MonitorGeometry>,
    pixels: (u32, u32),
) -> Option<MonitorGeometry> {
    let rect = before?;
    (after == Some(rect) && pixels == (rect.width, rect.height)).then_some(rect)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorSummary {
    pub index: usize,
    pub name: String,
    pub geometry: Option<MonitorGeometry>,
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
            geometry: MonitorGeometry::from_monitor(monitor),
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
    let before = MonitorGeometry::from_monitor(monitor);
    let image = monitor
        .capture_image()
        .context("failed to capture monitor")?;
    let desktop = verified_mapping(
        before,
        MonitorGeometry::from_monitor(monitor),
        image.dimensions(),
    );
    model_frame(image, max_width, desktop)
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
    model_frame(image.to_rgba8(), max_width, None)
}

fn model_frame(
    image: RgbaImage,
    max_width: u32,
    desktop: Option<MonitorGeometry>,
) -> Result<ScreenFrame> {
    let source_size = image.dimensions();
    let (bytes, _, _) = encode_jpeg_frame(image, max_width)?;
    Ok(ScreenFrame {
        bytes,
        mime: "image/jpeg",
        source_size,
        desktop,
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
    fn x11_uses_the_exact_output_rect_even_at_double_dpi() {
        use x11rb_protocol::protocol::randr::MonitorInfo;
        let primary = MonitorInfo {
            outputs: vec![1],
            width: 1921,
            height: 1080,
            ..Default::default()
        };
        let second = MonitorInfo {
            outputs: vec![2, 3],
            x: 1921,
            y: 240,
            width: 1920,
            height: 1080,
            ..Default::default()
        };
        let monitors = [primary, second];
        let rect = MonitorGeometry::from_randr(3, &monitors).unwrap();
        // xcap's truncated logical x at Xft.dpi=192 is 960, not invertible to 1921.
        assert_eq!(rect.x / 2, 960);
        assert_eq!(crate::input::to_screen_pixels(0.5, 0.5, &rect), (2881, 780));
        assert_eq!(
            crate::input::to_screen_pixels(1.0, 1.0, &rect),
            (3840, 1319)
        );
        assert!(MonitorGeometry::from_randr(4, &monitors).is_none());
        let duplicate = [monitors[1].clone(), monitors[1].clone()];
        assert!(MonitorGeometry::from_randr(3, &duplicate).is_none());
    }

    #[test]
    fn x11_rejects_logical_or_changing_rectangles_for_a_physical_frame() {
        let scale = 2;
        let logical = MonitorGeometry::new(7, 1921 / scale, 240 / scale, 960, 540);
        let physical = MonitorGeometry::new(7, 1921, 240, 1920, 1080);
        let moved = MonitorGeometry::new(7, 1920, 240, 1920, 1080);
        let pixels = (1920, 1080);
        assert!(verified_mapping(logical, logical, pixels).is_none());
        assert!(verified_mapping(physical, moved, pixels).is_none());
        assert!(verified_mapping(None, physical, pixels).is_none());
        assert!(verified_mapping(physical, None, pixels).is_none());
        assert_eq!(verified_mapping(physical, physical, pixels), physical);
    }

    #[test]
    fn replay_preserves_source_dimensions_while_shrinking_the_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.png");
        RgbaImage::new(120, 240).save(&path).unwrap();
        let frame = load_frame_from_path(&path, 80).unwrap();
        let jpeg = image::load_from_memory(&frame.bytes).unwrap();
        assert_eq!((jpeg.width(), jpeg.height()), (40, 80));
        assert_eq!(frame.source_size, (120, 240));
        assert!(frame.desktop.is_none());
        assert!(load_frame_from_path(&path, 320).unwrap().desktop.is_none());
    }

    #[test]
    fn live_mapping_is_independent_of_the_encoded_image() {
        let monitor = MonitorGeometry::new(7, -1920, -1080, 1920, 1080);
        let frame = model_frame(RgbaImage::new(192, 108), 48, monitor).unwrap();
        let desktop = frame.desktop.unwrap();
        assert_eq!(crate::input::to_screen_pixels(1.0, 1.0, &desktop), (-1, -1));
        assert_eq!(
            crate::input::to_screen_pixels(0.5, 0.5, &desktop),
            (-960, -540)
        );
        assert!(MonitorGeometry::new(7, 0, 0, 0, 10).is_none());
        assert!(MonitorGeometry::new(7, i32::MAX, 0, 2, 1).is_none());
    }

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
