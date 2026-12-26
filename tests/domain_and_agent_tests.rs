use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oku::agent::AgentBackend;
use oku::agent::omp_rpc::{OmpEvent, OmpLaunchOptions, OmpRpc, build_omp_args};
use oku::agent::tools::{
    PendingInteraction, ToolContext, ToolDispatchOutcome, ToolSideEffect, dispatch_host_tool,
    host_tool_definitions,
};
use oku::domain::phase::{PracticeGate, TeachEvent, advance_teach_phase};
use oku::domain::plan::{NodeStatus, derive_plan_statuses, parse_mermaid_plan};
use oku::domain::question::{
    CONFIDENCE_STOPS, DEFAULT_CONFIDENCE_INDEX, QuestionAnswer, QuizType, compact_answer_for_model,
    grade_mc, question_needs_reveal, shuffle_indices,
};
use oku::prompts::{practitioner_system_prompt, prober_system_prompt, teacher_system_prompt};
use oku::store::{Mechanics, Phase, ProvenancePoint, Store};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn mermaid_plan_parses_valid_dag_and_roundtrips() {
    let src = r#"
        %% QUIC roadmap
        flowchart LR
          tcp_hol["TCP Head-of-Line"] --> quic-mux(QUIC Streams) --> zero_rtt
          tcp_hol ==> udp_nat
          udp_nat -.-> zero_rtt
    "#;
    let tree = parse_mermaid_plan(src).expect("valid mermaid DAG");
    assert_eq!(tree.nodes.len(), 4);
    assert_eq!(tree.edges.len(), 4);
    assert_eq!(tree.nodes[0].title, "TCP Head-of-Line");
    assert_eq!(tree.nodes[1].title, "QUIC Streams");

    let canonical = tree.to_mermaid();
    assert!(canonical.starts_with("graph TD\n"));
    let reparsed = parse_mermaid_plan(&canonical).expect("canonical mermaid round-trips");
    assert_eq!(reparsed.nodes.len(), tree.nodes.len());
    assert_eq!(reparsed.edges.len(), tree.edges.len());

    let statuses = derive_plan_statuses(&tree, &["tcp_hol", "tcp_hol", "quic-mux", "tcp_hol", "bogus"]);
    assert_eq!(statuses["tcp_hol"], NodeStatus::Current);
    assert_eq!(statuses["quic-mux"], NodeStatus::Visited);
    assert_eq!(statuses["udp_nat"], NodeStatus::Upcoming);
    assert_eq!(statuses["zero_rtt"], NodeStatus::Upcoming);
}

#[test]
fn mermaid_plan_rejects_cycles_self_loops_bad_ids_and_subgraphs() {
    let cycle = "graph TD\n  a --> b\n  b --> a\n";
    let errs = parse_mermaid_plan(cycle).unwrap_err();
    assert!(errs.iter().any(|e| e.message.contains("cycle")));

    let self_loop = "graph TD\n  a --> a\n";
    let errs = parse_mermaid_plan(self_loop).unwrap_err();
    assert!(errs.iter().any(|e| e.message.contains("self-loop")));

    let bad_id = "graph TD\n  BadNode --> ok_node\n";
    let errs = parse_mermaid_plan(bad_id).unwrap_err();
    assert!(errs.iter().any(|e| e.message.contains("invalid node id")));

    let subgraph = "graph TD\n  subgraph sg\n  a --> b\n  end\n";
    let errs = parse_mermaid_plan(subgraph).unwrap_err();
    assert!(errs.iter().any(|e| e.message.contains("subgraph")));
    assert!(errs.iter().any(|e| e.message.contains("end")));
}

#[test]
fn question_mechanics_shuffle_grade_reveal_and_confidence() {
    assert_eq!(CONFIDENCE_STOPS, [0, 30, 50, 70, 90, 100]);
    assert_eq!(DEFAULT_CONFIDENCE_INDEX, 2);

    let s1 = shuffle_indices(6, "call_abc");
    let s2 = shuffle_indices(6, "call_abc");
    assert_eq!(s1, s2);
    assert_eq!(s1.len(), 6);

    assert!(grade_mc(&[1, 3], &[3, 1], false));
    assert!(!grade_mc(&[1], &[3, 1], false));
    assert!(!grade_mc(&[1, 3], &[3, 1], true));

    assert!(!question_needs_reveal("quiz", Some(QuizType::Predict), Phase::Teach));
    assert!(question_needs_reveal("quiz", Some(QuizType::Check), Phase::Teach));
    assert!(question_needs_reveal("explain", None, Phase::Teach));
    assert!(!question_needs_reveal("probe", None, Phase::Probe));

    let dk = QuestionAnswer {
        selected_values: vec![],
        selected_labels: vec![],
        free_text: None,
        dont_know: true,
        correct: Some(false),
        confidence: Some(90),
        thinking: Some("unsure about framing".into()),
    };
    let compact = compact_answer_for_model("quiz", &dk);
    assert_eq!(compact["dontKnow"], json!(true));
    assert!(compact.get("confidence").is_none());
    assert_eq!(compact["thinking"], json!("unsure about framing"));
}

#[test]
fn phase_machine_prompts_and_host_tool_dispatch() {
    let p = Phase::Probe;
    assert_eq!(advance_teach_phase(p, &TeachEvent::PlanInit), Phase::Probe);
    let p = advance_teach_phase(p, &TeachEvent::ProbeDone);
    assert_eq!(p, Phase::Plan);
    assert_eq!(advance_teach_phase(p, &TeachEvent::PlanInit), Phase::Plan);
    let p = advance_teach_phase(
        p,
        &TeachEvent::TaggedTeachQuestion {
            node_id: "tcp_hol".into(),
        },
    );
    assert_eq!(p, Phase::Teach);

    assert!(prober_system_prompt(Mechanics::Mc, true).contains("probe"));
    assert!(teacher_system_prompt(Mechanics::Explain, None).contains("plan_init"));
    assert!(practitioner_system_prompt(true).contains("conclude"));

    assert!(
        host_tool_definitions(Phase::Probe, Mechanics::Mc, true)
            .iter()
            .any(|t| t["name"] == "probe_done")
    );

    let store = Store::open_in_memory().unwrap();
    store
        .upsert_proposition(
            "n1",
            "QUIC Streams",
            "Streams are independent.",
            &[],
            &[ProvenancePoint {
                source_id: "chat_1".into(),
                message_id: "m1".into(),
            }],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();

    let mut gate = PracticeGate::default();

    // Refuse probe_done while question is unresolved
    let out = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Probe,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: true,
        },
        "c1",
        "probe_done",
        &json!({"summary": "done"}),
    );
    assert!(matches!(out, ToolDispatchOutcome::Immediate { is_error: true, .. }));

    // plan_init builds plan
    let out = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Plan,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c2",
        "plan_init",
        &json!({"mermaid": "graph TD\n  a[Alpha] --> b[Beta]"}),
    );
    let plan = match out {
        ToolDispatchOutcome::Immediate {
            is_error: false,
            side_effect: Some(ToolSideEffect::PlanUpdated { tree }),
            ..
        } => tree,
        other => panic!("unexpected plan_init outcome: {other:?}"),
    };

    // quiz rejects unknown nodeId
    let bad_quiz = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Plan,
            current_plan: Some(&plan),
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c3",
        "quiz",
        &json!({
            "type": "predict",
            "nodeId": "unknown",
            "question": "Q?",
            "options": [{"label": "A"}, {"label": "B"}],
            "correctAnswer": "A",
            "explanation": "Because."
        }),
    );
    assert!(matches!(bad_quiz, ToolDispatchOutcome::Immediate { is_error: true, .. }));

    // list_sessions and list_propositions read names only
    let ls = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Probe,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c4",
        "list_sessions",
        &json!({}),
    );
    assert!(matches!(ls, ToolDispatchOutcome::Immediate { is_error: false, content, .. } if content.contains("chat_1")));

    let lp = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Probe,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c5",
        "list_propositions",
        &json!({"session": "chat_1"}),
    );
    match lp {
        ToolDispatchOutcome::Immediate {
            is_error: false,
            content,
            ..
        } => {
            assert!(content.contains("QUIC Streams"));
            assert!(!content.contains("Streams are independent."));
        }
        other => panic!("unexpected list_propositions outcome: {other:?}"),
    }

    // Practice single-slot gate
    let p1 = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Practice,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c6",
        "problem",
        &json!({
            "statement": "Explain HoL",
            "mode": "recall",
            "modelSolution": "One lost packet stalls the queue."
        }),
    );
    assert!(matches!(p1, ToolDispatchOutcome::AwaitLearner(PendingInteraction::Problem(_))));
    assert!(gate.is_active());

    let p2 = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Practice,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c7",
        "problem",
        &json!({
            "statement": "Second problem",
            "mode": "recall",
            "modelSolution": "Sol"
        }),
    );
    assert!(matches!(p2, ToolDispatchOutcome::Immediate { is_error: true, .. }));

    let done = dispatch_host_tool(
        &mut ToolContext {
            store: &store,
            phase: Phase::Practice,
            current_plan: None,
            practice_gate: &mut gate,
            has_unresolved_question: false,
        },
        "c8",
        "conclude",
        &json!({
            "outcome": "solved",
            "verdict": "Clear and accurate",
            "missClass": null,
            "retest": false
        }),
    );
    assert!(matches!(
        done,
        ToolDispatchOutcome::Immediate {
            is_error: false,
            side_effect: Some(ToolSideEffect::ProblemConcluded { .. }),
            ..
        }
    ));
    assert!(!gate.is_active());
}

#[test]
fn omp_rpc_ndjson_roundtrip_and_wake() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("fake-omp.sh");
    let body = r#"#!/bin/sh
echo '{"type":"ready","protocolVersion":1}'
while IFS= read -r line; do
  case "$line" in
    *'"type":"prompt"'*)
      echo '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Mer"}}'
      echo '{"type":"host_tool_call","id":"tc1","toolCallId":"call1","toolName":"probe_done","arguments":{"summary":"ok"}}'
      ;;
    *'"type":"host_tool_result"'*)
      echo '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"haba"}}'
      echo '{"type":"agent_end"}'
      exit 0
      ;;
  esac
done
"#;
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let opts = OmpLaunchOptions {
        omp_bin: script,
        cwd: None,
        system_prompt: "You are Oku.".into(),
        session_dir: Some(PathBuf::from("/tmp/oku-test-sessions")),
        model: Some("test/model".into()),
        thinking: Some("medium".into()),
        smol: false,
        continue_session: false,
        no_session: false,
    };
    let args = build_omp_args(&opts);
    assert!(args.contains(&"--mode".to_string()));
    assert!(args.contains(&"rpc".to_string()));
    assert!(args.contains(&"--no-extensions".to_string()));
    assert!(args.contains(&"read,grep,glob".to_string()));

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let mut rpc = OmpRpc::spawn(&opts, move || {
        wakes_clone.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();

    assert!(matches!(
        rpc.receiver().recv_timeout(Duration::from_secs(3)).unwrap(),
        OmpEvent::Ready
    ));

    rpc.set_host_tools(&host_tool_definitions(Phase::Probe, Mechanics::Mc, true));
    rpc.set_event_filter();
    let _prompt_id = rpc.send_prompt("Start");

    let mut text = String::new();
    let mut saw_end = false;
    while let Ok(ev) = rpc.receiver().recv_timeout(Duration::from_secs(3)) {
        match ev {
            OmpEvent::TextDelta(d) => text.push_str(&d),
            OmpEvent::HostToolCall { id, name, .. } => {
                assert_eq!(name, "probe_done");
                rpc.send_host_tool_result(&id, "ok", &json!({"ok": true}), false);
            }
            OmpEvent::AgentEnd => {
                saw_end = true;
                break;
            }
            _ => {}
        }
    }

    assert_eq!(text, "Merhaba");
    assert!(saw_end);
    assert!(wakes.load(Ordering::SeqCst) >= 4);
}
