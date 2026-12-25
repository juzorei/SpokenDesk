use crate::capture::{self, ScreenFrame};
use crate::input::InputExecutor;
use crate::provider::ProviderClient;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

/// One action chosen by the model. Coordinates are normalized to 0..1
/// relative to the screenshot, with (0, 0) at the top-left corner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Click {
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u8>,
    },
    DoubleClick {
        x: f64,
        y: f64,
    },
    RightClick {
        x: f64,
        y: f64,
    },
    Move {
        x: f64,
        y: f64,
    },
    Drag {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Scroll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        dy: f64,
    },
    Type {
        text: String,
    },
    Key {
        key: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    Wait {
        seconds: f64,
    },
    Done {
        summary: String,
    },
}

impl Action {
    pub fn describe(&self) -> String {
        match self {
            Action::Click {
                x,
                y,
                button,
                count,
            } => {
                let button = button.as_deref().unwrap_or("left");
                let count = count.unwrap_or(1);
                if count > 1 {
                    format!("click x={x:.3} y={y:.3} button={button} count={count}")
                } else {
                    format!("click x={x:.3} y={y:.3} button={button}")
                }
            }
            Action::DoubleClick { x, y } => format!("double_click x={x:.3} y={y:.3}"),
            Action::RightClick { x, y } => format!("right_click x={x:.3} y={y:.3}"),
            Action::Move { x, y } => format!("move x={x:.3} y={y:.3}"),
            Action::Drag { x1, y1, x2, y2 } => {
                format!("drag x1={x1:.3} y1={y1:.3} x2={x2:.3} y2={y2:.3}")
            }
            Action::Scroll { x, y, dy } => match (x, y) {
                (Some(x), Some(y)) => format!("scroll x={x:.3} y={y:.3} dy={dy:.2}"),
                _ => format!("scroll dy={dy:.2}"),
            },
            Action::Type { text } => {
                let preview: String = text.chars().take(80).collect();
                let suffix = if text.chars().count() > 80 { "..." } else { "" };
                format!("type {preview:?}{suffix}")
            }
            Action::Key { key, modifiers } => {
                if modifiers.is_empty() {
                    format!("key {key}")
                } else {
                    format!("key {}+{key}", modifiers.join("+"))
                }
            }
            Action::Wait { seconds } => format!("wait {seconds:.2}s"),
            Action::Done { summary } => format!("done: {summary}"),
        }
    }
}

/// Parse a model response into an action. Accepts raw JSON, fenced JSON blocks
/// and JSON embedded in surrounding prose, and normalizes common action aliases.
pub fn parse_action(raw: &str) -> Result<Action> {
    let mut last_error = String::new();
    for candidate in json_candidates(raw) {
        let value: Value = match serde_json::from_str(&candidate) {
            Ok(value) => value,
            Err(err) => {
                last_error = err.to_string();
                continue;
            }
        };
        match parse_action_value(value, ActionSource::Model) {
            Ok(action) => return Ok(action),
            Err(err) => last_error = err,
        }
    }
    if last_error.is_empty() {
        last_error = "response did not contain a JSON object".to_string();
    }
    bail!(
        "could not parse action JSON ({last_error}); response started with: {}",
        raw.chars().take(200).collect::<String>()
    )
}

fn json_candidates(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let mut candidates = Vec::new();
    if !trimmed.is_empty() {
        candidates.push(trimmed.to_string());
    }
    if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        let after = after.strip_prefix("json").unwrap_or(after);
        let after = after.trim_start_matches(['\r', '\n']);
        if let Some(end) = after.find("```") {
            candidates.push(after[..end].trim().to_string());
        }
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end > start {
            candidates.push(trimmed[start..=end].to_string());
        }
    }
    candidates.sort();
    candidates.dedup();
    // Prefer the longest candidate first (normally the complete JSON object).
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.len()));
    candidates
}

fn normalize_action_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

enum ActionSource {
    Model,
    Plan,
}

/// Parse exactly one saved step. Never propagate model parser diagnostics: they
/// can include arbitrary input, even for a malformed field or unknown action.
pub(crate) fn parse_plan_action(value: Value) -> Option<Action> {
    let has_position = value.get("x").is_some() || value.get("y").is_some();
    let action = parse_action_value(value, ActionSource::Plan).ok()?;
    match &action {
        // Serde treats explicit nulls as absent for optional coordinates.
        Action::Scroll {
            x: None, y: None, ..
        } if has_position => None,
        Action::Type { text } if text.is_empty() => None,
        Action::Key { key, .. } if key.is_empty() => None,
        _ => Some(action),
    }
}

fn parse_action_value(
    mut value: Value,
    source: ActionSource,
) -> std::result::Result<Action, String> {
    let Some(map) = value.as_object_mut() else {
        return Err("action must be a JSON object".to_string());
    };
    let action = map
        .get("action")
        .or_else(|| map.get("type"))
        .or_else(|| map.get("name"))
        .and_then(Value::as_str)
        .map(normalize_action_name)
        .ok_or_else(|| "missing string 'action' field".to_string())?;

    match action.as_str() {
        "left_click" => {
            map.insert("action".into(), Value::String("click".into()));
            map.entry("button")
                .or_insert_with(|| Value::String("left".into()));
        }
        "right_click" => {
            map.insert("action".into(), Value::String("click".into()));
            map.insert("button".into(), Value::String("right".into()));
        }
        "middle_click" => {
            map.insert("action".into(), Value::String("click".into()));
            map.insert("button".into(), Value::String("middle".into()));
        }
        "doubleclick" => {
            map.insert("action".into(), Value::String("double_click".into()));
        }
        "move_mouse" | "mouse_move" | "mouse_move_to" => {
            map.insert("action".into(), Value::String("move".into()));
        }
        "drag_mouse" | "mouse_drag" => {
            map.insert("action".into(), Value::String("drag".into()));
        }
        "scroll_wheel" | "mouse_scroll" => {
            map.insert("action".into(), Value::String("scroll".into()));
        }
        "write" | "input_text" | "type_text" | "enter_text" => {
            map.insert("action".into(), Value::String("type".into()));
        }
        "press_key" | "keypress" | "key_press" => {
            map.insert("action".into(), Value::String("key".into()));
        }
        "hotkey" | "shortcut" | "key_combo" | "key_combination" => {
            // The model normalizer discards invalid parts, which can change the key.
            if matches!(source, ActionSource::Plan) {
                if let Some(keys) = map.get("keys") {
                    let keys = keys.as_array().ok_or("invalid hotkey keys")?;
                    if keys.is_empty()
                        || keys
                            .iter()
                            .any(|key| key.as_str().is_none_or(|s| s.trim().is_empty()))
                    {
                        return Err("invalid hotkey keys".into());
                    }
                }
                if let Some(combo) = map.get("key").and_then(Value::as_str) {
                    if combo.split('+').any(|part| part.trim().is_empty()) {
                        return Err("invalid hotkey combination".into());
                    }
                }
            }
            normalize_hotkey(map)?;
            map.insert("action".into(), Value::String("key".into()));
        }
        "sleep" | "delay" => {
            map.insert("action".into(), Value::String("wait".into()));
        }
        "finish" | "complete" | "stop" | "final" | "final_answer" | "answer" => {
            map.insert("action".into(), Value::String("done".into()));
        }
        "click" | "double_click" | "move" | "drag" | "scroll" | "type" | "key" | "wait"
        | "done" => {
            map.insert("action".into(), Value::String(action));
        }
        other => {
            return Err(format!("unsupported action '{other}'"));
        }
    }

    if map.get("action").and_then(Value::as_str) == Some("done") {
        let summary = ["summary", "message", "text", "answer", "result"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|summary| !summary.is_empty())
            .or(match source {
                ActionSource::Model => Some("Task completed."),
                ActionSource::Plan => None,
            })
            .ok_or("done requires a summary")?
            .to_string();
        map.insert("summary".into(), Value::String(summary));
    }
    if map.get("action").and_then(Value::as_str) == Some("click") {
        if let Some(button) = map.get("button").and_then(Value::as_str) {
            let normalized = button.trim().to_ascii_lowercase();
            if !matches!(normalized.as_str(), "left" | "right" | "middle") {
                if matches!(source, ActionSource::Plan) {
                    return Err("invalid click button".into());
                }
                map.insert("button".into(), Value::String("left".into()));
            } else {
                map.insert("button".into(), Value::String(normalized));
            }
        }
        if let Some(clicks) = map.get("clicks") {
            if let Some(count) = clicks.as_u64() {
                map.entry("count").or_insert_with(|| Value::from(count));
            } else if matches!(source, ActionSource::Plan) {
                return Err("invalid click count".into());
            }
        }
    }
    if map.get("action").and_then(Value::as_str) == Some("wait") && map.get("seconds").is_none() {
        if let Some(ms) = map
            .get("milliseconds")
            .or_else(|| map.get("ms"))
            .and_then(Value::as_f64)
        {
            map.insert("seconds".into(), Value::from(ms / 1000.0));
        }
    }

    let action: Action = serde_json::from_value(value).map_err(|err| err.to_string())?;
    validate_action(&action)?;
    Ok(action)
}

fn normalize_hotkey(map: &mut serde_json::Map<String, Value>) -> std::result::Result<(), String> {
    if map.contains_key("key") {
        let combo = map.get("key").and_then(Value::as_str).map(str::to_string);
        if let Some(combo) = combo {
            if combo.contains('+') {
                let parts: Vec<&str> = combo
                    .split('+')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .collect();
                if let Some((key, modifiers)) = parts.split_last() {
                    map.insert("key".into(), Value::String((*key).to_string()));
                    let modifiers: Vec<Value> = modifiers
                        .iter()
                        .map(|modifier| Value::String((*modifier).to_ascii_lowercase()))
                        .collect();
                    map.entry("modifiers").or_insert(Value::Array(modifiers));
                }
            }
        }
        return Ok(());
    }
    let keys = map
        .get("keys")
        .and_then(Value::as_array)
        .ok_or_else(|| "hotkey requires 'key' or 'keys'".to_string())?;
    let parts: Vec<String> = keys
        .iter()
        .filter_map(Value::as_str)
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    let Some((key, modifiers)) = parts.split_last() else {
        return Err("hotkey requires at least one key".to_string());
    };
    map.insert("key".into(), Value::String(key.clone()));
    let modifiers: Vec<Value> = modifiers
        .iter()
        .map(|modifier| Value::String(modifier.to_ascii_lowercase()))
        .collect();
    map.entry("modifiers").or_insert(Value::Array(modifiers));
    Ok(())
}

fn validate_action(action: &Action) -> std::result::Result<(), String> {
    let finite = |value: f64, name: &str| -> std::result::Result<(), String> {
        if value.is_finite() {
            Ok(())
        } else {
            Err(format!("coordinate '{name}' must be a finite number"))
        }
    };
    match action {
        Action::Click { x, y, .. }
        | Action::DoubleClick { x, y }
        | Action::RightClick { x, y }
        | Action::Move { x, y } => {
            finite(*x, "x")?;
            finite(*y, "y")?;
        }
        Action::Drag { x1, y1, x2, y2 } => {
            finite(*x1, "x1")?;
            finite(*y1, "y1")?;
            finite(*x2, "x2")?;
            finite(*y2, "y2")?;
        }
        Action::Scroll { x, y, dy } => {
            if let Some(x) = x {
                finite(*x, "x")?;
            }
            if let Some(y) = y {
                finite(*y, "y")?;
            }
            finite(*dy, "dy")?;
        }
        Action::Wait { seconds } => finite(*seconds, "seconds")?,
        Action::Type { .. } | Action::Key { .. } | Action::Done { .. } => {}
    }
    Ok(())
}

/// Source of screenshots for the agent loop.
pub trait ScreenSource {
    fn next_frame(&mut self) -> Result<ScreenFrame>;
}

/// Captures the selected monitor on each step.
pub struct LiveScreen {
    pub monitor: usize,
    pub max_width: u32,
}

impl ScreenSource for LiveScreen {
    fn next_frame(&mut self) -> Result<ScreenFrame> {
        capture::capture_frame(self.monitor, self.max_width)
    }
}

/// Replays one static image for every step (offline tests and debugging).
pub struct StaticScreen {
    frame: ScreenFrame,
}

impl StaticScreen {
    pub fn load(path: &Path, max_width: u32) -> Result<Self> {
        Ok(Self {
            frame: capture::load_frame_from_path(path, max_width)?,
        })
    }
}

impl ScreenSource for StaticScreen {
    fn next_frame(&mut self) -> Result<ScreenFrame> {
        Ok(self.frame.clone())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AgentOptions {
    pub max_steps: u8,
    pub dry_run: bool,
    pub confirm: bool,
}

#[derive(Debug)]
pub struct StepRecord {
    pub step: u8,
    pub action: Action,
    pub executed: bool,
}

impl Serialize for StepRecord {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let action = serde_json::to_value(&self.action).map_err(serde::ser::Error::custom)?;
        let action_map = action.as_object();
        let mut map =
            serializer.serialize_map(Some(2 + action_map.map(|map| map.len()).unwrap_or(0)))?;
        map.serialize_entry("step", &self.step)?;
        map.serialize_entry("executed", &self.executed)?;
        if let Some(action_map) = action_map {
            for (key, value) in action_map {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

#[derive(Debug, Serialize)]
pub struct AgentOutcome {
    pub task: String,
    pub summary: String,
    pub steps: Vec<StepRecord>,
    pub reached_max_steps: bool,
    pub cancelled: bool,
}

/// Run the observe-plan-act loop until the model returns `done`, the step
/// limit is reached, or the user cancels a confirmation prompt.
pub async fn run_agent(
    task: &str,
    options: &AgentOptions,
    provider: &ProviderClient,
    screen: &mut dyn ScreenSource,
    executor: &mut dyn InputExecutor,
    mut on_step: impl FnMut(&StepRecord),
) -> Result<AgentOutcome> {
    let task = task.trim();
    if task.is_empty() {
        bail!("task must not be empty");
    }
    let max_steps = options.max_steps.max(1);
    let mut history: Vec<String> = Vec::new();
    let mut steps: Vec<StepRecord> = Vec::new();

    for step in 1..=max_steps {
        let frame = screen
            .next_frame()
            .with_context(|| format!("failed to capture the screen before step {step}"))?;
        let desktop = if options.dry_run {
            None
        } else {
            Some(
                frame
                    .desktop
                    .context("no reliable monitor geometry; use --dry-run to plan without input")?,
            )
        };
        let action = provider
            .next_action(task, step, max_steps, &history, &frame)
            .await
            .with_context(|| format!("model request failed at step {step}"))?;

        if let Action::Done { summary } = &action {
            let summary = if summary.trim().is_empty() {
                "Task completed.".to_string()
            } else {
                summary.trim().to_string()
            };
            let record = StepRecord {
                step,
                action,
                executed: false,
            };
            on_step(&record);
            steps.push(record);
            return Ok(AgentOutcome {
                task: task.to_string(),
                summary,
                steps,
                reached_max_steps: false,
                cancelled: false,
            });
        }

        if options.confirm && !options.dry_run && !confirm_action(&action)? {
            let record = StepRecord {
                step,
                action,
                executed: false,
            };
            on_step(&record);
            steps.push(record);
            return Ok(AgentOutcome {
                task: task.to_string(),
                summary: "Cancelled by user.".to_string(),
                steps,
                reached_max_steps: false,
                cancelled: true,
            });
        }

        if let Some(desktop) = desktop {
            match &action {
                Action::Wait { seconds } => {
                    let seconds = seconds.clamp(0.0, 10.0);
                    tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
                }
                _ => executor
                    .execute(&action, &desktop)
                    .with_context(|| format!("failed to execute action at step {step}"))?,
            }
        }

        let record = StepRecord {
            step,
            action,
            executed: !options.dry_run,
        };
        history.push(record.action.describe());
        on_step(&record);
        steps.push(record);
    }

    Ok(AgentOutcome {
        task: task.to_string(),
        summary: format!("Reached the maximum of {max_steps} steps without finishing the task."),
        steps,
        reached_max_steps: true,
        cancelled: false,
    })
}

fn confirm_action(action: &Action) -> Result<bool> {
    eprint!("Execute {}? [y/N] ", action.describe());
    io::stderr().flush().ok();
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line)?;
    if read == 0 {
        return Ok(false);
    }
    let answer = line.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_plain_and_fenced_actions() {
        let action = parse_action(r#"{"action":"click","x":0.25,"y":0.5}"#).unwrap();
        assert_eq!(
            action,
            Action::Click {
                x: 0.25,
                y: 0.5,
                button: None,
                count: None
            }
        );

        let fenced = "```json\n{\"action\":\"type\",\"text\":\"hello\"}\n```";
        assert_eq!(
            parse_action(fenced).unwrap(),
            Action::Type {
                text: "hello".to_string()
            }
        );

        let prose = r#"I will click the button: {"action":"click","x":0.1,"y":0.2} done."#;
        assert!(matches!(parse_action(prose).unwrap(), Action::Click { .. }));
    }

    #[test]
    fn normalizes_action_aliases() {
        assert_eq!(
            parse_action(r#"{"action":"right_click","x":0.2,"y":0.3}"#).unwrap(),
            Action::Click {
                x: 0.2,
                y: 0.3,
                button: Some("right".into()),
                count: None
            }
        );
        assert_eq!(
            parse_action(r#"{"action":"doubleclick","x":0.2,"y":0.3}"#).unwrap(),
            Action::DoubleClick { x: 0.2, y: 0.3 }
        );
        assert_eq!(
            parse_action(r#"{"action":"write","text":"abc"}"#).unwrap(),
            Action::Type {
                text: "abc".to_string()
            }
        );
        assert_eq!(
            parse_action(r#"{"action":"finish","message":"all set"}"#).unwrap(),
            Action::Done {
                summary: "all set".to_string()
            }
        );
        assert!(matches!(
            parse_action(r#"{"action":"click","x":0.5,"y":0.5,"button":"weird"}"#).unwrap(),
            Action::Click {
                button: Some(button),
                ..
            } if button == "left"
        ));
    }

    #[test]
    fn normalizes_hotkeys_and_waits() {
        assert_eq!(
            parse_action(r#"{"action":"hotkey","keys":["ctrl","shift","t"]}"#).unwrap(),
            Action::Key {
                key: "t".to_string(),
                modifiers: vec!["ctrl".to_string(), "shift".to_string()]
            }
        );
        assert_eq!(
            parse_action(r#"{"action":"hotkey","key":"alt+Tab"}"#).unwrap(),
            Action::Key {
                key: "Tab".to_string(),
                modifiers: vec!["alt".to_string()]
            }
        );
        assert_eq!(
            parse_action(r#"{"action":"sleep","milliseconds":500}"#).unwrap(),
            Action::Wait { seconds: 0.5 }
        );
    }

    #[test]
    fn malformed_aliases_are_tolerated_only_in_model_responses() {
        for part in [json!(null), json!(42), json!(""), json!("   ")] {
            let hotkey = json!({"action":"hotkey", "keys":["ctrl", part]});
            assert_eq!(
                parse_action(&hotkey.to_string()).unwrap(),
                Action::Key {
                    key: "ctrl".into(),
                    modifiers: vec![]
                }
            );
            assert!(parse_plan_action(hotkey).is_none());
        }
        for combo in ["ctrl+", "+a", "ctrl+ +a", "ctrl++a", " "] {
            let hotkey = json!({"action":"hotkey", "key":combo});
            assert!(parse_action(&hotkey.to_string()).is_ok());
            assert!(parse_plan_action(hotkey).is_none());
        }
        for count in [json!(-1), json!("2")] {
            let click = json!({"action":"click", "x":0, "y":1, "clicks":count});
            assert!(matches!(
                parse_action(&click.to_string()).unwrap(),
                Action::Click { count: None, .. }
            ));
            assert!(parse_plan_action(click).is_none());
        }
    }

    #[test]
    fn rejects_invalid_actions() {
        assert!(parse_action("not json").is_err());
        assert!(parse_action(r#"{"action":"fly"}"#).is_err());
        assert!(parse_action(r#"{"action":"click","x":0.1}"#).is_err());
        assert!(parse_action(r#"{"action":"click","x":"0.1","y":0.2}"#).is_err());
        assert!(parse_action("").is_err());
    }

    #[test]
    fn serializes_step_records_with_flattened_action() {
        let record = StepRecord {
            step: 2,
            action: Action::Click {
                x: 0.5,
                y: 0.25,
                button: Some("left".into()),
                count: None,
            },
            executed: true,
        };
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(
            value,
            json!({
                "step": 2,
                "executed": true,
                "action": "click",
                "x": 0.5,
                "y": 0.25,
                "button": "left"
            })
        );
    }

    #[test]
    fn describes_actions_for_logs() {
        assert_eq!(
            Action::DoubleClick { x: 0.5, y: 0.25 }.describe(),
            "double_click x=0.500 y=0.250"
        );
        assert_eq!(
            Action::Key {
                key: "c".into(),
                modifiers: vec!["ctrl".into()]
            }
            .describe(),
            "key ctrl+c"
        );
    }
}
