use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use serde_json::{Value, json};
use uuid::Uuid;

use super::AgentBackend;

const STDERR_LINES: usize = 20;

#[derive(Debug, Clone)]
pub struct OmpLaunchOptions {
    pub omp_bin: PathBuf,
    pub cwd: Option<PathBuf>,
    pub system_prompt: String,
    pub session_dir: Option<PathBuf>,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub smol: bool,
    pub continue_session: bool,
    pub no_session: bool,
}

#[derive(Debug, Clone)]
pub enum OmpEvent {
    Ready,
    AgentStart,
    AgentEnd,
    TextDelta(String),
    ThoughtDelta(String),
    ToolExecutionStart {
        id: String,
        name: String,
    },
    ToolExecutionEnd {
        id: String,
        name: String,
        is_error: bool,
    },
    HostToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    HostToolCancel {
        target_id: String,
    },
    PromptResult {
        status: String,
        error: Option<String>,
    },
    Ended(String),
    Other(Value),
}

pub fn build_omp_args(opts: &OmpLaunchOptions) -> Vec<String> {
    let mut args = vec![
        "--mode".into(),
        "rpc".into(),
        "--no-extensions".into(),
        "--no-skills".into(),
        "--no-rules".into(),
        "--no-lsp".into(),
        "--no-context-files".into(),
        "--no-title".into(),
        "--no-tools".into(),
    ];
    if !opts.smol {
        args.push("--tools".into());
        args.push("read,grep,glob".into());
    }
    args.push("--system-prompt".into());
    args.push(opts.system_prompt.clone());
    if opts.no_session {
        args.push("--no-session".into());
    } else if let Some(ref dir) = opts.session_dir {
        args.push("--session-dir".into());
        args.push(dir.display().to_string());
    }
    if opts.continue_session {
        args.push("--continue".into());
    }
    if opts.smol {
        args.push("--smol".into());
    }
    if let Some(ref model) = opts.model {
        args.push("--model".into());
        args.push(model.clone());
    }
    if let Some(ref thinking) = opts.thinking {
        args.push("--thinking".into());
        args.push(thinking.clone());
    }
    args
}

/// Zero-Tokio synchronous `omp --mode rpc` NDJSON client (modeled on `tern/app/tern-ask/src/omp.rs`).
pub struct OmpRpc {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<OmpEvent>,
}

impl OmpRpc {
    pub fn spawn(
        opts: &OmpLaunchOptions,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let mut cmd = Command::new(&opts.omp_bin);
        if let Some(ref cwd) = opts.cwd {
            cmd.current_dir(cwd);
        }
        cmd.args(build_omp_args(opts))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("omp child missing stdio pipes"));
        };

        let (tx, rx) = mpsc::channel();
        let (err_tx, err_rx) = mpsc::channel::<VecDeque<String>>();

        thread::Builder::new()
            .name("oku-omp-stderr".into())
            .spawn(move || {
                let mut kept = VecDeque::with_capacity(STDERR_LINES);
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if kept.len() == STDERR_LINES {
                        kept.pop_front();
                    }
                    kept.push_back(line);
                }
                let _ = err_tx.send(kept);
            })?;

        thread::Builder::new()
            .name("oku-omp-stdout".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(trimmed) {
                        Ok(frame) => {
                            let _ = tx.send(parse_frame(frame));
                            wake();
                        }
                        Err(_) => {
                            tracing::warn!(bytes = trimmed.len(), "omp emitted non-JSON line");
                        }
                    }
                }
                let kept = err_rx.recv().unwrap_or_default();
                let reason = kept
                    .back()
                    .cloned()
                    .unwrap_or_else(|| "omp stdout closed".into());
                let _ = tx.send(OmpEvent::Ended(reason));
                wake();
            })?;

        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
        })
    }

    pub fn send_raw(&mut self, frame: &Value) {
        let Some(stdin) = &mut self.stdin else {
            return;
        };
        let mut line = frame.to_string();
        line.push('\n');
        if stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
            .is_err()
        {
            self.stdin = None;
        }
    }

    pub fn set_host_tools(&mut self, tools: &[Value]) {
        self.send_raw(&json!({
            "type": "set_host_tools",
            "tools": tools,
        }));
    }

    pub fn set_event_filter(&mut self) {
        self.send_raw(&json!({
            "type": "set_event_filter",
            "events": [
                "agent_start",
                "agent_end",
                "message_update",
                "message_end",
                "tool_execution_start",
                "tool_execution_end"
            ],
            "messageUpdates": "delta"
        }));
    }
}

impl AgentBackend for OmpRpc {
    fn send_prompt(&mut self, message: &str) -> String {
        let id = Uuid::new_v4().to_string();
        self.send_raw(&json!({
            "type": "prompt",
            "id": id,
            "message": message,
            "streamingBehavior": "followUp"
        }));
        id
    }

    fn send_host_tool_result(&mut self, id: &str, content: &str, details: &Value, is_error: bool) {
        self.send_raw(&json!({
            "type": "host_tool_result",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": content }],
                "details": details
            },
            "isError": is_error
        }));
    }

    fn abort(&mut self) {
        self.send_raw(&json!({ "type": "abort" }));
    }

    fn receiver(&self) -> &Receiver<OmpEvent> {
        &self.rx
    }
}

impl Drop for OmpRpc {
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn parse_frame(frame: Value) -> OmpEvent {
    let kind = frame.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "ready" => OmpEvent::Ready,
        "agent_start" => OmpEvent::AgentStart,
        "agent_end" => OmpEvent::AgentEnd,
        "message_update" => {
            if let Some(ev) = frame.get("assistantMessageEvent") {
                let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
                if ev_type == "text_delta"
                    && let Some(delta) = ev.get("delta").and_then(Value::as_str)
                {
                    return OmpEvent::TextDelta(delta.to_owned());
                }
                if ev_type == "thinking_delta"
                    && let Some(delta) = ev.get("delta").and_then(Value::as_str)
                {
                    return OmpEvent::ThoughtDelta(delta.to_owned());
                }
            }
            OmpEvent::Other(frame)
        }
        "tool_execution_start" => OmpEvent::ToolExecutionStart {
            id: str_field(&frame, "toolCallId"),
            name: str_field(&frame, "toolName"),
        },
        "tool_execution_end" => OmpEvent::ToolExecutionEnd {
            id: str_field(&frame, "toolCallId"),
            name: str_field(&frame, "toolName"),
            is_error: frame.get("isError").and_then(Value::as_bool).unwrap_or(false),
        },
        "host_tool_call" => OmpEvent::HostToolCall {
            id: str_field(&frame, "id"),
            name: str_field(&frame, "name"),
            arguments: frame.get("arguments").cloned().unwrap_or(Value::Null),
        },
        "host_tool_cancel" => OmpEvent::HostToolCancel {
            target_id: str_field(&frame, "targetId"),
        },
        "prompt_result" => OmpEvent::PromptResult {
            status: str_field(&frame, "status"),
            error: frame.get("error").and_then(Value::as_str).map(str::to_owned),
        },
        _ => OmpEvent::Other(frame),
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}
