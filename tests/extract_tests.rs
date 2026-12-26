use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use oku::agent::AgentBackend;
use oku::agent::omp_rpc::OmpEvent;
use oku::agent::trace::{TraceLogger, inspect_trace_file, load_trace_records};
use oku::config::Config;
use oku::extract::{
    AuditLink, ExtractedChain, ExtractedProposition, SessionFindings, build_graph_so_far_digest,
    extract_with_omp_smol, extract_with_omp_smol_traced, find_fts_candidates, fingerprint_text,
    merge_extracted_findings, run_auditor_stage, run_extractor_stage, submit_audit_tool_def,
    submit_findings_tool_def,
};
use oku::store::{Mechanics, ProvenancePoint, SessionKind, Store};
use serde_json::{Value, json};
use tempfile::TempDir;

type PromptHandler = Box<dyn FnMut(&str, &Sender<OmpEvent>)>;
type ToolResultHandler = Box<dyn FnMut(&str, &str, bool, &Sender<OmpEvent>)>;

fn test_config(dir: &Path, db_path: &Path, script: PathBuf) -> Config {
    let mut cfg = Config::resolve();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = db_path.to_path_buf();
    cfg.omp_session_dir = dir.join("omp-sessions");
    cfg.omp_bin = Some(script);
    cfg
}

struct ScriptedBackend {
    tx: Sender<OmpEvent>,
    rx: Receiver<OmpEvent>,
    prompts: Vec<String>,
    tool_results: Vec<(String, String, bool)>,
    on_prompt: PromptHandler,
    on_tool_result: ToolResultHandler,
}

impl ScriptedBackend {
    fn new(
        on_prompt: impl FnMut(&str, &Sender<OmpEvent>) + 'static,
        on_tool_result: impl FnMut(&str, &str, bool, &Sender<OmpEvent>) + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            prompts: Vec::new(),
            tool_results: Vec::new(),
            on_prompt: Box::new(on_prompt),
            on_tool_result: Box::new(on_tool_result),
        }
    }
}

impl AgentBackend for ScriptedBackend {
    fn send_prompt(&mut self, message: &str) -> String {
        self.prompts.push(message.to_owned());
        (self.on_prompt)(message, &self.tx);
        "p_req".into()
    }

    fn send_host_tool_result(&mut self, id: &str, content: &str, _details: &Value, is_error: bool) {
        self.tool_results
            .push((id.to_owned(), content.to_owned(), is_error));
        (self.on_tool_result)(id, content, is_error, &self.tx);
    }

    fn abort(&mut self) {}

    fn receiver(&self) -> &Receiver<OmpEvent> {
        &self.rx
    }
}

#[test]
fn deterministic_merger_creates_links_skips_bad_chains_and_records_coverage() {
    let mut store = Store::open_in_memory().unwrap();
    store
        .create_session("s1", SessionKind::Teach, "QUIC Basics", Mechanics::Mc)
        .unwrap();
    store
        .append_message("m1", "s1", "assistant", "text", r#"{"text":"hello"}"#, "hello")
        .unwrap();
    store
        .upsert_proposition(
            "n_existing",
            "TCP HoL",
            "TCP stalls all streams on a single packet loss.",
            &[],
            &[ProvenancePoint {
                source_id: "s0".into(),
                message_id: "m0".into(),
            }],
            "2026-11-01T00:00:00Z",
        )
        .unwrap();

    let findings = SessionFindings {
        propositions: vec![
            ExtractedProposition {
                id: "p1".into(),
                name: "TCP HoL Dup".into(),
                statement: "One lost TCP packet blocks every stream.".into(),
                aliases: vec!["head-of-line".into()],
                message_id: "m1".into(),
            },
            ExtractedProposition {
                id: "p2".into(),
                name: "QUIC Streams".into(),
                statement: "QUIC multiplexes streams independently.".into(),
                aliases: vec![],
                message_id: "m1".into(),
            },
        ],
        chains: vec![
            ExtractedChain {
                premises: vec!["p1".into()],
                conclusion: "p2".into(),
            },
            // Self-loop skipped
            ExtractedChain {
                premises: vec!["p1".into()],
                conclusion: "p1".into(),
            },
            // Unresolvable skipped
            ExtractedChain {
                premises: vec!["p_missing".into()],
                conclusion: "p2".into(),
            },
        ],
    };
    let links = vec![AuditLink {
        id: "p1".into(),
        link_to: "n_existing".into(),
    }];
    let covered = vec![("m1".into(), fingerprint_text("hello"), 10)];

    let report =
        merge_extracted_findings(&mut store, "s1", "QUIC Basics", &findings, &links, &covered)
            .unwrap();
    assert_eq!(report.propositions_created, 1);
    assert_eq!(report.propositions_linked, 1);
    assert_eq!(report.chains_created, 1);
    assert_eq!(report.chains_skipped, 2);
    assert_eq!(report.messages_covered, 1);

    // Coverage prevents m1 from appearing as uncovered again
    assert!(store.uncovered_assistant_messages("s1").unwrap().is_empty());

    let props = store.list_propositions().unwrap();
    assert_eq!(props.len(), 2);
    let existing = props.iter().find(|p| p.id == "n_existing").unwrap();
    assert!(existing.aliases.contains(&"head-of-line".to_string()));
    assert_eq!(existing.provenance.len(), 2);
}

#[test]
fn tool_definitions_include_label_and_essential_load_mode() {
    let findings_def = submit_findings_tool_def();
    assert_eq!(findings_def["name"], "submit_findings");
    assert!(findings_def["label"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(findings_def["loadMode"], "essential");

    let audit_def = submit_audit_tool_def();
    assert_eq!(audit_def["name"], "submit_audit");
    assert!(audit_def["label"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(audit_def["loadMode"], "essential");
}

#[test]
fn extract_with_mock_omp_smol_respects_threshold_and_persists() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("oku.db");
    let script = dir.path().join("fake-omp-smol.sh");
    let body = r#"#!/bin/sh
echo '{"type":"ready","protocolVersion":1}'
while IFS= read -r line; do
  case "$line" in
    *'"type":"set_host_tools"'*)
      case "$line" in
        *'"loadMode":"essential"'*'"label":'*|*'"label":'*'"loadMode":"essential"'*)
          ;;
        *)
          echo '{"type":"prompt_result","status":"error","error":{"message":"missing label or loadMode"}}'
          exit 1
          ;;
      esac
      ;;
    *'"type":"prompt"'*)
      echo '{"type":"host_tool_call","id":"ext1","toolCallId":"tc_ext1","toolName":"submit_findings","arguments":{"propositions":[{"id":"p1","name":"Entropy","statement":"Entropy measures average surprise.","aliases":[],"messageId":"m1"}],"chains":[]}}'
      ;;
    *'"type":"host_tool_result"'*)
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

    let cfg = test_config(dir.path(), &db_path, script);
    let mut store = Store::open(&db_path).unwrap();
    store
        .create_session("s1", SessionKind::Teach, "Info Theory", Mechanics::Mc)
        .unwrap();
    store
        .append_message(
            "m1",
            "s1",
            "assistant",
            "text",
            r#"{"text":"Entropy measures average surprise in bits."}"#,
            "Entropy measures average surprise in bits.",
        )
        .unwrap();

    // Below threshold -> skipped
    let skipped = extract_with_omp_smol(&cfg, &mut store, "s1", 500).unwrap();
    assert!(skipped.is_none());

    // Meets threshold -> runs mock omp --smol and saves proposition
    let report = extract_with_omp_smol(&cfg, &mut store, "s1", 1)
        .unwrap()
        .expect("extraction ran");
    assert_eq!(report.propositions_created, 1);
    assert_eq!(report.messages_covered, 1);
    assert_eq!(store.list_propositions().unwrap().len(), 1);
    assert!(store.uncovered_assistant_messages("s1").unwrap().is_empty());
}

#[test]
fn graph_so_far_digest_lists_prior_session_propositions_and_enables_chaining() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("oku.db");
    let captured_prompt = dir.path().join("captured_prompt.txt");
    let script = dir.path().join("fake-omp-digest.sh");
    let body = format!(
        r#"#!/bin/sh
echo '{{"type":"ready","protocolVersion":1}}'
ROLE="extractor"
while IFS= read -r line; do
  case "$line" in
    *'"name":"submit_audit"'*)
      ROLE="auditor"
      ;;
    *'"type":"prompt"'*)
      if [ "$ROLE" = "extractor" ]; then
        printf '%s\n' "$line" >> "{}"
        echo '{{"type":"host_tool_call","id":"ext2","toolCallId":"tc_ext2","toolName":"submit_findings","arguments":{{"propositions":[{{"id":"p1","name":"QUIC Stream Isolation","statement":"QUIC delivers each stream independently so one lost packet does not stall other streams.","aliases":[],"messageId":"m2"}}],"chains":[{{"premises":["n_prior_hol"],"conclusion":"p1"}}]}} }}'
      else
        echo '{{"type":"host_tool_call","id":"aud2","toolCallId":"tc_aud2","toolName":"submit_audit","arguments":{{"links":[]}}}}'
      fi
      ;;
    *'"type":"host_tool_result"'*)
      echo '{{"type":"agent_end"}}'
      exit 0
      ;;
  esac
done
"#,
        captured_prompt.display()
    );
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let cfg = test_config(dir.path(), &db_path, script);
    let mut store = Store::open(&db_path).unwrap();
    store
        .create_session("s1", SessionKind::Teach, "QUIC Transport", Mechanics::Mc)
        .unwrap();
    store
        .upsert_proposition(
            "n_prior_hol",
            "TCP HoL Blocking",
            "A single lost TCP segment stalls delivery of all later multiplexed bytes.",
            &[],
            &[ProvenancePoint {
                source_id: "s1".into(),
                message_id: "m1".into(),
            }],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();
    store
        .append_message(
            "m2",
            "s1",
            "assistant",
            "text",
            r#"{"text":"Because TCP stalls on one lost segment, QUIC isolates each stream independently."}"#,
            "Because TCP stalls on one lost segment, QUIC isolates each stream independently.",
        )
        .unwrap();

    let digest = build_graph_so_far_digest(&store, "s1").unwrap();
    assert!(digest.contains("THE GRAPH SO FAR"));
    assert!(digest.contains("n_prior_hol"));
    assert!(digest.contains("TCP HoL Blocking"));

    let report = extract_with_omp_smol(&cfg, &mut store, "s1", 1)
        .unwrap()
        .expect("chunk 2 extraction ran");
    assert_eq!(report.propositions_created, 1);
    assert_eq!(report.chains_created, 1);

    let sent_prompt = std::fs::read_to_string(&captured_prompt).unwrap();
    assert!(sent_prompt.contains("THE GRAPH SO FAR"));
    assert!(sent_prompt.contains("n_prior_hol"));

    let chains = store.list_chains().unwrap();
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0].premises, vec!["n_prior_hol".to_string()]);
}

#[test]
fn auditor_stage_merges_paraphrase_via_fts5_candidates_end_to_end() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("oku.db");
    let audit_prompt_log = dir.path().join("audit_prompt.txt");
    let script = dir.path().join("fake-omp-auditor.sh");
    let body = format!(
        r#"#!/bin/sh
echo '{{"type":"ready","protocolVersion":1}}'
ROLE="extractor"
while IFS= read -r line; do
  case "$line" in
    *'"name":"submit_audit"'*)
      ROLE="auditor"
      case "$line" in
        *'"loadMode":"essential"'*'"label":'*|*'"label":'*'"loadMode":"essential"'*) ;;
        *)
          echo '{{"type":"prompt_result","status":"error","error":{{"message":"missing auditor label/loadMode"}}}}'
          exit 1
          ;;
      esac
      ;;
    *'"type":"prompt"'*)
      if [ "$ROLE" = "extractor" ]; then
        echo '{{"type":"host_tool_call","id":"e1","toolCallId":"tc_e1","toolName":"submit_findings","arguments":{{"propositions":[{{"id":"p1","name":"TCP Packet Loss Stall","statement":"Losing a single TCP packet blocks every multiplexed stream.","aliases":[],"messageId":"m1"}},{{"id":"p2","name":"UDP Datagram Independence","statement":"UDP delivers datagrams without cross-stream ordering constraints.","aliases":[],"messageId":"m1"}}],"chains":[{{"premises":["p1"],"conclusion":"p2"}}]}}}}'
      else
        printf '%s\n' "$line" >> "{}"
        echo '{{"type":"host_tool_call","id":"a1","toolCallId":"tc_a1","toolName":"submit_audit","arguments":{{"links":[{{"id":"p1","linkTo":"n_tcp_hol"}}]}}}}'
      fi
      ;;
    *'"type":"host_tool_result"'*)
      echo '{{"type":"agent_end"}}'
      exit 0
      ;;
  esac
done
"#,
        audit_prompt_log.display()
    );
    std::fs::write(&script, body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let cfg = test_config(dir.path(), &db_path, script);
    let mut store = Store::open(&db_path).unwrap();
    store
        .upsert_proposition(
            "n_tcp_hol",
            "TCP Head-of-Line Blocking",
            "TCP stalls all streams when one packet is lost.",
            &[],
            &[ProvenancePoint {
                source_id: "s0".into(),
                message_id: "m0".into(),
            }],
            "2026-11-01T00:00:00Z",
        )
        .unwrap();
    store
        .create_session("s1", SessionKind::Teach, "Transport Protocols", Mechanics::Mc)
        .unwrap();
    store
        .append_message(
            "m1",
            "s1",
            "assistant",
            "text",
            r#"{"text":"Losing a single TCP packet blocks every multiplexed stream, whereas UDP delivers datagrams independently."}"#,
            "Losing a single TCP packet blocks every multiplexed stream, whereas UDP delivers datagrams independently.",
        )
        .unwrap();

    let report = extract_with_omp_smol(&cfg, &mut store, "s1", 1)
        .unwrap()
        .expect("extraction + audit ran");
    assert_eq!(report.propositions_linked, 1);
    assert_eq!(report.propositions_created, 1);
    assert_eq!(report.chains_created, 1);

    let audit_prompt = std::fs::read_to_string(&audit_prompt_log).unwrap();
    assert!(audit_prompt.contains("n_tcp_hol"));
    assert!(audit_prompt.contains("TCP Head-of-Line Blocking"));

    let props = store.list_propositions().unwrap();
    assert_eq!(props.len(), 2);
    let merged = props.iter().find(|p| p.id == "n_tcp_hol").unwrap();
    assert!(
        merged
            .aliases
            .iter()
            .any(|a| a.contains("Losing a single TCP packet"))
    );
    assert!(merged.provenance.iter().any(|pv| pv.source_id == "s1"));
}

#[test]
fn extractor_validates_message_ids_and_filters_mastery_score_error_nodes() {
    let mut attempt = 0usize;
    let mut backend = ScriptedBackend::new(
        move |_prompt, tx| {
            // First attempt has an invalid messageId not in batch
            let _ = tx.send(OmpEvent::HostToolCall {
                id: "call_1".into(),
                name: "submit_findings".into(),
                arguments: json!({
                    "propositions": [{
                        "id": "p1",
                        "name": "Standard Error",
                        "statement": "The standard error of the sample mean decreases with the square root of sample size.",
                        "aliases": [],
                        "messageId": "m_not_in_batch"
                    }],
                    "chains": []
                }),
            });
        },
        move |_id, _content, is_error, tx| {
            attempt += 1;
            if is_error && attempt == 1 {
                // Retry with valid messageId + disallowed mastery/score/error meta nodes
                let _ = tx.send(OmpEvent::HostToolCall {
                    id: "call_2".into(),
                    name: "submit_findings".into(),
                    arguments: json!({
                        "propositions": [
                            {
                                "id": "p1",
                                "name": "Standard Error",
                                "statement": "The standard error of the sample mean decreases with the square root of sample size.",
                                "aliases": [],
                                "messageId": "m1"
                            },
                            {
                                "id": "p2",
                                "name": "Learner Mastery",
                                "statement": "The learner understands standard error with 90% confidence.",
                                "aliases": [],
                                "messageId": "m1"
                            },
                            {
                                "id": "p3",
                                "name": "Quiz Score",
                                "statement": "Quiz score was 80% on the last check.",
                                "aliases": [],
                                "messageId": "m1"
                            },
                            {
                                "id": "p4",
                                "name": "Misconception: Variance",
                                "statement": "The student mistakenly confused variance with standard error.",
                                "aliases": [],
                                "messageId": "m1"
                            }
                        ],
                        "chains": [
                            { "premises": ["p2"], "conclusion": "p1" }
                        ]
                    }),
                });
            } else {
                let _ = tx.send(OmpEvent::AgentEnd);
            }
        },
    );

    let batch_ids: BTreeSet<String> = ["m1".to_string()].into_iter().collect();
    let existing_ids: BTreeSet<String> = BTreeSet::new();

    let findings = run_extractor_stage(
        &mut backend,
        "TEACHER [m1] Standard error scales as 1/sqrt(n).",
        &batch_ids,
        &existing_ids,
        Duration::from_secs(5),
    )
    .expect("retry should succeed");

    // First call must have been rejected with is_error = true
    assert!(backend.tool_results[0].2);
    assert!(backend.tool_results[0].1.contains("m_not_in_batch"));
    // Mastery, score, and learner-error nodes must be filtered out; valid "Standard Error" kept
    assert_eq!(findings.propositions.len(), 1);
    assert_eq!(findings.propositions[0].name, "Standard Error");
    // Chain referencing filtered meta-node p2 must also be pruned
    assert!(findings.chains.is_empty());
}

#[test]
fn simplifies_redundant_chain_premises_and_transitive_shortcuts() {
    let mut store = Store::open_in_memory().unwrap();
    store
        .create_session("s1", SessionKind::Teach, "Logic", Mechanics::Mc)
        .unwrap();
    store
        .append_message("m1", "s1", "assistant", "text", r#"{"text":"A=>B=>C"}"#, "A=>B=>C")
        .unwrap();

    let findings = SessionFindings {
        propositions: vec![
            ExtractedProposition {
                id: "p1".into(),
                name: "Axiom A".into(),
                statement: "Every finite tree with n vertices has n-1 edges.".into(),
                aliases: vec![],
                message_id: "m1".into(),
            },
            ExtractedProposition {
                id: "p2".into(),
                name: "Lemma B".into(),
                statement: "Adding an edge to a tree creates a cycle.".into(),
                aliases: vec![],
                message_id: "m1".into(),
            },
            ExtractedProposition {
                id: "p3".into(),
                name: "Theorem C".into(),
                statement: "A spanning tree is maximally acyclic.".into(),
                aliases: vec![],
                message_id: "m1".into(),
            },
        ],
        chains: vec![
            // Duplicate premise collapses to [p1] => p2
            ExtractedChain {
                premises: vec!["p1".into(), "p1".into()],
                conclusion: "p2".into(),
            },
            ExtractedChain {
                premises: vec!["p2".into()],
                conclusion: "p3".into(),
            },
            // Redundant transitive shortcut p1 => p3 (covered by p1 => p2 => p3)
            ExtractedChain {
                premises: vec!["p1".into()],
                conclusion: "p3".into(),
            },
            // Redundant superset [p1, p2] => p3 (superset of [p2] => p3)
            ExtractedChain {
                premises: vec!["p1".into(), "p2".into()],
                conclusion: "p3".into(),
            },
        ],
    };

    let report = merge_extracted_findings(
        &mut store,
        "s1",
        "Logic",
        &findings,
        &[],
        &[("m1".into(), fingerprint_text("A=>B=>C"), 10)],
    )
    .unwrap();

    assert_eq!(report.propositions_created, 3);
    assert_eq!(report.chains_created, 2);
    assert_eq!(report.chains_skipped, 2);
    assert_eq!(store.list_chains().unwrap().len(), 2);
}

#[test]
fn propagates_error_when_extractor_ends_without_submitting_findings() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("oku.db");
    let script = dir.path().join("fake-omp-no-submit.sh");
    let body = r#"#!/bin/sh
echo '{"type":"ready","protocolVersion":1}'
while IFS= read -r line; do
  case "$line" in
    *'"type":"prompt"'*)
      echo '{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"I forgot to call the tool."}}'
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

    let cfg = test_config(dir.path(), &db_path, script);
    let mut store = Store::open(&db_path).unwrap();
    store
        .create_session("s1", SessionKind::Teach, "Failure Mode", Mechanics::Mc)
        .unwrap();
    store
        .append_message(
            "m1",
            "s1",
            "assistant",
            "text",
            r#"{"text":"Some teaching content."}"#,
            "Some teaching content.",
        )
        .unwrap();

    let err = extract_with_omp_smol(&cfg, &mut store, "s1", 1)
        .expect_err("missing submit_findings must propagate as an error");
    assert!(err.to_string().contains("submit_findings"));
    // Coverage MUST NOT be recorded on error so next run retries
    assert_eq!(store.uncovered_assistant_messages("s1").unwrap().len(), 1);
}

#[test]
fn auditor_unit_stage_uses_fts5_candidates_and_rejects_unknown_link_target() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_proposition(
            "n_ent",
            "Shannon Entropy",
            "Shannon entropy quantifies the expected information content of a random variable.",
            &["Average surprise of a distribution".into()],
            &[ProvenancePoint {
                source_id: "s0".into(),
                message_id: "m0".into(),
            }],
            "2026-11-01T00:00:00Z",
        )
        .unwrap();

    let new_props = vec![ExtractedProposition {
        id: "p1".into(),
        name: "Information Entropy".into(),
        statement: "Entropy is the average surprise of a random variable.".into(),
        aliases: vec![],
        message_id: "m1".into(),
    }];

    let candidates = find_fts_candidates(&store, &new_props, 5).unwrap();
    assert!(candidates.contains_key("p1"));
    assert!(candidates["p1"].iter().any(|c| c.id == "n_ent"));

    let mut attempt = 0usize;
    let mut backend = ScriptedBackend::new(
        move |_prompt, tx| {
            // First try links to a hallucinated id
            let _ = tx.send(OmpEvent::HostToolCall {
                id: "aud_1".into(),
                name: "submit_audit".into(),
                arguments: json!({
                    "links": [{ "id": "p1", "linkTo": "n_hallucinated" }]
                }),
            });
        },
        move |_id, _content, is_error, tx| {
            attempt += 1;
            if is_error && attempt == 1 {
                let _ = tx.send(OmpEvent::HostToolCall {
                    id: "aud_2".into(),
                    name: "submit_audit".into(),
                    arguments: json!({
                        "links": [{ "id": "p1", "linkTo": "n_ent" }]
                    }),
                });
            } else {
                let _ = tx.send(OmpEvent::AgentEnd);
            }
        },
    );

    let links =
        run_auditor_stage(&mut backend, &new_props, &candidates, Duration::from_secs(5)).unwrap();
    assert!(backend.tool_results[0].2);
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].id, "p1");
    assert_eq!(links[0].link_to, "n_ent");
}

#[test]
fn traced_extraction_writes_extract_run_and_rpc_rx_records() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("oku.db");
    let trace_path = dir.path().join("smol_extract.jsonl");
    let script = dir.path().join("fake-omp-traced.sh");
    let body = r#"#!/bin/sh
echo '{"type":"ready","protocolVersion":1}'
while IFS= read -r line; do
  case "$line" in
    *'"type":"prompt"'*)
      echo '{"type":"host_tool_call","id":"ext_tr1","toolCallId":"tc_tr1","toolName":"submit_findings","arguments":{"propositions":[{"id":"p1","name":"Bayes Theorem","statement":"Posterior probability is proportional to likelihood times prior.","aliases":[],"messageId":"m1"}],"chains":[]}}'
      ;;
    *'"type":"host_tool_result"'*)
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

    let cfg = test_config(dir.path(), &db_path, script);
    let mut store = Store::open(&db_path).unwrap();
    store
        .create_session("s_trace", SessionKind::Teach, "Bayes", Mechanics::Mc)
        .unwrap();
    store
        .append_message(
            "m1",
            "s_trace",
            "assistant",
            "text",
            r#"{"text":"Posterior probability is proportional to likelihood times prior."}"#,
            "Posterior probability is proportional to likelihood times prior.",
        )
        .unwrap();

    let trace = Arc::new(TraceLogger::open(&trace_path, "s_trace").unwrap());
    let report = extract_with_omp_smol_traced(&cfg, &mut store, "s_trace", 1, Some(trace))
        .unwrap()
        .expect("traced extraction ran");
    assert_eq!(report.propositions_created, 1);

    let (records, malformed) = load_trace_records(&trace_path).unwrap();
    assert_eq!(malformed, 0);
    assert!(records.iter().any(|r| r.kind == "rpc_rx"));
    assert!(records.iter().any(|r| r.kind == "omp_spawn"));
    let merged = records
        .iter()
        .find(|r| r.kind == "extract_run" && r.payload["stage"] == "merged")
        .expect("extract_run merged record present");
    assert_eq!(merged.payload["created_propositions"], 1);
    assert_eq!(merged.payload["linked_propositions"], 0);
    assert_eq!(merged.payload["created_chains"], 0);
    assert!(merged.payload["uncovered_tokens"].as_u64().unwrap_or(0) >= 1);
    assert!(merged.payload["error"].is_null());

    let inspected = inspect_trace_file(&trace_path).unwrap();
    assert_eq!(inspected.malformed_lines, 0);
    assert!(inspected.anomalies.is_empty());
}
