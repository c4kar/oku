use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::AgentBackend;
use super::trace::{TraceLogger, compact_prompt_digest};

const STDERR_LINES: usize = 20;
const DROP_GRACE: Duration = Duration::from_millis(300);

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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_total: Option<f64>,
}

#[derive(Debug, Clone)]
pub enum OmpEvent {
    Ready,
    AgentStart,
    AgentEnd,
    MessageStart {
        role: String,
        model: Option<String>,
    },
    MessageEnd {
        message_id: String,
        role: String,
        text: String,
        stop_reason: Option<String>,
        error_message: Option<String>,
        usage: Option<TokenUsage>,
    },
    TextStart,
    TextDelta(String),
    TextEnd,
    ThoughtStart,
    ThoughtDelta(String),
    ThoughtEnd,
    ToolExecutionStart {
        id: String,
        name: String,
        intent: Option<String>,
        args: Value,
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
    Response {
        id: String,
        command: String,
        success: bool,
        error: Option<String>,
        data: Value,
    },
    ExtensionUiRequest {
        id: String,
        method: String,
    },
    PromptResult {
        id: String,
        status: String,
        error: Option<String>,
    },
    Ended(String),
    Other(Value),
}

pub fn build_omp_args(opts: &OmpLaunchOptions) -> Vec<String> {
    build_omp_args_with_prompt_arg(opts, &opts.system_prompt)
}

fn build_omp_args_with_prompt_arg(opts: &OmpLaunchOptions, prompt_arg: &str) -> Vec<String> {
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
    args.push(prompt_arg.to_owned());
    if opts.no_session {
        args.push("--no-session".into());
    } else if let Some(ref dir) = opts.session_dir {
        args.push("--session-dir".into());
        args.push(dir.display().to_string());
    }
    if opts.continue_session {
        args.push("--continue".into());
    }
    if let Some(ref model) = opts.model {
        args.push("--model".into());
        args.push(model.clone());
    } else if opts.smol {
        args.push("--model".into());
        args.push("@smol".into());
    }
    if let Some(ref thinking) = opts.thinking {
        args.push("--thinking".into());
        args.push(thinking.clone());
    }
    args
}

/// Zero-Tokio synchronous `omp --mode rpc` NDJSON client (modeled on Tern's `tern-ask` & `tern-carly`).
pub struct OmpRpc {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<OmpEvent>,
    trace: Option<Arc<TraceLogger>>,
}

impl OmpRpc {
    pub fn spawn(
        opts: &OmpLaunchOptions,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        Self::spawn_traced(opts, wake, None)
    }

    pub fn spawn_traced(
        opts: &OmpLaunchOptions,
        wake: impl Fn() + Send + 'static,
        trace: Option<Arc<TraceLogger>>,
    ) -> io::Result<Self> {
        // Prefer writing system prompt to a file inside session_dir (matches tern-carly)
        // to avoid argv length limits while keeping inline fallback when no session_dir exists.
        let prompt_arg = if let Some(ref dir) = opts.session_dir
            && !opts.no_session
            && fs::create_dir_all(dir).is_ok()
        {
            let file = dir.join("system.md");
            if fs::write(&file, &opts.system_prompt).is_ok() {
                file.display().to_string()
            } else {
                opts.system_prompt.clone()
            }
        } else {
            opts.system_prompt.clone()
        };

        let args = build_omp_args_with_prompt_arg(opts, &prompt_arg);
        if let Some(ref tr) = trace {
            let mut payload = compact_prompt_digest(&opts.system_prompt);
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("bin".into(), json!(opts.omp_bin.display().to_string()));
                obj.insert("args".into(), json!(args));
                obj.insert(
                    "cwd".into(),
                    json!(opts.cwd.as_ref().map(|p| p.display().to_string())),
                );
            }
            tr.log(None, 0, "omp_spawn", payload);
        }

        let mut cmd = Command::new(&opts.omp_bin);
        if let Some(ref cwd) = opts.cwd {
            cmd.current_dir(cwd);
        }
        cmd.args(&args)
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
        let trace_err = trace.clone();
        let trace_out = trace.clone();

        thread::Builder::new()
            .name("oku-omp-stderr".into())
            .spawn(move || {
                let mut kept = VecDeque::with_capacity(STDERR_LINES);
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if let Some(ref tr) = trace_err {
                        tr.log(None, 0, "rpc_stderr", json!({ "line": line }));
                    }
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
                let mut saw_ready = false;
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(trimmed) {
                        Ok(frame) => {
                            if frame.get("type").and_then(Value::as_str) == Some("ready") {
                                saw_ready = true;
                            }
                            let raw_for_trace = trace_out.as_ref().map(|_| frame.clone());
                            let ev = parse_frame(frame);
                            if let (Some(tr), Some(raw)) = (&trace_out, raw_for_trace) {
                                tr.log(
                                    None,
                                    0,
                                    "rpc_rx",
                                    json!({
                                        "parsed": event_tag(&ev),
                                        "raw": raw,
                                    }),
                                );
                            }
                            let _ = tx.send(ev);
                            wake();
                        }
                        Err(_) => {
                            tracing::warn!(bytes = trimmed.len(), "omp emitted non-JSON line");
                            if let Some(ref tr) = trace_out {
                                tr.log(
                                    None,
                                    0,
                                    "rpc_non_json",
                                    json!({ "line": trimmed }),
                                );
                            }
                        }
                    }
                }
                let kept = err_rx.recv().unwrap_or_default();
                let reason = format_exit_reason(saw_ready, &kept);
                let _ = tx.send(OmpEvent::Ended(reason));
                wake();
            })?;

        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
            trace,
        })
    }

    pub fn send_raw(&mut self, frame: &Value) {
        if let Some(ref tr) = self.trace {
            tr.log(None, 0, "rpc_tx", frame.clone());
        }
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
        let id = Uuid::new_v4().to_string();
        self.send_raw(&json!({
            "id": id,
            "type": "set_host_tools",
            "tools": tools,
        }));
    }

    pub fn set_event_filter(&mut self) {
        let id = Uuid::new_v4().to_string();
        self.send_raw(&json!({
            "id": id,
            "type": "set_event_filter",
            "events": [
                "agent_start",
                "agent_end",
                "message_start",
                "message_update",
                "message_end",
                "tool_execution_start",
                "tool_execution_end"
            ],
            "messageUpdates": "delta"
        }));
    }

    pub fn get_state(&mut self) -> String {
        let id = Uuid::new_v4().to_string();
        self.send_raw(&json!({
            "id": id,
            "type": "get_state",
        }));
        id
    }

    pub fn send_extension_ui_cancel(&mut self, id: &str) {
        self.send_raw(&json!({
            "type": "extension_ui_response",
            "id": id,
            "cancelled": true,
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

    fn set_host_tools(&mut self, tools: &[Value]) {
        OmpRpc::set_host_tools(self, tools);
    }

    fn set_event_filter(&mut self) {
        OmpRpc::set_event_filter(self);
    }

    fn get_state(&mut self) -> Option<String> {
        Some(OmpRpc::get_state(self))
    }

    fn send_extension_ui_cancel(&mut self, id: &str) {
        OmpRpc::send_extension_ui_cancel(self, id);
    }
}

impl Drop for OmpRpc {
    fn drop(&mut self) {
        // Close stdin first so omp can flush its session and exit cleanly before SIGKILL.
        self.stdin = None;
        let deadline = Instant::now() + DROP_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(15));
                }
                _ => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn parse_frame(frame: Value) -> OmpEvent {
    let kind = frame.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "ready" => OmpEvent::Ready,
        "agent_start" => OmpEvent::AgentStart,
        "agent_end" => {
            let yielded = frame
                .get("yielded")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    frame
                        .get("isTerminal")
                        .and_then(Value::as_bool)
                        .unwrap_or(true)
                });
            if yielded {
                OmpEvent::AgentEnd
            } else {
                OmpEvent::Other(frame)
            }
        }
        "message_start" => {
            let role = frame
                .pointer("/message/role")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let model = frame
                .pointer("/message/model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            OmpEvent::MessageStart { role, model }
        }
        "message_end" => {
            let message_id = str_field(&frame, "messageId");
            let msg = frame.get("message");
            let role = msg
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let text = msg.map(extract_visible_text).unwrap_or_default();
            let stop_reason = msg
                .and_then(|m| m.get("stopReason"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let error_message = msg
                .and_then(|m| m.get("errorMessage"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let usage = msg.and_then(|m| m.get("usage")).and_then(parse_usage);
            OmpEvent::MessageEnd {
                message_id,
                role,
                text,
                stop_reason,
                error_message,
                usage,
            }
        }
        "message_update" => {
            if let Some(ev) = frame.get("assistantMessageEvent") {
                match ev.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_start" => return OmpEvent::TextStart,
                    "text_delta" => {
                        if let Some(delta) = ev.get("delta").and_then(Value::as_str) {
                            return OmpEvent::TextDelta(delta.to_owned());
                        }
                    }
                    "text_end" => return OmpEvent::TextEnd,
                    "thinking_start" => return OmpEvent::ThoughtStart,
                    "thinking_delta" => {
                        if let Some(delta) = ev.get("delta").and_then(Value::as_str) {
                            return OmpEvent::ThoughtDelta(delta.to_owned());
                        }
                    }
                    "thinking_end" => return OmpEvent::ThoughtEnd,
                    _ => {}
                }
            }
            OmpEvent::Other(frame)
        }
        "tool_execution_start" => OmpEvent::ToolExecutionStart {
            id: str_field(&frame, "toolCallId"),
            name: str_field(&frame, "toolName"),
            intent: frame
                .get("intent")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            args: frame.get("args").cloned().unwrap_or(Value::Null),
        },
        "tool_execution_end" => OmpEvent::ToolExecutionEnd {
            id: str_field(&frame, "toolCallId"),
            name: str_field(&frame, "toolName"),
            is_error: frame.get("isError").and_then(Value::as_bool).unwrap_or(false),
        },
        "host_tool_call" => {
            // Production omp sends `toolName`; keep fallback to `name` for legacy fixtures.
            let name = frame
                .get("toolName")
                .or_else(|| frame.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            OmpEvent::HostToolCall {
                id: str_field(&frame, "id"),
                name,
                arguments: frame.get("arguments").cloned().unwrap_or(Value::Null),
            }
        }
        "host_tool_cancel" => OmpEvent::HostToolCancel {
            target_id: str_field(&frame, "targetId"),
        },
        "response" => OmpEvent::Response {
            id: str_field(&frame, "id"),
            command: str_field(&frame, "command"),
            success: frame.get("success").and_then(Value::as_bool).unwrap_or(false),
            error: frame
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned),
            data: frame.get("data").cloned().unwrap_or(Value::Null),
        },
        "extension_ui_request" => OmpEvent::ExtensionUiRequest {
            id: str_field(&frame, "id"),
            method: str_field(&frame, "method"),
        },
        "prompt_result" => {
            let error = frame
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| frame.get("error").and_then(Value::as_str))
                .map(str::to_owned);
            OmpEvent::PromptResult {
                id: str_field(&frame, "id"),
                status: str_field(&frame, "status"),
                error,
            }
        }
        _ => OmpEvent::Other(frame),
    }
}

pub fn format_exit_reason(saw_ready: bool, stderr_lines: &VecDeque<String>) -> String {
    let first_line = stderr_lines
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(|s| s.strip_prefix("Error: ").unwrap_or(s));
    match (saw_ready, first_line) {
        (true, Some(line)) => format!("omp stopped: {line}"),
        (true, None) => "omp stdout closed".into(),
        (false, Some(line)) if looks_like_rejected_flag(line) => {
            format!("omp could not start ({line}); requires omp with RPC mode (`omp update`)")
        }
        (false, Some(line)) => format!("omp could not start: {line}"),
        (false, None) => "omp exited before ready".into(),
    }
}

fn looks_like_rejected_flag(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("unknown")
        && ["flag", "option", "argument"]
            .iter()
            .any(|k| lower.contains(k))
}

fn extract_visible_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn parse_usage(u: &Value) -> Option<TokenUsage> {
    if !u.is_object() {
        return None;
    }
    let u64_of = |keys: &[&str]| -> u64 {
        keys.iter()
            .find_map(|k| u.get(*k).and_then(Value::as_u64))
            .unwrap_or(0)
    };
    let input = u64_of(&["input", "inputTokens", "input_tokens"]);
    let output = u64_of(&["output", "outputTokens", "output_tokens"]);
    let cache_read = u64_of(&["cacheRead", "cache_read_tokens"]);
    let cache_write = u64_of(&["cacheWrite", "cache_write_tokens"]);
    let total = u64_of(&["totalTokens", "total_tokens", "total"]);
    let cost_total = u
        .pointer("/cost/total")
        .or_else(|| u.get("costTotal"))
        .and_then(Value::as_f64);
    Some(TokenUsage {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        total_tokens: if total > 0 { total } else { input + output },
        cost_total,
    })
}

fn event_tag(ev: &OmpEvent) -> &'static str {
    match ev {
        OmpEvent::Ready => "ready",
        OmpEvent::AgentStart => "agent_start",
        OmpEvent::AgentEnd => "agent_end",
        OmpEvent::MessageStart { .. } => "message_start",
        OmpEvent::MessageEnd { .. } => "message_end",
        OmpEvent::TextStart => "text_start",
        OmpEvent::TextDelta(_) => "text_delta",
        OmpEvent::TextEnd => "text_end",
        OmpEvent::ThoughtStart => "thought_start",
        OmpEvent::ThoughtDelta(_) => "thought_delta",
        OmpEvent::ThoughtEnd => "thought_end",
        OmpEvent::ToolExecutionStart { .. } => "tool_execution_start",
        OmpEvent::ToolExecutionEnd { .. } => "tool_execution_end",
        OmpEvent::HostToolCall { .. } => "host_tool_call",
        OmpEvent::HostToolCancel { .. } => "host_tool_cancel",
        OmpEvent::Response { .. } => "response",
        OmpEvent::ExtensionUiRequest { .. } => "extension_ui_request",
        OmpEvent::PromptResult { .. } => "prompt_result",
        OmpEvent::Ended(_) => "ended",
        OmpEvent::Other(_) => "other",
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}
