//! Local authenticated HTTP JSON-RPC bridge on `127.0.0.1` so `terminos` and its
//! subagents can spawn, inspect, navigate, and automate TerminOS Browser safely.

use browser_ui::AgentUiCommand;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentBridgeDescriptor {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub url: String,
}

pub struct AgentBridgeGuard {
    descriptor_path: PathBuf,
}

impl Drop for AgentBridgeGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.descriptor_path);
    }
}

pub fn spawn_local_agent_bridge(
    data_dir: &Path,
    cmd_tx: mpsc::Sender<AgentUiCommand>,
) -> std::io::Result<(AgentBridgeDescriptor, AgentBridgeGuard)> {
    std::fs::create_dir_all(data_dir)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();

    let mut token_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut token_bytes);
    let token = hex::encode(token_bytes);

    let descriptor = AgentBridgeDescriptor {
        port,
        token: token.clone(),
        pid: std::process::id(),
        url: format!("http://127.0.0.1:{port}"),
    };

    let descriptor_path = data_dir.join("agent_bridge.json");
    let json_bytes = serde_json::to_vec_pretty(&descriptor).map_err(std::io::Error::other)?;
    std::fs::write(&descriptor_path, json_bytes)?;

    let expected_token = Arc::new(token);
    std::thread::Builder::new()
        .name("terminos-agent-bridge".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx = cmd_tx.clone();
                let tok = Arc::clone(&expected_token);
                std::thread::spawn(move || {
                    let _ = handle_connection(stream, &tok, tx);
                });
            }
        })?;

    Ok((descriptor, AgentBridgeGuard { descriptor_path }))
}

fn handle_connection(
    mut stream: TcpStream,
    expected_token: &str,
    cmd_tx: mpsc::Sender<AgentUiCommand>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_json(&mut stream, 400, &json!({ "error": "Malformed HTTP request" }));
    }
    let method = parts[0];
    let path = parts[1].split('?').next().unwrap_or(parts[1]);

    let mut content_len: usize = 0;
    let mut auth_header: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth_header = Some(v.trim().to_string());
            }
        }
    }

    // Constant-time Bearer token check (strictly loopback + token-gated)
    let presented = auth_header
        .as_deref()
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    if !constant_time_eq(presented.as_bytes(), expected_token.as_bytes()) {
        return write_json(&mut stream, 401, &json!({ "error": "Unauthorized" }));
    }

    if content_len > 256 * 1024 {
        return write_json(&mut stream, 413, &json!({ "error": "Payload too large" }));
    }

    let mut body_bytes = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body_bytes)?;
    }
    let body_json: Value = if body_bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body_bytes).unwrap_or(Value::Null)
    };

    let response = dispatch_route(method, path, &body_json, &cmd_tx);
    write_json(&mut stream, 200, &response)
}

fn dispatch_route(
    method: &str,
    path: &str,
    body: &Value,
    cmd_tx: &mpsc::Sender<AgentUiCommand>,
) -> Value {
    match (method, path) {
        ("GET", "/health") => json!({ "ok": true, "pid": std::process::id(), "app": "terminos-browser" }),
        ("GET", "/dom") => {
            let (tx, rx) = mpsc::channel();
            if cmd_tx.send(AgentUiCommand::GetDomSnapshot { reply: tx }).is_err() {
                return json!({ "ok": false, "error": "UI channel closed" });
            }
            match rx.recv_timeout(Duration::from_secs(4)) {
                Ok(Ok(snap)) => json!({ "ok": true, "snapshot": snap }),
                Ok(Err(e)) => json!({ "ok": false, "error": e }),
                Err(_) => json!({ "ok": false, "error": "UI timeout" }),
            }
        }
        ("GET", "/tabs") => {
            let (tx, rx) = mpsc::channel();
            if cmd_tx.send(AgentUiCommand::ListTabs { reply: tx }).is_err() {
                return json!({ "ok": false, "error": "UI channel closed" });
            }
            match rx.recv_timeout(Duration::from_secs(4)) {
                Ok(tabs) => json!({ "ok": true, "tabs": tabs }),
                Err(_) => json!({ "ok": false, "error": "UI timeout" }),
            }
        }
        ("POST", "/navigate") => {
            let url = body["url"].as_str().unwrap_or("terminos://home").to_string();
            let (tx, rx) = mpsc::channel();
            if cmd_tx.send(AgentUiCommand::Navigate { url, reply: tx }).is_err() {
                return json!({ "ok": false, "error": "UI channel closed" });
            }
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/back") => {
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::Back { reply: tx });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/forward") => {
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::Forward { reply: tx });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/reload") => {
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::Reload { reply: tx });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/click") => {
            let target = body["target"].as_str().unwrap_or("").to_string();
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::Click { target, reply: tx });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/type") => {
            let target = body["target"].as_str().unwrap_or("").to_string();
            let text = body["text"].as_str().unwrap_or("").to_string();
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::TypeText {
                node_key_or_hint: target,
                text,
                reply: tx,
            });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/eval") => {
            let expression = body["expression"].as_str().unwrap_or("undefined").to_string();
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::EvalJs {
                expression,
                reply: tx,
            });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/tabs/new") => {
            let url = body["url"].as_str().unwrap_or("terminos://home").to_string();
            let activate = body["activate"].as_bool().unwrap_or(true);
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::NewTab {
                url,
                activate,
                reply: tx,
            });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/tabs/switch") => {
            let tab_id = body["tab_id"].as_u64().unwrap_or(1);
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::SwitchTab { tab_id, reply: tx });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        ("POST", "/tabs/hibernate") => {
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(AgentUiCommand::HibernateInactive { reply: tx });
            rx.recv_timeout(Duration::from_secs(4))
                .unwrap_or_else(|_| json!({ "ok": false, "error": "UI timeout" }))
        }
        _ => json!({ "ok": false, "error": format!("Unknown route: {method} {path}") }),
    }
}

fn write_json(stream: &mut TcpStream, status: u16, payload: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(payload).map_err(std::io::Error::other)?;
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
