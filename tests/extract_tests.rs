use std::os::unix::fs::PermissionsExt;

use oku::config::Config;
use oku::extract::{
    AuditLink, ExtractedChain, ExtractedProposition, SessionFindings, extract_with_omp_smol,
    fingerprint_text, merge_extracted_findings,
};
use oku::store::{Mechanics, ProvenancePoint, SessionKind, Store};
use tempfile::TempDir;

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
fn extract_with_mock_omp_smol_respects_threshold_and_persists() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("oku.db");
    let script = dir.path().join("fake-omp-smol.sh");
    let body = r#"#!/bin/sh
echo '{"type":"ready","protocolVersion":1}'
while IFS= read -r line; do
  case "$line" in
    *'"type":"prompt"'*)
      echo '{"type":"host_tool_call","id":"ext1","name":"submit_findings","arguments":{"propositions":[{"id":"p1","name":"Entropy","statement":"Entropy measures average surprise.","aliases":[],"messageId":"m1"}],"chains":[]}}'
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

    let cfg = Config {
        data_dir: dir.path().to_path_buf(),
        db_path: db_path.clone(),
        omp_session_dir: dir.path().join("omp-sessions"),
        omp_bin: Some(script),
    };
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
