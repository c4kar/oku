use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::Phase;

/// Single JSONL record emitted by [`TraceLogger`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceRecord {
    pub seq: u64,
    pub ts_ms: u64,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub turn_id: u64,
    pub kind: String,
    pub payload: Value,
}

/// Zero-overhead-when-disabled structured JSONL trace logger for inspecting and replaying Oku turns.
pub struct TraceLogger {
    path: PathBuf,
    session_id: String,
    seq: AtomicU64,
    writer: Mutex<BufWriter<File>>,
}

impl TraceLogger {
    pub fn open(path: &Path, session_id: &str) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            session_id: session_id.to_owned(),
            seq: AtomicU64::new(0),
            writer: Mutex::new(BufWriter::new(file)),
        })
    }

    pub fn from_optional_path(
        path: Option<&Path>,
        session_id: &str,
    ) -> io::Result<Option<Arc<Self>>> {
        match path {
            Some(p) => Ok(Some(Arc::new(Self::open(p, session_id)?))),
            None => Ok(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn log(&self, phase: Option<Phase>, turn_id: u64, kind: &str, payload: Value) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let record = TraceRecord {
            seq,
            ts_ms,
            session_id: self.session_id.clone(),
            phase: phase.map(|p| p.as_str().to_owned()),
            turn_id,
            kind: kind.to_owned(),
            payload,
        };
        if let Ok(line) = serde_json::to_string(&record)
            && let Ok(mut guard) = self.writer.lock()
        {
            let _ = writeln!(guard, "{line}");
            let _ = guard.flush();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceAnomaly {
    pub seq: u64,
    pub code: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceReport {
    pub path: String,
    pub total_records: usize,
    pub malformed_lines: usize,
    pub session_ids: Vec<String>,
    pub phases_seen: Vec<String>,
    pub event_counts: BTreeMap<String, usize>,
    pub tools_dispatched: Vec<String>,
    pub anomalies: Vec<TraceAnomaly>,
    pub timeline: Vec<String>,
}

/// Reads all valid [`TraceRecord`] entries from a JSONL trace file.
pub fn load_trace_records(path: &Path) -> io::Result<(Vec<TraceRecord>, usize)> {
    let file = File::open(path)?;
    let mut records = Vec::new();
    let mut malformed = 0usize;
    for line in BufReader::new(file).lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<TraceRecord>(trimmed) {
            Ok(rec) => records.push(rec),
            Err(_) => malformed += 1,
        }
    }
    Ok((records, malformed))
}

/// Extracts raw `rpc_rx` frames from a JSONL trace for deterministic replay tests.
pub fn load_rpc_rx_frames(path: &Path) -> io::Result<Vec<Value>> {
    let (records, _) = load_trace_records(path)?;
    Ok(records
        .into_iter()
        .filter(|r| r.kind == "rpc_rx")
        .filter_map(|r| r.payload.get("raw").cloned().or(Some(r.payload)))
        .collect())
}

/// Inspects a JSONL trace file and flags protocol, tool, persistence, or state anomalies.
pub fn inspect_trace_file(path: &Path) -> io::Result<TraceReport> {
    let (records, malformed_lines) = load_trace_records(path)?;
    let mut session_set = BTreeSet::new();
    let mut phases_seen = Vec::new();
    let mut event_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tools_dispatched = Vec::new();
    let mut anomalies = Vec::new();
    let mut timeline = Vec::new();

    let mut pending_host_calls: BTreeMap<String, (u64, String)> = BTreeMap::new();
    let mut last_working: Option<(u64, bool)> = None;

    for rec in &records {
        session_set.insert(rec.session_id.clone());
        if let Some(ref p) = rec.phase
            && phases_seen.last() != Some(p)
        {
            phases_seen.push(p.clone());
        }
        *event_counts.entry(rec.kind.clone()).or_insert(0) += 1;

        match rec.kind.as_str() {
            "omp_spawn" => {
                let bin = rec.payload["bin"].as_str().unwrap_or("omp");
                let prompt_len = rec.payload["system_prompt_len"].as_u64().unwrap_or(0);
                timeline.push(format!(
                    "#{} [t{}] spawn {} (sys_prompt={}B)",
                    rec.seq, rec.turn_id, bin, prompt_len
                ));
            }
            "rpc_rx" => {
                let raw = rec.payload.get("raw").unwrap_or(&rec.payload);
                let frame_type = raw.get("type").and_then(Value::as_str).unwrap_or("");
                match frame_type {
                    "host_tool_call" => {
                        let id = raw.get("id").and_then(Value::as_str).unwrap_or("");
                        let tool_name = raw
                            .get("toolName")
                            .or_else(|| raw.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if raw.get("toolName").is_none() {
                            anomalies.push(TraceAnomaly {
                                seq: rec.seq,
                                code: "host_tool_missing_toolName".into(),
                                detail: format!("host_tool_call `{id}` omitted `toolName`"),
                            });
                        }
                        if tool_name.is_empty() {
                            anomalies.push(TraceAnomaly {
                                seq: rec.seq,
                                code: "host_tool_empty_name".into(),
                                detail: format!("host_tool_call `{id}` had empty tool name"),
                            });
                        }
                        pending_host_calls.insert(id.to_owned(), (rec.seq, tool_name.to_owned()));
                        timeline.push(format!(
                            "#{} [t{}] rx host_tool_call {} ({})",
                            rec.seq, rec.turn_id, tool_name, id
                        ));
                    }
                    "host_tool_cancel" => {
                        let tid = raw.get("targetId").and_then(Value::as_str).unwrap_or("");
                        pending_host_calls.remove(tid);
                        timeline.push(format!(
                            "#{} [t{}] rx host_tool_cancel ({})",
                            rec.seq, rec.turn_id, tid
                        ));
                    }
                    "response" => {
                        let ok = raw.get("success").and_then(Value::as_bool).unwrap_or(false);
                        let cmd = raw.get("command").and_then(Value::as_str).unwrap_or("");
                        if !ok {
                            let err = raw.get("error").and_then(Value::as_str).unwrap_or("unknown");
                            anomalies.push(TraceAnomaly {
                                seq: rec.seq,
                                code: "rpc_response_error".into(),
                                detail: format!("command `{cmd}` failed: {err}"),
                            });
                        } else if cmd == "prompt"
                            && raw.pointer("/data/agentInvoked").and_then(Value::as_bool)
                                == Some(false)
                        {
                            anomalies.push(TraceAnomaly {
                                seq: rec.seq,
                                code: "prompt_not_invoked".into(),
                                detail: "prompt response returned agentInvoked=false".into(),
                            });
                        }
                    }
                    "prompt_result" => {
                        let status = raw.get("status").and_then(Value::as_str).unwrap_or("");
                        if status != "completed" {
                            let err = raw
                                .pointer("/error/message")
                                .or_else(|| raw.get("error"))
                                .and_then(Value::as_str)
                                .unwrap_or(status);
                            anomalies.push(TraceAnomaly {
                                seq: rec.seq,
                                code: "prompt_result_non_completed".into(),
                                detail: format!("status={status}: {err}"),
                            });
                        }
                        timeline.push(format!(
                            "#{} [t{}] rx prompt_result status={}",
                            rec.seq, rec.turn_id, status
                        ));
                    }
                    "message_end"
                        if raw
                            .pointer("/message/stopReason")
                            .and_then(Value::as_str)
                            == Some("error") =>
                    {
                        let msg = raw
                            .pointer("/message/errorMessage")
                            .and_then(Value::as_str)
                            .unwrap_or("assistant error");
                        anomalies.push(TraceAnomaly {
                            seq: rec.seq,
                            code: "assistant_stop_error".into(),
                            detail: msg.to_owned(),
                        });
                    }
                    _ => {}
                }
            }
            "rpc_tx" => {
                let frame_type = rec.payload.get("type").and_then(Value::as_str).unwrap_or("");
                if frame_type == "host_tool_result" {
                    let id = rec.payload.get("id").and_then(Value::as_str).unwrap_or("");
                    pending_host_calls.remove(id);
                    let is_err = rec
                        .payload
                        .get("isError")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    timeline.push(format!(
                        "#{} [t{}] tx host_tool_result ({}) isError={}",
                        rec.seq, rec.turn_id, id, is_err
                    ));
                } else if frame_type == "prompt" {
                    timeline.push(format!("#{} [t{}] tx prompt", rec.seq, rec.turn_id));
                }
            }
            "rpc_stderr" => {
                let line = rec.payload.get("line").and_then(Value::as_str).unwrap_or("");
                if !line.trim().is_empty() {
                    anomalies.push(TraceAnomaly {
                        seq: rec.seq,
                        code: "omp_stderr".into(),
                        detail: line.trim().to_owned(),
                    });
                }
            }
            "tool_dispatch" => {
                let name = rec.payload.get("name").and_then(Value::as_str).unwrap_or("");
                tools_dispatched.push(name.to_owned());
                if rec
                    .payload
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let content = rec
                        .payload
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    anomalies.push(TraceAnomaly {
                        seq: rec.seq,
                        code: "tool_dispatch_error".into(),
                        detail: format!("{name}: {content}"),
                    });
                }
            }
            "phase_change" => {
                let from = rec.payload.get("from").and_then(Value::as_str).unwrap_or("?");
                let to = rec.payload.get("to").and_then(Value::as_str).unwrap_or("?");
                timeline.push(format!(
                    "#{} [t{}] phase {} -> {}",
                    rec.seq, rec.turn_id, from, to
                ));
            }
            "ui_snapshot" => {
                if let Some(w) = rec.payload.get("working").and_then(Value::as_bool) {
                    last_working = Some((rec.seq, w));
                }
            }
            _ => {}
        }
    }

    for (call_id, (seq, name)) in pending_host_calls {
        anomalies.push(TraceAnomaly {
            seq,
            code: "unanswered_host_tool_call".into(),
            detail: format!("host_tool_call `{name}` ({call_id}) had no host_tool_result"),
        });
    }
    if let Some((seq, true)) = last_working {
        anomalies.push(TraceAnomaly {
            seq,
            code: "ended_while_working".into(),
            detail: "final ui_snapshot still had working=true".into(),
        });
    }

    Ok(TraceReport {
        path: path.display().to_string(),
        total_records: records.len(),
        malformed_lines,
        session_ids: session_set.into_iter().collect(),
        phases_seen,
        event_counts,
        tools_dispatched,
        anomalies,
        timeline,
    })
}

pub fn format_trace_report(report: &TraceReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Trace: {} ({} records, {} malformed)\n",
        report.path, report.total_records, report.malformed_lines
    ));
    out.push_str(&format!("Sessions: {}\n", report.session_ids.join(", ")));
    out.push_str(&format!("Phases:   {}\n", report.phases_seen.join(" -> ")));
    out.push_str(&format!("Tools:    {}\n", report.tools_dispatched.join(", ")));
    if report.anomalies.is_empty() {
        out.push_str("Anomalies: none\n");
    } else {
        out.push_str(&format!("Anomalies ({}):\n", report.anomalies.len()));
        for a in &report.anomalies {
            out.push_str(&format!("  - #{} [{}] {}\n", a.seq, a.code, a.detail));
        }
    }
    if !report.timeline.is_empty() {
        out.push_str("Timeline:\n");
        for item in &report.timeline {
            out.push_str(&format!("  {item}\n"));
        }
    }
    out
}

pub fn compact_prompt_digest(prompt: &str) -> Value {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in prompt.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    json!({
        "system_prompt_hash": format!("{hash:016x}"),
        "system_prompt_len": prompt.len(),
        "system_prompt": prompt,
    })
}
