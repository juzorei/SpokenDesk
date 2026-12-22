use serde_json::{json, Value};
use std::collections::VecDeque;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const BIN: &str = env!("CARGO_BIN_EXE_spokendesk");

#[derive(Clone)]
struct ScriptedModel {
    responses: Arc<Mutex<VecDeque<Value>>>,
    requests: Arc<Mutex<Vec<RequestLog>>>,
    status: u16,
    error_body: Option<String>,
    calls: Arc<AtomicUsize>,
}

#[derive(Debug, Clone)]
struct RequestLog {
    body: Value,
    authorization: Option<String>,
}

impl ScriptedModel {
    fn new(responses: Vec<Value>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses.into())),
            requests: Arc::new(Mutex::new(Vec::new())),
            status: 200,
            error_body: None,
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn failing(status: u16, body: &str) -> Self {
        Self {
            responses: Arc::new(Mutex::new(VecDeque::new())),
            requests: Arc::new(Mutex::new(Vec::new())),
            status,
            error_body: Some(body.to_string()),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl Respond for ScriptedModel {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        let authorization = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        self.requests.lock().unwrap().push(RequestLog {
            body,
            authorization,
        });
        if self.status != 200 {
            return ResponseTemplate::new(self.status)
                .set_body_string(self.error_body.clone().unwrap_or_default());
        }
        let action = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| json!({"action": "done", "summary": "no scripted response"}));
        let payload = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": action.to_string()
                }
            }]
        });
        ResponseTemplate::new(200).set_body_json(payload)
    }
}

async fn mount_model(server: &MockServer, model: &ScriptedModel) {
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(model.clone())
        .mount(server)
        .await;
}

fn write_test_png(path: &std::path::Path) {
    let image = image::RgbaImage::from_pixel(96, 64, image::Rgba([20, 40, 60, 255]));
    image.save(path).expect("save test png");
}

fn write_test_wav(path: &std::path::Path) {
    let samples = [1i16, -1, 2, -2];
    let mut wav = Vec::new();
    let data_len = (samples.len() * 2) as u32;
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&(16_000u32 * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, wav).expect("write wav");
}

fn run_cli(args: &[String], envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(BIN);
    command.args(args);
    command.env_remove("SPOKENDESK_API_KEY");
    command.env_remove("SPOKENDESK_STT_API_KEY");
    command.env_remove("SPOKENDESK_STT_COMMAND");
    command.env_remove("SPOKENDESK_BASE_URL");
    command.env_remove("SPOKENDESK_MODEL");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run spokendesk")
}

#[tokio::test]
async fn dry_run_executes_scripted_plan_and_emits_json() {
    let server = MockServer::start().await;
    let model = ScriptedModel::new(vec![
        json!({"action": "click", "x": 0.25, "y": 0.5}),
        json!({"action": "type", "text": "hello"}),
        json!({"action": "done", "summary": "All done"}),
    ]);
    mount_model(&server, &model).await;
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("screen.png");
    write_test_png(&image_path);

    let output = run_cli(
        &[
            "do".into(),
            "open settings".into(),
            "--image".into(),
            image_path.display().to_string(),
            "--dry-run".into(),
            "--json".into(),
            "--base-url".into(),
            format!("{}/v1", server.uri()),
            "--model".into(),
            "test-model".into(),
            "--max-steps".into(),
            "5".into(),
            "--api-key-env".into(),
            "SPOKENDESK_TEST_UNSET_KEY".into(),
        ],
        &[],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr: {stderr}");
    let result: Value = serde_json::from_slice(&output.stdout).expect("json result");
    assert_eq!(result["summary"], "All done");
    assert_eq!(result["reached_max_steps"], false);
    assert_eq!(result["cancelled"], false);
    assert_eq!(result["steps"].as_array().unwrap().len(), 3);
    assert_eq!(result["steps"][0]["step"], 1);
    assert_eq!(result["steps"][0]["action"], "click");
    assert_eq!(result["steps"][0]["x"], 0.25);
    assert_eq!(result["steps"][0]["executed"], false);
    assert_eq!(result["steps"][1]["action"], "type");
    assert_eq!(result["steps"][1]["text"], "hello");
    assert_eq!(result["steps"][2]["action"], "done");
    assert!(stderr.contains("[step 1/5] click x=0.250 y=0.500 button=left (dry-run)"));
    assert!(stderr.contains("[step 3/5] done: All done"));

    let requests = model.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].authorization, None);
    assert_eq!(requests[0].body["model"], "test-model");
    let prompt = requests[0].body["messages"][1]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(prompt.contains("TASK: open settings"));
    assert!(prompt.contains("STEP: 1/5"));
    let image_url = requests[0].body["messages"][1]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap();
    assert!(image_url.starts_with("data:image/jpeg;base64,"));
    let second_prompt = requests[1].body["messages"][1]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(second_prompt.contains("click x=0.250 y=0.500 button=left"));
}

#[tokio::test]
async fn sends_api_key_from_named_environment_variable() {
    let server = MockServer::start().await;
    let model = ScriptedModel::new(vec![json!({"action": "done", "summary": "ok"})]);
    mount_model(&server, &model).await;
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("screen.png");
    write_test_png(&image_path);

    let output = run_cli(
        &[
            "do".into(),
            "task".into(),
            "--image".into(),
            image_path.display().to_string(),
            "--dry-run".into(),
            "--json".into(),
            "--base-url".into(),
            format!("{}/v1", server.uri()),
            "--model".into(),
            "test-model".into(),
            "--api-key-env".into(),
            "SPOKENDESK_TEST_API_KEY".into(),
        ],
        &[("SPOKENDESK_TEST_API_KEY", "secret-value")],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = model.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].authorization.as_deref(),
        Some("Bearer secret-value")
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("secret-value"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("secret-value"));
}

#[tokio::test]
async fn stops_at_max_steps() {
    let server = MockServer::start().await;
    let model = ScriptedModel::new(vec![
        json!({"action": "wait", "seconds": 0.01}),
        json!({"action": "wait", "seconds": 0.01}),
        json!({"action": "done", "summary": "should not be reached"}),
    ]);
    mount_model(&server, &model).await;
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("screen.png");
    write_test_png(&image_path);

    let output = run_cli(
        &[
            "do".into(),
            "wait forever".into(),
            "--image".into(),
            image_path.display().to_string(),
            "--dry-run".into(),
            "--json".into(),
            "--base-url".into(),
            format!("{}/v1", server.uri()),
            "--model".into(),
            "test-model".into(),
            "--max-steps".into(),
            "2".into(),
        ],
        &[],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["reached_max_steps"], true);
    assert_eq!(result["steps"].as_array().unwrap().len(), 2);
    assert!(result["summary"]
        .as_str()
        .unwrap()
        .contains("maximum of 2 steps"));
    assert_eq!(model.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn reports_model_api_errors() {
    let server = MockServer::start().await;
    let model = ScriptedModel::failing(500, "upstream exploded");
    mount_model(&server, &model).await;
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("screen.png");
    write_test_png(&image_path);

    let output = run_cli(
        &[
            "do".into(),
            "task".into(),
            "--image".into(),
            image_path.display().to_string(),
            "--dry-run".into(),
            "--base-url".into(),
            format!("{}/v1", server.uri()),
            "--model".into(),
            "test-model".into(),
        ],
        &[],
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("500"), "stderr: {stderr}");
    assert!(stderr.contains("upstream exploded"), "stderr: {stderr}");
}

#[tokio::test]
async fn do_accepts_audio_file_with_command_stt() {
    let server = MockServer::start().await;
    let model = ScriptedModel::new(vec![json!({"action": "done", "summary": "heard it"})]);
    mount_model(&server, &model).await;
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("screen.png");
    let wav_path = dir.path().join("command.wav");
    write_test_png(&image_path);
    write_test_wav(&wav_path);

    let output = run_cli(
        &[
            "do".into(),
            "--audio".into(),
            wav_path.display().to_string(),
            "--image".into(),
            image_path.display().to_string(),
            "--dry-run".into(),
            "--json".into(),
            "--base-url".into(),
            format!("{}/v1", server.uri()),
            "--model".into(),
            "test-model".into(),
            "--stt-command".into(),
            "echo turn on dark mode".into(),
        ],
        &[],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["task"], "turn on dark mode");
    assert_eq!(result["summary"], "heard it");
    let requests = model.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    let prompt = requests[0].body["messages"][1]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(prompt.contains("TASK: turn on dark mode"));
}

#[test]
fn help_and_version_work() {
    let output = run_cli(&["--help".into()], &[]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("Speak or type a task"));
    for subcommand in ["do", "voice", "capture", "transcribe", "devices"] {
        assert!(help.contains(subcommand), "missing {subcommand} in help");
    }
    let output = run_cli(&["--version".into()], &[]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("spokendesk"));
}

#[tokio::test]
async fn missing_image_fails_cleanly() {
    let output = run_cli(
        &[
            "do".into(),
            "task".into(),
            "--image".into(),
            "definitely-missing-image.png".into(),
            "--dry-run".into(),
        ],
        &[],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("failed to open"), "stderr: {stderr}");
}
