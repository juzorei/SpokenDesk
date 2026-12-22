use crate::agent::{parse_action, Action};
use crate::capture::ScreenFrame;
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use std::time::Duration;

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub const DEFAULT_MODEL: &str = "qwen2.5vl:7b";
pub const DEFAULT_API_KEY_ENV: &str = "SPOKENDESK_API_KEY";
const MAX_ERROR_SNIPPET_CHARS: usize = 500;

pub const SYSTEM_PROMPT: &str = "You are SpokenDesk, a desktop automation agent controlling a Windows or Linux computer. You receive one screenshot per step and must choose exactly one next action. Return ONLY a single JSON object, with no markdown fences and no prose.\n\nCoordinates x and y are normalized floats from 0 to 1 relative to the screenshot: (0,0) is the top-left corner and (1,1) is the bottom-right corner.\n\nAllowed actions and exact fields:\n- {\"action\":\"click\",\"x\":0.5,\"y\":0.5,\"button\":\"left\"|\"right\"|\"middle\",\"count\":1}\n- {\"action\":\"double_click\",\"x\":0.5,\"y\":0.5}\n- {\"action\":\"right_click\",\"x\":0.5,\"y\":0.5}\n- {\"action\":\"move\",\"x\":0.5,\"y\":0.5}\n- {\"action\":\"drag\",\"x1\":0.2,\"y1\":0.2,\"x2\":0.5,\"y2\":0.5}\n- {\"action\":\"scroll\",\"x\":0.5,\"y\":0.5,\"dy\":3}  (dy positive scrolls down, negative scrolls up; x and y are optional)\n- {\"action\":\"type\",\"text\":\"text to type\"}\n- {\"action\":\"key\",\"key\":\"Enter\",\"modifiers\":[\"ctrl\",\"shift\"]}  (modifiers are optional)\n- {\"action\":\"wait\",\"seconds\":1.0}\n- {\"action\":\"done\",\"summary\":\"short description of the result or blocker\"}\n\nRules:\n1. Inspect the screenshot carefully and compute coordinates for the element you want to interact with. Be precise.\n2. Perform one step at a time. After opening a window, launching an app, switching pages, or submitting a form, usually wait 0.5 to 2 seconds or take another screenshot before typing or clicking further.\n3. Prefer keyboard shortcuts and built-in search boxes over long sequences of clicks.\n4. If an action did not have the expected effect, try a different approach instead of repeating it more than twice.\n5. Never enter passwords, API keys, or other secrets unless the user explicitly provided them in the task.\n6. When the task is complete, call done with a concise summary. If you cannot make progress, call done and explain what blocked you.\n7. Always respond with valid JSON matching one of the schemas above.";

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub base_url: String,
    pub model: String,
    pub timeout_secs: u64,
    pub api_key_env: String,
}

pub struct ProviderClient {
    config: ProviderConfig,
    client: reqwest::Client,
    api_key: Option<String>,
}

impl ProviderClient {
    pub fn new(config: ProviderConfig) -> Result<Self> {
        let api_key = env_non_empty(&config.api_key_env);
        let client = reqwest::Client::builder()
            .user_agent(concat!("spokendesk/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(config.timeout_secs.max(1)))
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self {
            config,
            client,
            api_key,
        })
    }

    pub async fn next_action(
        &self,
        task: &str,
        step: u8,
        max_steps: u8,
        history: &[String],
        frame: &ScreenFrame,
    ) -> Result<Action> {
        let url = chat_completions_url(&self.config.base_url);
        let payload = build_chat_payload(&self.config.model, task, step, max_steps, history, frame);
        let mut request = self.client.post(&url).json(&payload);
        if let Some(api_key) = &self.api_key {
            request = request.bearer_auth(api_key);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("request to {url} failed"))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("model API error {status}: {}", error_snippet(&body));
        }
        let value: Value =
            serde_json::from_str(&body).context("model API returned invalid JSON")?;
        let content = extract_message_content(&value)
            .ok_or_else(|| anyhow!("model response did not contain message content"))?;
        parse_action(&content).with_context(|| {
            format!(
                "model returned an invalid action ({})",
                error_snippet(&content)
            )
        })
    }
}

/// Endpoint for an OpenAI-compatible chat completions API. The configured base
/// URL is expected to be the API root (for example `http://host:11434/v1`); a
/// full `/chat/completions` URL is also accepted.
pub fn chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

pub fn build_user_prompt(
    task: &str,
    step: u8,
    max_steps: u8,
    history: &[String],
    frame: &ScreenFrame,
) -> String {
    let history_text = if history.is_empty() {
        "- none".to_string()
    } else {
        history
            .iter()
            .enumerate()
            .map(|(index, item)| format!("{}. {item}", index + 1))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "TASK: {task}\nSTEP: {step}/{max_steps}\nSCREEN: {}x{} pixels (coordinates are normalized 0..1)\nPREVIOUS ACTIONS:\n{history_text}\nChoose the next single action as JSON.",
        frame.screen_width, frame.screen_height
    )
}

pub fn build_chat_payload(
    model: &str,
    task: &str,
    step: u8,
    max_steps: u8,
    history: &[String],
    frame: &ScreenFrame,
) -> Value {
    let image_b64 = STANDARD.encode(&frame.bytes);
    let data_url = format!("data:{};base64,{image_b64}", frame.mime);
    let prompt = build_user_prompt(task, step, max_steps, history, frame);
    json!({
        "model": model,
        "temperature": 0,
        "messages": [
            {
                "role": "system",
                "content": SYSTEM_PROMPT
            },
            {
                "role": "user",
                "content": [
                    { "type": "text", "text": prompt },
                    { "type": "image_url", "image_url": { "url": data_url } }
                ]
            }
        ]
    })
}

pub fn extract_message_content(value: &Value) -> Option<String> {
    let content = value
        .get("choices")?
        .get(0)?
        .get("message")?
        .get("content")?;
    extract_content_value(content)
}

fn extract_content_value(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    if let Some(parts) = content.as_array() {
        let mut out = String::new();
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                out.push_str(text);
            }
        }
        if !out.is_empty() {
            return Some(out);
        }
    }
    None
}

fn error_snippet(body: &str) -> String {
    let cleaned = body.trim();
    cleaned.chars().take(MAX_ERROR_SNIPPET_CHARS).collect()
}

fn env_non_empty(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> ScreenFrame {
        ScreenFrame {
            bytes: b"jpeg-bytes".to_vec(),
            mime: "image/jpeg",
            origin_x: 0,
            origin_y: 0,
            screen_width: 1920,
            screen_height: 1080,
        }
    }

    #[test]
    fn builds_chat_completions_url() {
        assert_eq!(
            chat_completions_url("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.example.com/v1/"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn builds_payload_with_image_data_url_and_history() {
        let history = vec!["click x=0.500 y=0.250 button=left".to_string()];
        let payload = build_chat_payload("test-model", "open settings", 2, 15, &history, &frame());
        assert_eq!(payload["model"], "test-model");
        assert_eq!(payload["messages"][0]["role"], "system");
        let content = &payload["messages"][1]["content"];
        let prompt = content[0]["text"].as_str().unwrap();
        assert!(prompt.contains("TASK: open settings"));
        assert!(prompt.contains("STEP: 2/15"));
        assert!(prompt.contains("click x=0.500"));
        assert!(prompt.contains("1920x1080"));
        let image_url = content[1]["image_url"]["url"].as_str().unwrap();
        assert!(image_url.starts_with("data:image/jpeg;base64,"));
        assert!(image_url.len() > "data:image/jpeg;base64,".len());
    }

    #[test]
    fn handles_empty_history() {
        let prompt = build_user_prompt("task", 1, 5, &[], &frame());
        assert!(prompt.contains("- none"));
    }

    #[test]
    fn extracts_content_strings_and_parts() {
        let string_content = json!({"choices":[{"message":{"content":"hello"}}]});
        assert_eq!(
            extract_message_content(&string_content).as_deref(),
            Some("hello")
        );
        let parts = json!({"choices":[{"message":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}}]});
        assert_eq!(extract_message_content(&parts).as_deref(), Some("ab"));
        let missing = json!({"choices":[]});
        assert!(extract_message_content(&missing).is_none());
    }

    #[test]
    fn truncates_error_snippets() {
        let long = "x".repeat(600);
        let snippet = error_snippet(&long);
        assert_eq!(snippet.chars().count(), MAX_ERROR_SNIPPET_CHARS);
    }
}
