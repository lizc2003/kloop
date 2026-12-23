use std::io::BufRead as _;
use std::io::BufReader;
use std::io::Read as _;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "kloop-mock-hermetic-integration-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("home/.kloop")).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn send(stdin: &mut impl Write, value: &Value) {
    writeln!(stdin, "{value}").unwrap();
    stdin.flush().unwrap();
}

fn recv(receiver: &mpsc::Receiver<String>, seen: &mut Vec<Value>) -> Value {
    let line = receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("timed out waiting for a server line");
    let value: Value = serde_json::from_str(&line).expect("server line must be JSON");
    seen.push(value.clone());
    value
}

fn recv_until(
    receiver: &mpsc::Receiver<String>,
    seen: &mut Vec<Value>,
    mut pred: impl FnMut(&Value) -> bool,
) -> Value {
    loop {
        let value = recv(receiver, seen);
        if pred(&value) {
            return value;
        }
    }
}

#[test]
fn mock_ignores_home_config_and_runtime_environment() {
    let root = TestDir::new();
    std::fs::write(
        root.0.join("home/.kloop/config.toml"),
        "this is intentionally invalid = [\n",
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_kloop"))
        .args(["app-server", "--mock"])
        .current_dir(&root.0)
        .env_clear()
        .env("HOME", root.0.join("home"))
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("KLOOP_PROVIDER", "invalid-provider")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();

    send(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocol_version": "1.0", "capabilities": {}}
        }),
    );
    let response = recv_until(&receiver, &mut seen, |m| m["id"] == 1);
    assert!(
        response.get("error").is_none(),
        "initialize failed: {response}"
    );

    send(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "config/read", "params": {}}),
    );
    let response = recv_until(&receiver, &mut seen, |m| m["id"] == 2);
    assert!(
        response.get("error").is_none(),
        "config/read failed: {response}"
    );

    send(
        &mut stdin,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "thread/start", "params": {}}),
    );
    let response = recv_until(&receiver, &mut seen, |m| m["id"] == 3);
    assert!(
        response.get("error").is_none(),
        "thread/start failed: {response}"
    );
    let thread_id = response["result"]["thread"]["id"]
        .as_str()
        .expect("thread/start must return a thread id")
        .to_string();

    send(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0", "id": 4, "method": "turn/start",
            "params": {"thread_id": thread_id, "input": "run the demo"}
        }),
    );
    let mut answered = false;
    let mut completed = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !answered || completed.is_none() {
        assert!(
            Instant::now() < deadline,
            "mock turn did not finish: {seen:?}"
        );
        let message = recv(&receiver, &mut seen);
        if message["id"] == 4 {
            assert!(
                message.get("error").is_none(),
                "turn/start failed: {message}"
            );
            answered = true;
        }
        if message["method"] == "turn/completed" {
            completed = Some(message);
        }
    }
    let completed = completed.unwrap();
    assert_eq!(completed["params"]["turn"]["status"], "completed");
    let wire = serde_json::to_string(&seen).unwrap();
    assert!(
        wire.contains("Demo complete:"),
        "mock turn did not run the demo script: {wire}"
    );
    assert!(!wire.contains("mock exhausted"), "{wire}");
    assert!(!wire.contains("SENTINEL-FALLBACK"), "{wire}");

    drop(stdin);
    let status = child.wait().unwrap();
    reader.join().unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "mock server failed: {stderr}");
}
