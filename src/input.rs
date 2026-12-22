use crate::agent::Action;
use crate::capture::ScreenFrame;
use anyhow::{Context, Result};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use std::thread;
use std::time::Duration;

/// Executes model actions against the desktop.
pub trait InputExecutor {
    fn execute(&mut self, action: &Action, frame: &ScreenFrame) -> Result<()>;
}

/// Used for dry runs and planning-only sessions.
pub struct NoopInput;

impl InputExecutor for NoopInput {
    fn execute(&mut self, _action: &Action, _frame: &ScreenFrame) -> Result<()> {
        Ok(())
    }
}

/// Real mouse/keyboard injection through `enigo`.
pub struct EnigoExecutor {
    enigo: Enigo,
}

impl EnigoExecutor {
    pub fn new() -> Result<Self> {
        let enigo =
            Enigo::new(&Settings::default()).context("failed to initialize input backend")?;
        Ok(Self { enigo })
    }
}

impl InputExecutor for EnigoExecutor {
    fn execute(&mut self, action: &Action, frame: &ScreenFrame) -> Result<()> {
        match action {
            Action::Click {
                x,
                y,
                button,
                count,
            } => {
                let (px, py) = to_screen_pixels(*x, *y, frame);
                self.enigo
                    .move_mouse(px, py, Coordinate::Abs)
                    .context("move mouse failed")?;
                let button = parse_button(button.as_deref());
                let count = count.unwrap_or(1).clamp(1, 3);
                for index in 0..count {
                    self.enigo
                        .button(button, Direction::Click)
                        .context("mouse click failed")?;
                    if index + 1 < count {
                        thread::sleep(Duration::from_millis(40));
                    }
                }
            }
            Action::DoubleClick { x, y } => {
                let (px, py) = to_screen_pixels(*x, *y, frame);
                self.enigo
                    .move_mouse(px, py, Coordinate::Abs)
                    .context("move mouse failed")?;
                for _ in 0..2 {
                    self.enigo
                        .button(Button::Left, Direction::Click)
                        .context("mouse click failed")?;
                    thread::sleep(Duration::from_millis(40));
                }
            }
            Action::RightClick { x, y } => {
                let (px, py) = to_screen_pixels(*x, *y, frame);
                self.enigo
                    .move_mouse(px, py, Coordinate::Abs)
                    .context("move mouse failed")?;
                self.enigo
                    .button(Button::Right, Direction::Click)
                    .context("mouse click failed")?;
            }
            Action::Move { x, y } => {
                let (px, py) = to_screen_pixels(*x, *y, frame);
                self.enigo
                    .move_mouse(px, py, Coordinate::Abs)
                    .context("move mouse failed")?;
            }
            Action::Drag { x1, y1, x2, y2 } => {
                let (start_x, start_y) = to_screen_pixels(*x1, *y1, frame);
                let (end_x, end_y) = to_screen_pixels(*x2, *y2, frame);
                self.enigo
                    .move_mouse(start_x, start_y, Coordinate::Abs)
                    .context("move mouse failed")?;
                self.enigo
                    .button(Button::Left, Direction::Press)
                    .context("mouse press failed")?;
                let moved = self.enigo.move_mouse(end_x, end_y, Coordinate::Abs);
                let released = self.enigo.button(Button::Left, Direction::Release);
                moved.context("mouse drag move failed")?;
                released.context("mouse release failed")?;
            }
            Action::Scroll { x, y, dy } => {
                if let (Some(x), Some(y)) = (x, y) {
                    let (px, py) = to_screen_pixels(*x, *y, frame);
                    self.enigo
                        .move_mouse(px, py, Coordinate::Abs)
                        .context("move mouse failed")?;
                }
                let amount = dy.round() as i32;
                if amount != 0 {
                    // Positive dy scrolls down; enigo uses positive values for up.
                    self.enigo
                        .scroll(-amount, Axis::Vertical)
                        .context("mouse scroll failed")?;
                }
            }
            Action::Type { text } => {
                for ch in text.chars() {
                    let key = match ch {
                        '\n' => Key::Return,
                        '\t' => Key::Tab,
                        other => Key::Unicode(other),
                    };
                    self.enigo
                        .key(key, Direction::Click)
                        .context("keyboard typing failed")?;
                }
            }
            Action::Key { key, modifiers } => {
                let modifiers = parse_modifiers(modifiers)?;
                for modifier in &modifiers {
                    self.enigo
                        .key(*modifier, Direction::Press)
                        .context("modifier press failed")?;
                }
                let result = if let Some(special) = special_key(key) {
                    self.enigo
                        .key(special, Direction::Click)
                        .context("special key injection failed")
                } else {
                    let mut result = Ok(());
                    for ch in key.chars() {
                        let key = match ch {
                            '\n' => Key::Return,
                            other => Key::Unicode(other),
                        };
                        if let Err(err) = self
                            .enigo
                            .key(key, Direction::Click)
                            .context("key injection failed")
                        {
                            result = Err(err);
                            break;
                        }
                    }
                    result
                };
                for modifier in modifiers.iter().rev() {
                    let _ = self.enigo.key(*modifier, Direction::Release);
                }
                result?;
            }
            Action::Wait { .. } | Action::Done { .. } => {}
        }
        Ok(())
    }
}

fn parse_button(button: Option<&str>) -> Button {
    match button
        .unwrap_or("left")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "right" => Button::Right,
        "middle" => Button::Middle,
        _ => Button::Left,
    }
}

/// Convert normalized [0..1] coordinates from the screenshot into absolute
/// desktop pixels, accounting for the selected monitor's desktop origin.
pub fn to_screen_pixels(x: f64, y: f64, frame: &ScreenFrame) -> (i32, i32) {
    let normalized_x = if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let normalized_y = if y.is_finite() {
        y.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let width = f64::from(frame.screen_width.max(1));
    let height = f64::from(frame.screen_height.max(1));
    let px = frame.origin_x + (normalized_x * width).round() as i32;
    let py = frame.origin_y + (normalized_y * height).round() as i32;
    (px, py)
}

fn parse_modifiers(names: &[String]) -> Result<Vec<Key>> {
    let mut modifiers = Vec::with_capacity(names.len());
    for name in names {
        let key = match name.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Key::Control,
            "shift" => Key::Shift,
            "alt" | "option" => Key::Alt,
            "meta" | "cmd" | "command" | "super" | "win" | "windows" => Key::Meta,
            other => anyhow::bail!("unsupported modifier {other:?}"),
        };
        modifiers.push(key);
    }
    Ok(modifiers)
}

fn special_key(name: &str) -> Option<Key> {
    Some(match name.trim() {
        "Enter" | "Return" | "enter" | "return" => Key::Return,
        "Backspace" | "backspace" => Key::Backspace,
        "Tab" | "tab" => Key::Tab,
        "Escape" | "Esc" | "escape" | "esc" => Key::Escape,
        "Delete" | "Del" | "delete" | "del" => Key::Delete,
        "Insert" | "Ins" | "insert" | "ins" => Key::Insert,
        "Home" | "home" => Key::Home,
        "End" | "end" => Key::End,
        "PageUp" | "pageup" | "page_up" => Key::PageUp,
        "PageDown" | "pagedown" | "page_down" => Key::PageDown,
        "ArrowUp" | "Up" | "arrowup" | "up" => Key::UpArrow,
        "ArrowDown" | "Down" | "arrowdown" | "down" => Key::DownArrow,
        "ArrowLeft" | "Left" | "arrowleft" | "left" => Key::LeftArrow,
        "ArrowRight" | "Right" | "arrowright" | "right" => Key::RightArrow,
        "Space" | " " | "space" => Key::Space,
        "CapsLock" | "capslock" | "caps_lock" => Key::CapsLock,
        "PrintScreen" | "printscreen" | "print_screen" => Key::PrintScr,
        "F1" | "f1" => Key::F1,
        "F2" | "f2" => Key::F2,
        "F3" | "f3" => Key::F3,
        "F4" | "f4" => Key::F4,
        "F5" | "f5" => Key::F5,
        "F6" | "f6" => Key::F6,
        "F7" | "f7" => Key::F7,
        "F8" | "f8" => Key::F8,
        "F9" | "f9" => Key::F9,
        "F10" | "f10" => Key::F10,
        "F11" | "f11" => Key::F11,
        "F12" | "f12" => Key::F12,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> ScreenFrame {
        ScreenFrame {
            bytes: Vec::new(),
            mime: "image/jpeg",
            origin_x: 1920,
            origin_y: -100,
            screen_width: 1920,
            screen_height: 1080,
        }
    }

    #[test]
    fn maps_normalized_coordinates_to_monitor_pixels() {
        assert_eq!(to_screen_pixels(0.0, 0.0, &frame()), (1920, -100));
        assert_eq!(to_screen_pixels(0.5, 0.5, &frame()), (2880, 440));
        assert_eq!(to_screen_pixels(1.0, 1.0, &frame()), (3840, 980));
        assert_eq!(to_screen_pixels(-1.0, 2.0, &frame()), (1920, 980));
        assert_eq!(to_screen_pixels(f64::NAN, 0.5, &frame()), (1920, 440));
    }

    #[test]
    fn parses_modifiers_and_special_keys() {
        assert_eq!(
            parse_modifiers(&["ctrl".into(), "shift".into()])
                .unwrap()
                .len(),
            2
        );
        assert_eq!(parse_modifiers(&["win".into()]).unwrap(), vec![Key::Meta]);
        assert!(parse_modifiers(&["hyper".into()]).is_err());
        assert_eq!(special_key("Enter"), Some(Key::Return));
        assert_eq!(special_key("esc"), Some(Key::Escape));
        assert_eq!(special_key("F12"), Some(Key::F12));
        assert_eq!(special_key("a"), None);
    }

    #[test]
    fn maps_mouse_buttons() {
        assert_eq!(parse_button(None), Button::Left);
        assert_eq!(parse_button(Some("right")), Button::Right);
        assert_eq!(parse_button(Some("middle")), Button::Middle);
        assert_eq!(parse_button(Some("unknown")), Button::Left);
    }
}
