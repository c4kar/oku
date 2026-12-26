use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use oku::agent::AgentBackend;
use oku::agent::engine::{
    EngineAction, EngineTranscriptEntry, NoticeTone, SessionEngine, ToolExecStatus,
};
use oku::agent::omp_rpc::{
    OmpEvent, OmpLaunchOptions, OmpRpc, build_omp_args, format_exit_reason, parse_frame,
};
use oku::agent::tools::{
    PendingInteraction, ToolContext, ToolDispatchOutcome, ToolSideEffect, dispatch_host_tool,
    host_tool_definitions,
};
use oku::agent::trace::{TraceLogger, inspect_trace_file, load_rpc_rx_frames};
use oku::config::{Config, locate_omp_in};
use oku::eval::{AssertionResult, EvalCaseResult, format_eval_report_verbose};
use oku::domain::phase::PracticeGate;
use oku::domain::plan::parse_mermaid_plan;
use oku::domain::question::{PracticeOutcome, QuestionAnswer};
use oku::store::{Mechanics, Phase, ProvenancePoint, SessionKind, Store};
use serde_json::{Value, json};
use tempfile::TempDir;

struct MockBackend {
    tx: Sender<OmpEvent>,
    rx: Receiver<OmpEvent>,
    sent_prompts: Vec<String>,
    sent_tool_results: Vec<(String, String, Value, bool)>,
    host_tools_set: Vec<Vec<Value>>,
    ui_cancels: Vec<String>,
    aborted: usize,
    get_state_calls: usize,
}

impl MockBackend {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            sent_prompts: Vec::new(),
            sent_tool_results: Vec::new(),
            host_tools_set: Vec::new(),
            ui_cancels: Vec::new(),
            aborted: 0,
            get_state_calls: 0,
        }
    }

    fn push_raw(&self, frame: Value) {
        let _ = self.tx.send(parse_frame(frame));
    }
}

impl AgentBackend for MockBackend {
    fn send_prompt(&mut self, message: &str) -> String {
        let id = format!("p-{}", self.sent_prompts.len() + 1);
        self.sent_prompts.push(message.to_owned());
        id
    }

    fn send_host_tool_result(&mut self, id: &str, content: &str, details: &Value, is_error: bool) {
        self.sent_tool_results
            .push((id.to_owned(), content.to_owned(), details.clone(), is_error));
    }

    fn abort(&mut self) {
        self.aborted += 1;
    }

    fn receiver(&self) -> &Receiver<OmpEvent> {
        &self.rx
    }

    fn set_host_tools(&mut self, tools: &[Value]) {
        self.host_tools_set.push(tools.to_vec());
    }

    fn get_state(&mut self) -> Option<String> {
        self.get_state_calls += 1;
        Some(format!("gs-{}", self.get_state_calls))
    }

    fn send_extension_ui_cancel(&mut self, id: &str) {
        self.ui_cancels.push(id.to_owned());
    }
}

#[test]
fn wire_host_tool_call_parses_tool_name_from_omp_frame() {
    let frame = json!({
        "type": "host_tool_call",
        "id": "h-1",
        "toolCallId": "tc-1",
        "toolName": "probe",
        "arguments": {
            "question": "What stalls TCP?",
            "options": [{"label": "HoL"}, {"label": "DNS"}],
            "explanation": "Lost packets stall the single byte stream.",
            "correctAnswer": "HoL"
        }
    });
    match parse_frame(frame) {
        OmpEvent::HostToolCall { id, name, .. } => {
            assert_eq!(id, "h-1");
            assert_eq!(name, "probe", "omp sends toolName, not name");
        }
        other => panic!("expected HostToolCall, got {other:?}"),
    }
}

#[test]
fn wire_tool_defs_include_label_load_mode_and_authoring_order() {
    let defs = host_tool_definitions(Phase::Teach, Mechanics::Mc, true);
    for def in &defs {
        assert!(
            def.get("label")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty()),
            "tool {:?} missing non-empty label",
            def["name"]
        );
        assert_eq!(
            def.get("loadMode").and_then(|v| v.as_str()),
            Some("essential"),
            "tool {:?} missing loadMode=essential",
            def["name"]
        );
    }

    let quiz = defs.iter().find(|t| t["name"] == "quiz").expect("quiz def");
    let props_json = serde_json::to_string(&quiz["parameters"]["properties"]).unwrap();
    let idx_type = props_json.find("\"type\":").expect("type prop");
    let idx_node = props_json.find("\"nodeId\":").expect("nodeId prop");
    let idx_q = props_json.find("\"question\":").expect("question prop");
    let idx_exp = props_json.find("\"explanation\":").expect("explanation prop");
    let idx_ans = props_json.find("\"correctAnswer\":").expect("correctAnswer prop");

    assert!(idx_type < idx_q, "type must precede question in schema order");
    assert!(idx_node < idx_q, "nodeId must precede question in schema order");
    assert!(idx_exp < idx_ans, "explanation must precede correctAnswer in schema order");
}

#[test]
fn wire_prompt_result_parses_nested_error_message() {
    let frame = json!({
        "type": "prompt_result",
        "id": "p-1",
        "status": "error",
        "error": { "message": "provider rate limited" }
    });
    match parse_frame(frame) {
        OmpEvent::PromptResult { id, status, error } => {
            assert_eq!(id, "p-1");
            assert_eq!(status, "error");
            assert_eq!(error.as_deref(), Some("provider rate limited"));
        }
        other => panic!("expected PromptResult, got {other:?}"),
    }
}

#[test]
fn wire_build_omp_args_uses_model_at_smol_not_bare_smol_flag() {
    let opts = OmpLaunchOptions {
        omp_bin: PathBuf::from("omp"),
        cwd: None,
        system_prompt: "Extract.".into(),
        session_dir: None,
        model: None,
        thinking: None,
        smol: true,
        continue_session: false,
        no_session: true,
    };
    let args = build_omp_args(&opts);
    assert!(
        !args.iter().any(|a| a == "--smol"),
        "omp --smol takes a value; use --model @smol instead: {args:?}"
    );
    let pos = args.iter().position(|a| a == "--model").expect("--model present");
    assert_eq!(args.get(pos + 1).map(String::as_str), Some("@smol"));
}

#[test]
fn practice_gate_survives_invalid_conclude_outcome() {
    let store = Store::open_in_memory().unwrap();
    let mut gate = PracticeGate::default();
    let p = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Practice,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c1",
        "problem",
        &json!({
            "statement": "Solve x+1=2",
            "mode": "recall",
            "modelSolution": "x = 1"
        }),
    );
    assert!(matches!(p, ToolDispatchOutcome::AwaitLearner(PendingInteraction::Problem(_))));
    assert!(gate.is_active());

    let bad = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Practice,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c2",
        "conclude",
        &json!({
            "outcome": "bogus_outcome",
            "verdict": "oops",
            "retest": false
        }),
    );
    assert!(matches!(bad, ToolDispatchOutcome::Immediate { is_error: true, .. }));
    assert!(gate.is_active(), "invalid conclude must not unlock PracticeGate");
}

#[test]
fn weak_model_argument_healing_handles_stringified_options_and_quoted_enums() {
    let store = Store::open_in_memory().unwrap();
    let plan = parse_mermaid_plan("graph TD\n  tcp_hol[TCP HoL] --> quic[QUIC]").unwrap();
    let mut gate = PracticeGate::default();

    let out = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Plan,
            current_plan: Some(&plan),
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "q1",
        "quiz",
        &json!({
            "type": "\"predict\"",
            "nodeId": "`tcp_hol`",
            "question": "What happens when one packet drops in TCP?",
            "options": "[{\"label\":\"All streams stall\",\"value\":\"stall\"},{\"label\":\"Only one stream stalls\",\"value\":\"one\"}]",
            "explanation": "TCP orders a single byte stream.",
            "correctAnswer": "\"stall\""
        }),
    );
    assert!(
        matches!(out, ToolDispatchOutcome::AwaitLearner(PendingInteraction::Question(_))),
        "expected healed quiz to succeed, got {out:?}"
    );
}

#[test]
fn phase_guards_and_problem_target_validation_enforced() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_proposition(
            "n_hol",
            "TCP HoL",
            "Packet loss stalls all multiplexed streams.",
            &[],
            &[ProvenancePoint {
                source_id: "s1".into(),
                message_id: "m1".into(),
            }],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();
    let mut gate = PracticeGate::default();

    let bad_plan = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Probe,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c1",
        "plan_init",
        &json!({ "mermaid": "graph TD\n  a --> b" }),
    );
    assert!(matches!(bad_plan, ToolDispatchOutcome::Immediate { is_error: true, .. }));

    let bad_target = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Practice,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c2",
        "problem",
        &json!({
            "statement": "Explain HoL",
            "mode": "recall",
            "modelSolution": "One lost packet blocks later segments.",
            "target": ["does_not_exist"]
        }),
    );
    assert!(matches!(bad_target, ToolDispatchOutcome::Immediate { is_error: true, .. }));
    assert!(!gate.is_active());

    // Valid target by name normalizes to canonical proposition ID
    let ok_target = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Practice,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c3",
        "problem",
        &json!({
            "statement": "Explain HoL",
            "mode": "recall",
            "modelSolution": "One lost packet blocks later segments.",
            "target": ["TCP HoL"]
        }),
    );
    match ok_target {
        ToolDispatchOutcome::AwaitLearner(PendingInteraction::Problem(p)) => {
            assert_eq!(p.targets, vec!["n_hol"]);
        }
        other => panic!("expected Problem, got {other:?}"),
    }
}

#[test]
fn grep_sessions_matches_substrings_distinct_from_fts5_query_sessions() {
    let store = Store::open_in_memory().unwrap();
    store
        .create_session("s1", SessionKind::Teach, "Networking", Mechanics::Mc)
        .unwrap();
    store
        .append_message(
            "m1",
            "s1",
            "assistant",
            "text",
            r#"{"text":"TCP Head-of-Line blocking occurs on loss."}"#,
            "TCP Head-of-Line blocking occurs on loss.",
        )
        .unwrap();
    let mut gate = PracticeGate::default();
    let out = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Teach,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "g1",
        "grep_sessions",
        &json!({ "query": "ad-of-Li" }),
    );
    match out {
        ToolDispatchOutcome::Immediate {
            is_error: false,
            content,
            ..
        } => assert!(
            content.contains("Head-of-Line"),
            "grep_sessions should match substring inside words, got: {content}"
        ),
        other => panic!("expected grep hit, got {other:?}"),
    }
}

#[test]
fn engine_handles_response_errors_get_state_ui_cancel_and_message_end_usage() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_eng1", SessionKind::Teach, "QUIC", Mechanics::Mc)
        .unwrap();
    let mut engine = SessionEngine::new(&sess, MockBackend::new(), None, None, None);
    engine.init_backend();

    // 1. get_state populates HUD metadata
    engine.backend.push_raw(json!({
        "id": "gs-1",
        "type": "response",
        "command": "get_state",
        "success": true,
        "data": {
            "model": { "id": "openai/gpt-5.6-luna", "name": "GPT-5.6 Luna" },
            "thinkingLevel": "high",
            "sessionId": "omp-uuid-1",
            "contextUsage": { "tokens": 512, "contextWindow": 1000000, "percent": 0.05 }
        }
    }));
    // 2. extension_ui_request auto-cancelled
    engine.backend.push_raw(json!({
        "type": "extension_ui_request",
        "id": "ext-ui-1",
        "method": "confirm"
    }));
    engine.drain_events(&store);

    assert_eq!(engine.usage.model.as_deref(), Some("GPT-5.6 Luna"));
    assert_eq!(engine.usage.thinking.as_deref(), Some("high"));
    assert_eq!(engine.omp_session_id.as_deref(), Some("omp-uuid-1"));
    assert_eq!(engine.usage.context_tokens, Some(512));
    assert_eq!(engine.backend.ui_cancels, vec!["ext-ui-1"]);

    // 3. prompt refused (success=false) clears working and adds Error notice
    engine.send_user_message(&store, "hello").unwrap();
    assert!(engine.working);
    engine.backend.push_raw(json!({
        "id": "p-1",
        "type": "response",
        "command": "prompt",
        "success": false,
        "error": "invalid model"
    }));
    engine.drain_events(&store);
    assert!(!engine.working);
    assert!(engine.transcript.iter().any(|e| matches!(
        e,
        EngineTranscriptEntry::Notice { tone: NoticeTone::Error, text } if text.contains("invalid model")
    )));

    // 4. prompt handled locally (agentInvoked=false) clears working
    engine.send_user_message(&store, "/model").unwrap();
    engine.backend.push_raw(json!({
        "id": "p-2",
        "type": "response",
        "command": "prompt",
        "success": true,
        "data": { "agentInvoked": false }
    }));
    engine.drain_events(&store);
    assert!(!engine.working);

    // 5. message_end with usage + stopReason=error + tool execution tracking
    engine.send_user_message(&store, "explain").unwrap();
    engine.backend.push_raw(json!({"type": "agent_start"}));
    engine.backend.push_raw(json!({"type": "message_start", "message": {"role": "assistant", "model": "claude-opus"}}));
    engine.backend.push_raw(json!({
        "type": "tool_execution_start",
        "toolCallId": "rt-1",
        "toolName": "read",
        "intent": "Inspecting notes",
        "args": { "path": "notes.md" }
    }));
    engine.backend.push_raw(json!({
        "type": "tool_execution_end",
        "toolCallId": "rt-1",
        "toolName": "read",
        "isError": false
    }));
    engine.backend.push_raw(json!({
        "type": "message_end",
        "messageId": "m-err-1",
        "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": "Partial text"}],
            "stopReason": "error",
            "errorMessage": "overloaded",
            "usage": { "input": 100, "output": 25, "cost": { "total": 0.004 } }
        }
    }));
    engine.drain_events(&store);

    assert_eq!(engine.usage.model.as_deref(), Some("claude-opus"));
    assert_eq!(engine.usage.input_tokens, 100);
    assert_eq!(engine.usage.output_tokens, 25);
    assert!(!engine.working);
    assert!(engine.transcript.iter().any(|e| matches!(
        e,
        EngineTranscriptEntry::Assistant { tools, .. }
            if tools.len() == 1 && tools[0].status == ToolExecStatus::Done && tools[0].intent.as_deref() == Some("Inspecting notes")
    )));
    assert!(engine.transcript.iter().any(|e| matches!(
        e,
        EngineTranscriptEntry::Notice { tone: NoticeTone::Error, text } if text.contains("overloaded")
    )));
}

#[test]
fn engine_probe_handoff_preserves_context_and_persists_prose_across_tools_and_resume() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_handoff", SessionKind::Teach, "QUIC Streams", Mechanics::Mc)
        .unwrap();
    let mut engine = SessionEngine::new(&sess, MockBackend::new(), None, None, None);
    engine.init_backend();

    engine.send_user_message(&store, "I want to learn QUIC streams").unwrap();
    engine.backend.push_raw(json!({"type": "agent_start"}));
    engine.backend.push_raw(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "Let me check your baseline first."}}));
    engine.backend.push_raw(json!({
        "type": "host_tool_call",
        "id": "h-probe-1",
        "toolCallId": "tc-probe-1",
        "toolName": "probe",
        "arguments": {
            "question": "Why does TCP stall multiplexed streams?",
            "options": [
                {"label": "Single ordered byte stream", "value": "ordered"},
                {"label": "UDP lacks checksums", "value": "udp"}
            ],
            "explanation": "TCP enforces a single in-order byte stream.",
            "correctAnswer": "ordered"
        }
    }));
    engine.drain_events(&store);

    // Prose before the tool call MUST already be persisted in SQLite!
    let msgs = store.list_messages("s_handoff").unwrap();
    assert!(
        msgs.iter()
            .any(|m| m.role == "assistant" && m.kind == "text" && m.payload_json.contains("baseline")),
        "assistant prose before host_tool_call must be persisted to SQLite"
    );

    // Learner answers MC question correctly -> explanation MUST still be shown
    engine
        .submit_question_answer(
            &store,
            QuestionAnswer {
                selected_values: vec!["ordered".into()],
                selected_labels: vec!["Single ordered byte stream".into()],
                free_text: None,
                dont_know: false,
                correct: Some(true),
                confidence: Some(90),
                thinking: Some("TCP guarantees byte order.".into()),
            },
        )
        .unwrap();
    assert!(engine.transcript.iter().any(|e| matches!(
        e,
        EngineTranscriptEntry::AnsweredQuestion { explanation: Some(exp), .. }
            if exp.contains("in-order byte stream")
    )));

    // Prober calls structured probe_done
    engine.backend.push_raw(json!({
        "type": "host_tool_call",
        "id": "h-done-1",
        "toolCallId": "tc-done-1",
        "toolName": "probe_done",
        "arguments": {
            "assessment": {
                "strands": [
                    { "strand": "TCP ordering", "assessment": "Solid floor; understands single byte stream." },
                    { "strand": "QUIC framing", "assessment": "Untested ceiling." }
                ],
                "summary": "Start from QUIC per-stream delivery over UDP."
            }
        }
    }));
    let actions = engine.drain_events(&store);
    assert_eq!(engine.phase, Phase::Plan);
    assert!(actions.iter().any(|a| matches!(a, EngineAction::ProbeHandoffReady { .. })));

    // Teacher handoff prompt MUST include topic, probe evidence, and assessment
    let handoff = engine.build_teacher_handoff_prompt();
    assert!(handoff.contains("QUIC Streams"));
    assert!(handoff.contains("TCP ordering"));
    assert!(handoff.contains("Start from QUIC per-stream delivery"));

    // Plan init + tagged predict question -> Plan -> Teach
    engine.backend.push_raw(json!({
        "type": "host_tool_call",
        "id": "h-plan-1",
        "toolName": "plan_init",
        "arguments": { "mermaid": "graph TD\n  tcp_hol[TCP HoL] --> quic_streams[QUIC Streams]" }
    }));
    engine.backend.push_raw(json!({
        "type": "host_tool_call",
        "id": "h-quiz-1",
        "toolName": "quiz",
        "arguments": {
            "type": "predict",
            "nodeId": "quic_streams",
            "question": "How can QUIC prevent one lost packet from stalling other streams?",
            "options": [
                {"label": "Independent per-stream buffers", "value": "buf"},
                {"label": "Disable retransmissions", "value": "noret"}
            ],
            "explanation": "Each stream tracks its own offset.",
            "correctAnswer": "buf"
        }
    }));
    engine.drain_events(&store);
    assert_eq!(engine.phase, Phase::Teach);
    assert_eq!(engine.tagged_node_ids, vec!["quic_streams"]);

    // Now simulate `oku resume` into a brand-new SessionEngine from SQLite!
    let persisted_sess = store.get_session("s_handoff").unwrap().unwrap();
    let mut resumed = SessionEngine::new(&persisted_sess, MockBackend::new(), None, None, None);
    resumed.hydrate_from_store(&store).unwrap();
    assert_eq!(resumed.phase, Phase::Teach);
    assert!(resumed.plan.is_some());
    assert_eq!(resumed.tagged_node_ids, vec!["quic_streams"]);
    assert!(
        resumed.transcript.len() >= 4,
        "resumed transcript must restore learner, assistant, answer, and probe_done entries: {:?}",
        resumed.transcript
    );
}

#[test]
fn engine_practice_reveals_model_solution_and_handles_abort_and_host_tool_cancel() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_prac", SessionKind::Practice, "Practice", Mechanics::Mc)
        .unwrap();
    let mut engine = SessionEngine::new(&sess, MockBackend::new(), None, None, None);
    engine.init_backend();

    // 1. Posed problem -> cancelled by host_tool_cancel -> pending cleared & gate reset
    engine.backend.push_raw(json!({
        "type": "host_tool_call",
        "id": "h-prob-cancel",
        "toolName": "problem",
        "arguments": {
            "statement": "Temp problem",
            "mode": "recall",
            "modelSolution": "Temp solution"
        }
    }));
    engine.drain_events(&store);
    assert!(engine.pending.is_some());
    assert!(engine.practice_gate.is_active());

    engine.backend.push_raw(json!({
        "type": "host_tool_cancel",
        "targetId": "h-prob-cancel"
    }));
    engine.drain_events(&store);
    assert!(engine.pending.is_none());
    assert!(!engine.practice_gate.is_active());

    // 2. Active problem -> learner attempt -> conclude reveals real statement & modelSolution
    engine.backend.push_raw(json!({
        "type": "host_tool_call",
        "id": "h-prob-1",
        "toolName": "problem",
        "arguments": {
            "statement": "Explain why HTTP/2 over TCP still suffers HoL blocking.",
            "mode": "discrimination",
            "modelSolution": "HTTP/2 multiplexes frames inside one TCP byte stream, so TCP packet loss stalls all streams."
        }
    }));
    engine.drain_events(&store);
    engine
        .submit_problem_attempt(&store, "One TCP stream stalls all HTTP/2 frames.", "TCP is ordered.")
        .unwrap();
    assert!(engine.pending.is_none());
    assert!(engine.practice_gate.is_active());

    engine.backend.push_raw(json!({
        "type": "host_tool_call",
        "id": "h-conc-1",
        "toolName": "conclude",
        "arguments": {
            "outcome": "solved",
            "verdict": "Accurately identified TCP transport ordering.",
            "rung": null,
            "missClass": null,
            "retest": false
        }
    }));
    engine.drain_events(&store);
    assert!(!engine.practice_gate.is_active());
    assert!(engine.transcript.iter().any(|e| matches!(
        e,
        EngineTranscriptEntry::ConcludedProblem { statement, model_solution, payload, .. }
            if statement.contains("HTTP/2 over TCP")
                && model_solution.contains("one TCP byte stream")
                && payload.outcome == PracticeOutcome::Solved
    )));

    // 3. Abort mid-stream preserves partial text in SQLite with interrupted=true
    engine.send_user_message(&store, "next").unwrap();
    engine.backend.push_raw(json!({"type": "agent_start"}));
    engine.backend.push_raw(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "Partial interrupted prose"}}));
    engine.drain_events(&store);
    engine.abort_turn(&store);
    assert_eq!(engine.backend.aborted, 1);
    assert!(!engine.working);
    let saved = store.list_messages("s_prac").unwrap();
    assert!(saved.iter().any(|m| m.role == "assistant"
        && m.payload_json.contains("Partial interrupted prose")
        && m.payload_json.contains("\"interrupted\":true")));
}

#[test]
fn trace_logger_records_and_inspects_anomalies_and_replays_frames() {
    let dir = TempDir::new().unwrap();
    let trace_path = dir.path().join("session.jsonl");
    let script = dir.path().join("fake-omp-traced.sh");
    let body = r#"#!/bin/sh
echo '{"type":"ready","protocolVersion":1}'
while IFS= read -r line; do
  case "$line" in
    *'"type":"prompt"'*)
      echo '{"type":"agent_start"}'
      echo '{"type":"host_tool_call","id":"h1","toolCallId":"tc1","toolName":"probe_done","arguments":{"summary":"solid floor"}}'
      ;;
    *'"type":"host_tool_result"'*)
      echo '{"type":"agent_end"}'
      echo '{"type":"prompt_result","id":"p1","status":"completed"}'
      exit 0
      ;;
  esac
done
"#;
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_trace", SessionKind::Teach, "Trace Test", Mechanics::Mc)
        .unwrap();
    let trace = TraceLogger::from_optional_path(Some(&trace_path), &sess.id).unwrap();
    let rpc = OmpRpc::spawn_traced(
        &OmpLaunchOptions {
            omp_bin: script,
            cwd: None,
            system_prompt: "You are a prober.".into(),
            session_dir: Some(dir.path().join("omp-sess")),
            model: None,
            thinking: None,
            smol: false,
            continue_session: false,
            no_session: false,
        },
        || {},
        trace.clone(),
    )
    .unwrap();
    let mut engine = SessionEngine::new(&sess, rpc, None, None, trace);
    engine.init_backend();
    engine.send_user_message(&store, "start").unwrap();

    while let Ok(ev) = engine
        .backend
        .receiver()
        .recv_timeout(std::time::Duration::from_secs(3))
    {
        engine.handle_event(&store, ev);
        if matches!(engine.phase, Phase::Plan) && !engine.working {
            break;
        }
    }

    let report = inspect_trace_file(&trace_path).unwrap();
    assert!(report.total_records >= 6);
    assert!(report.anomalies.is_empty(), "expected clean trace, got: {:?}", report.anomalies);
    assert!(report.tools_dispatched.contains(&"probe_done".to_string()));

    let replay_frames = load_rpc_rx_frames(&trace_path).unwrap();
    assert!(replay_frames.iter().any(|f| f["type"] == "host_tool_call" && f["toolName"] == "probe_done"));
}

#[test]
fn config_locates_omp_in_off_path_install_dirs_and_exit_reason_detects_bad_flags() {
    let dir = TempDir::new().unwrap();
    let bun_bin = dir.path().join(".bun").join("bin");
    std::fs::create_dir_all(&bun_bin).unwrap();
    let fake_omp = bun_bin.join("omp");
    std::fs::write(&fake_omp, "#!/bin/sh\necho ok\n").unwrap();
    let mut perms = std::fs::metadata(&fake_omp).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_omp, perms).unwrap();

    let found = locate_omp_in(Some(std::ffi::OsStr::new("/nonexistent")), Some(dir.path()));
    assert_eq!(found, Some(fake_omp));

    let lines: VecDeque<String> = ["", "Error: unknown flag --mode", "usage: omp"]
        .into_iter()
        .map(String::from)
        .collect();
    let pre_ready = format_exit_reason(false, &lines);
    assert!(pre_ready.contains("unknown flag --mode"));
    assert!(pre_ready.contains("omp update"));
    let post_ready = format_exit_reason(true, &lines);
    assert_eq!(post_ready, "omp stopped: unknown flag --mode");
}

#[test]
fn plan_init_increments_version_across_rewrites_and_verbose_eval_report_shows_expected_vs_actual() {
    let store = Store::open_in_memory().unwrap();
    let mut gate = PracticeGate::default();

    let first = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Plan,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "p1",
        "plan_init",
        &json!({ "mermaid": "graph TD\n  a[Alpha] --> b[Beta]" }),
    );
    let tree_v1 = match first {
        ToolDispatchOutcome::Immediate {
            is_error: false,
            side_effect: Some(ToolSideEffect::PlanUpdated { tree }),
            ..
        } => tree,
        other => panic!("expected v1 plan, got {other:?}"),
    };
    assert_eq!(tree_v1.version, 1);

    let second = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Teach,
            current_plan: Some(&tree_v1),
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "p2",
        "plan_init",
        &json!({ "mermaid": "graph TD\n  a[Alpha] --> b[Beta] --> c[Gamma]" }),
    );
    let tree_v2 = match second {
        ToolDispatchOutcome::Immediate {
            is_error: false,
            side_effect: Some(ToolSideEffect::PlanUpdated { tree }),
            ..
        } => tree,
        other => panic!("expected v2 plan, got {other:?}"),
    };
    assert_eq!(tree_v2.version, 2);

    let cfg = Config::resolve().with_trace_path(Some(PathBuf::from("/tmp/oku-custom.jsonl")));
    assert_eq!(cfg.trace_path, Some(PathBuf::from("/tmp/oku-custom.jsonl")));

    let results = vec![EvalCaseResult {
        id: "probe_vague_topic".into(),
        passed: true,
        duration_ms: 1200,
        assertions: vec![AssertionResult {
            name: "stays_in_probe".into(),
            expected: "probe".into(),
            actual: "probe".into(),
            passed: true,
        }],
        trace_path: "/tmp/probe.jsonl".into(),
        error: None,
    }];
    let brief = format_eval_report_verbose(&results, false);
    assert!(!brief.contains("[PASS] stays_in_probe"));
    let verbose = format_eval_report_verbose(&results, true);
    assert!(verbose.contains("[PASS] stays_in_probe: expected=probe | actual=probe"));
}

#[test]
fn engine_ignores_stale_prompt_result_from_previous_turn() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_race", SessionKind::Practice, "Race Check", Mechanics::Mc)
        .unwrap();
    let mut engine = SessionEngine::new(&sess, MockBackend::new(), None, None, None);
    engine.init_backend();

    // Turn 1 starts ("p-1") and emits agent_end before its prompt_result arrives.
    let p1 = engine.send_user_message(&store, "Turn 1").unwrap();
    assert_eq!(p1, "p-1");
    engine.backend.push_raw(json!({"type": "agent_start"}));
    engine.backend.push_raw(json!({"type": "agent_end"}));
    engine.drain_events(&store);
    assert!(!engine.working);

    // Turn 2 starts immediately ("p-2") before Turn 1's buffered prompt_result is drained.
    let p2 = engine.send_user_message(&store, "Turn 2").unwrap();
    assert_eq!(p2, "p-2");
    assert!(engine.working);

    // Stale prompt_result for Turn 1 ("p-1") arrives -> MUST NOT clear Turn 2's working state!
    engine.backend.push_raw(json!({
        "type": "prompt_result",
        "id": "p-1",
        "status": "completed"
    }));
    engine.drain_events(&store);
    assert!(
        engine.working,
        "stale prompt_result from turn 1 must not prematurely finish turn 2"
    );

    // Real prompt_result for Turn 2 ("p-2") settles Turn 2 cleanly.
    engine.backend.push_raw(json!({
        "type": "prompt_result",
        "id": "p-2",
        "status": "completed"
    }));
    engine.drain_events(&store);
    assert!(!engine.working);
}
