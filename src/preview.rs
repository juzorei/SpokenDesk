use crate::agent::{parse_plan_action, Action};
use crate::MAX_STEPS_LIMIT;
use anyhow::{anyhow, bail, ensure, Result};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::fmt::{self, Write};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use tempfile::NamedTempFile;

const MAX_PLAN_BYTES: usize = 1024 * 1024;
const DIAMETER: f64 = 0.04;

#[derive(Deserialize)]
#[serde(untagged)]
enum Plan {
    Outcome { steps: Vec<Step> },
    Actions(Vec<Step>),
}

#[derive(Deserialize)]
struct Step(#[serde(deserialize_with = "unique_fields")] Value);

// Derive rejects duplicate `steps`; check each flat action before Value can
// silently replace an earlier field with a later one.
fn unique_fields<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    struct Fields;
    impl<'de> Visitor<'de> for Fields {
        type Value = Value;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an action object with unique fields")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
            let mut fields = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if fields.contains_key(&key) {
                    return Err(de::Error::custom("duplicate action field"));
                }
                fields.insert(key, map.next_value()?);
            }
            Ok(Value::Object(fields))
        }
    }
    deserializer.deserialize_map(Fields)
}

#[derive(Serialize)]
struct Preview {
    answer: String,
    annotations: Vec<Circle>,
}

#[derive(Serialize)]
struct Circle {
    kind: &'static str,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    text: String,
}

pub fn run(plan: &Path, annotations: Option<&Path>) -> Result<()> {
    ensure!(plan.is_file(), "expected a regular JSON plan file");
    let mut bytes = Vec::new();
    File::open(plan)
        .and_then(|file| file.take(MAX_PLAN_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| anyhow!("could not read plan file"))?;
    ensure!(
        bytes.len() <= MAX_PLAN_BYTES,
        "plan file too large (maximum 1 MiB)"
    );

    let preview = Preview::parse(&bytes)?;
    if let Some(path) = annotations {
        preview.export(path)?;
    }
    println!("{}", preview.answer);
    Ok(())
}

// Keep the summary within AlwaysDesk's 32,000-byte stdin limit even for
// 50 drags (200 coordinates). LowerExp without a precision round-trips the f64.
fn coordinate(value: f64) -> String {
    if value > 0.0 && value < 1e-6 {
        format!("{value:e}")
    } else {
        value.to_string()
    }
}

impl Preview {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let plan = serde_json::from_slice(bytes).map_err(|_| anyhow!("invalid plan JSON"))?;
        let steps = match plan {
            Plan::Outcome { steps } | Plan::Actions(steps) => steps,
        };
        ensure!(
            (1..=MAX_STEPS_LIMIT as usize).contains(&steps.len()),
            "expected 1 to {MAX_STEPS_LIMIT} actions"
        );

        let mut preview = Self {
            answer: "Preview only, no actions executed.".into(),
            annotations: Vec::new(),
        };
        for (index, Step(step)) in steps.into_iter().enumerate() {
            let number = index + 1;
            let action = parse_plan_action(step)
                .ok_or_else(|| anyhow!("invalid action at step {number}"))?;
            preview.add(number, action)?;
        }
        Ok(preview)
    }

    fn add(&mut self, number: usize, action: Action) -> Result<()> {
        let mut point = |x: f64, y: f64, suffix: &str| -> Result<String> {
            ensure!(
                (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
                "coordinates outside 0..1 at step {number}"
            );
            // VoiceLens takes the top-left corner of the circle's bounding box.
            let origin = |v: f64| (v - DIAMETER / 2.0).clamp(0.0, 1.0 - DIAMETER);
            self.annotations.push(Circle {
                kind: "circle",
                x: origin(x),
                y: origin(y),
                w: DIAMETER,
                h: DIAMETER,
                text: format!("{number}{suffix}"),
            });
            Ok(format!("({}, {})", coordinate(x), coordinate(y)))
        };
        let description = match action {
            Action::Click {
                x,
                y,
                button,
                count,
            } => {
                let names = match button.as_deref() {
                    Some("right") => ["Right click", "Double right click", "Triple right click"],
                    Some("middle") => {
                        ["Middle click", "Double middle click", "Triple middle click"]
                    }
                    _ => ["Left click", "Double click", "Triple click"],
                };
                let name = names[usize::from(count.unwrap_or(1).clamp(1, 3) - 1)];
                format!("{name} at {}", point(x, y, "")?)
            }
            Action::DoubleClick { x, y } => format!("Double click at {}", point(x, y, "")?),
            Action::RightClick { x, y } => format!("Right click at {}", point(x, y, "")?),
            Action::Move { x, y } => format!("Move to {}", point(x, y, "")?),
            Action::Drag { x1, y1, x2, y2 } => format!(
                "Drag from {} to {}",
                point(x1, y1, "a")?,
                point(x2, y2, "b")?
            ),
            Action::Scroll {
                x: Some(x),
                y: Some(y),
                ..
            } => format!("Scroll at {}", point(x, y, "")?),
            Action::Scroll {
                x: None, y: None, ..
            } => "Scroll".into(),
            Action::Scroll { .. } => {
                bail!("scroll requires both coordinates or neither at step {number}")
            }
            Action::Type { .. } => "Type text".into(),
            Action::Key { .. } => "Press key".into(),
            Action::Wait { .. } => "Wait".into(),
            Action::Done { .. } => "Done".into(),
        };
        write!(self.answer, "\n{number}. {description}")?;
        Ok(())
    }

    fn export(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = NamedTempFile::new_in(parent)
            .map_err(|_| anyhow!("cannot create temporary annotations file"))?;
        serde_json::to_writer_pretty(&mut temp, self)
            .map_err(|_| anyhow!("cannot write annotations"))?;
        // Publish only the finished file. No path comparison or check-then-write race:
        // every existing destination, including links to the plan, is refused.
        temp.persist_noclobber(path)
            .map_err(|_| anyhow!("cannot create annotations file; choose a new path"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tiny_coordinates_round_trip_without_losing_digits() {
        for value in [f64::from_bits(1), 1.2345678901234567e-300] {
            assert_eq!(coordinate(value).parse::<f64>().unwrap(), value);
        }
    }

    #[test]
    fn accepts_one_to_fifty_flat_actions_only() {
        let wait = json!({"action":"wait", "seconds":10});
        for count in [1, 50] {
            let steps = vec![wait.clone(); count];
            let preview = Preview::parse(&serde_json::to_vec(&steps).unwrap()).unwrap();
            assert!(preview.answer.ends_with(&format!("\n{count}. Wait")));
            assert!(preview.annotations.is_empty());
        }
        for invalid in [
            json!(null),
            json!({}),
            json!({"steps": []}),
            json!({"steps": wait}),
            json!([{"action": wait}]),
            json!([[wait]]),
            json!(["{\"action\":\"done\"}"]),
            json!(vec![wait; 51]),
        ] {
            assert!(Preview::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
        }
    }

    #[test]
    fn rejects_out_of_bounds_points_and_unpaired_scroll_coordinates() {
        for step in [
            json!({"action":"click", "x":-0.01, "y":0}),
            json!({"action":"double_click", "x":1, "y":1.01}),
            json!({"action":"right_click", "x":2, "y":1}),
            json!({"action":"move", "x":1, "y":-1}),
            json!({"action":"drag", "x1":-1, "y1":0, "x2":1, "y2":1}),
            json!({"action":"drag", "x1":0, "y1":0, "x2":1, "y2":2}),
            json!({"action":"scroll", "dy":1, "x":0, "y":2}),
            json!({"action":"scroll", "dy":1, "x":0}),
            json!({"action":"scroll", "dy":1, "y":0}),
            json!({"action":"scroll", "dy":1, "x":null}),
        ] {
            let bytes = serde_json::to_vec(std::slice::from_ref(&step)).unwrap();
            assert!(Preview::parse(&bytes).is_err(), "accepted {step}");
        }
    }

    #[test]
    fn rejects_incomplete_actions_instead_of_guessing_missing_values() {
        for step in [
            json!({"action":"click", "x":0}),
            json!({"action":"click", "x":1, "y":0, "button":"PRIVATE_BUTTON"}),
            json!({"action":"drag", "x1":0, "y1":0, "x2":1}),
            json!({"action":"scroll", "x":0, "y":1}),
            json!({"action":"type"}),
            json!({"action":"key", "key":""}),
            json!({"action":"wait"}),
            json!({"action":"done"}),
            json!({"action":"done", "summary":42}),
        ] {
            let bytes = serde_json::to_vec(std::slice::from_ref(&step)).unwrap();
            let error = Preview::parse(&bytes)
                .err()
                .unwrap_or_else(|| panic!("accepted {step}"));
            assert!(!format!("{error:#}").contains("PRIVATE"));
        }
    }
}
