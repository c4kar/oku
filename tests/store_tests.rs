use std::fs;

use oku::store::{
    Mechanics, Phase, ProvenancePoint, SessionKind, Store, StoreError, export::export_all,
    import_lh::import_learnharness,
};
use tempfile::TempDir;

#[test]
fn wal_mode_and_session_message_fts() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("oku.db");
    let store = Store::open(&db_path).unwrap();

    assert_eq!(store.journal_mode().unwrap().to_lowercase(), "wal");

    let s = store
        .create_session("s1", SessionKind::Teach, "HTTP/3 & QUIC", Mechanics::Mc)
        .unwrap();
    assert_eq!(s.phase, Phase::Probe);

    store
        .append_message(
            "m1",
            "s1",
            "assistant",
            "text",
            r#"{"text":"QUIC eliminates head-of-line blocking across streams"}"#,
            "QUIC eliminates head-of-line blocking across streams",
        )
        .unwrap();
    store
        .update_session_phase_and_plan("s1", Phase::Plan, Some(r#"{"nodes":[],"edges":[]}"#))
        .unwrap();

    let fetched = store.get_session("s1").unwrap().unwrap();
    assert_eq!(fetched.phase, Phase::Plan);
    assert!(fetched.plan_json.is_some());
    assert_eq!(store.list_messages("s1").unwrap().len(), 1);

    let hits = store.search_messages_fts("head-of-line", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, "s1");
    assert_eq!(hits[0].1, "m1");
}

#[test]
fn graph_derivation_edges_implications_and_clusters() {
    let store = Store::open_in_memory().unwrap();
    let pv = |src: &str, msg: &str| {
        vec![ProvenancePoint {
            source_id: src.into(),
            message_id: msg.into(),
        }]
    };

    // 3 propositions born in chat_a (meets MIN_CLUSTER_SIZE = 3)
    store
        .upsert_proposition("n1", "A", "Premise A", &[], &pv("chat_a", "m1"), "2026-01-01T00:00:00Z")
        .unwrap();
    store
        .upsert_proposition("n2", "B", "Premise B", &[], &pv("chat_a", "m2"), "2026-01-01T00:01:00Z")
        .unwrap();
    store
        .upsert_proposition("n3", "C", "Conclusion C", &[], &pv("chat_a", "m3"), "2026-01-01T00:02:00Z")
        .unwrap();
    // 1 proposition born in chat_b (below MIN_CLUSTER_SIZE)
    store
        .upsert_proposition("n4", "D", "Lonely D", &[], &pv("chat_b", "m1"), "2026-01-02T00:00:00Z")
        .unwrap();

    // Single-premise chain: n1 -> n4
    store
        .upsert_chain("c1", &["n1".into()], "n4", &pv("chat_a", ""), "2026-01-01T00:03:00Z")
        .unwrap();
    // Multi-premise chain: n1 + n2 => n3 (creates derived implication node c2)
    store
        .upsert_chain(
            "c2",
            &["n1".into(), "n2".into()],
            "n3",
            &pv("chat_a", ""),
            "2026-01-01T00:04:00Z",
        )
        .unwrap();

    // Duplicate chain with reversed premise order merges cleanly into c2
    let inserted = store
        .upsert_chain(
            "c2_dup",
            &["n2".into(), "n1".into()],
            "n3",
            &pv("chat_b", ""),
            "2026-01-02T00:05:00Z",
        )
        .unwrap();
    assert!(!inserted);
    assert_eq!(store.list_chains().unwrap().len(), 2);

    let view = store.derive_graph_view().unwrap();
    assert_eq!(view.dropped_dangling_chains, 0);
    assert_eq!(view.implications.len(), 1);
    assert_eq!(view.implications[0].id, "c2");
    // 1 direct edge (n1->n4) + 3 implication edges (n1->c2, n2->c2, c2->n3)
    assert_eq!(view.edges.len(), 4);
    assert_eq!(view.clusters.len(), 1);
    assert_eq!(view.clusters[0].source_id, "chat_a");
    assert_eq!(view.clusters[0].proposition_ids.len(), 3);
    assert_eq!(view.clusters[0].implication_ids, vec!["c2".to_string()]);

    let fts_hits = store.search_propositions_fts("Conclusion", 5).unwrap();
    assert_eq!(fts_hits, vec!["n3".to_string()]);
}

#[test]
fn learnharness_import_merges_validates_and_is_idempotent() {
    let lh_dir = TempDir::new().unwrap();
    let graph_dir = lh_dir.path().join("graph");
    let chats_dir = lh_dir.path().join("chats");
    fs::create_dir_all(&graph_dir).unwrap();
    fs::create_dir_all(&chats_dir).unwrap();

    fs::write(graph_dir.join("format.json"), r#"{"version":1}"#).unwrap();
    fs::write(
        graph_dir.join("sources.json"),
        r#"{"src_notes":{"filePath":"/tmp/notes.md","importedAt":"2026-10-01T00:00:00Z"}}"#,
    )
    .unwrap();
    fs::write(
        chats_dir.join("chat_1.json"),
        r#"{"id":"chat_1","title":"QUIC Deep Dive","createdAt":"2026-11-01T00:00:00Z"}"#,
    )
    .unwrap();

    let nodes_jsonl = [
        r#"{"id":"n_1","name":"HoL","statement":"TCP blocks all streams on packet loss.","aliases":["head of line"],"createdAt":"2026-11-01T00:01:00Z","provenance":[{"chatId":"chat_1","messageId":"m1"}]}"#,
        // Link-append for n_1: canonical name/statement stay from line 1, new statement joins aliases
        r#"{"id":"n_1","name":"Ignored Rename","statement":"Packet loss stalls TCP.","aliases":["tcp stall"],"createdAt":"2026-11-02T00:01:00Z","provenance":[{"chatId":"src_notes","messageId":""}]}"#,
        r#"{"id":"n_2","name":"QUIC Mux","statement":"QUIC isolates loss per stream.","aliases":[],"createdAt":"2026-11-01T00:02:00Z","provenance":[{"chatId":"chat_1","messageId":"m2"}]}"#,
    ]
    .join("\n");
    fs::write(graph_dir.join("nodes.jsonl"), nodes_jsonl).unwrap();

    let chains_jsonl = [
        r#"{"id":"arg_1","premises":["n_1"],"conclusion":"n_2","createdAt":"2026-11-01T00:03:00Z","provenance":[{"chatId":"chat_1","messageId":""}]}"#,
        // Self-loop -> dropped
        r#"{"id":"arg_self","premises":["n_1"],"conclusion":"n_1","createdAt":"2026-11-01T00:04:00Z","provenance":[{"chatId":"chat_1","messageId":""}]}"#,
        // Dangling -> dropped
        r#"{"id":"arg_dead","premises":["n_missing"],"conclusion":"n_2","createdAt":"2026-11-01T00:05:00Z","provenance":[{"chatId":"chat_1","messageId":""}]}"#,
    ]
    .join("\n");
    fs::write(graph_dir.join("chains.jsonl"), chains_jsonl).unwrap();

    let mut store = Store::open_in_memory().unwrap();
    let r1 = import_learnharness(&mut store, lh_dir.path()).unwrap();
    assert_eq!(r1.propositions_imported, 2);
    assert_eq!(r1.chains_imported, 1);
    assert_eq!(r1.chains_dropped_self_or_empty, 1);
    assert_eq!(r1.chains_dropped_dangling, 1);
    assert_eq!(r1.sources_imported, 2);

    let props = store.list_propositions().unwrap();
    let n1 = props.iter().find(|p| p.id == "n_1").unwrap();
    assert_eq!(n1.name, "HoL");
    assert_eq!(n1.statement, "TCP blocks all streams on packet loss.");
    assert!(n1.aliases.contains(&"Packet loss stalls TCP.".to_string()));
    assert!(n1.aliases.contains(&"tcp stall".to_string()));
    assert_eq!(n1.provenance.len(), 2);
    assert_eq!(n1.provenance[0].source_id, "chat_1");

    // Re-running import must be idempotent
    let r2 = import_learnharness(&mut store, lh_dir.path()).unwrap();
    assert_eq!(r2.propositions_imported, 0);
    assert_eq!(r2.propositions_merged, 2);
    assert_eq!(r2.chains_imported, 0);
    assert_eq!(r2.chains_merged, 1);
    assert_eq!(store.list_propositions().unwrap().len(), 2);
    assert_eq!(store.list_chains().unwrap().len(), 1);

    // Export round-trip check
    let out_dir = TempDir::new().unwrap();
    let exp = export_all(&store, out_dir.path()).unwrap();
    assert_eq!(exp.propositions, 2);
    assert_eq!(exp.chains, 1);
    assert!(out_dir.path().join("propositions.jsonl").is_file());
    assert!(out_dir.path().join("chains.jsonl").is_file());
    assert!(out_dir.path().join("sessions.json").is_file());
}

#[test]
fn learnharness_import_rejects_future_format_version() {
    let lh_dir = TempDir::new().unwrap();
    fs::write(lh_dir.path().join("format.json"), r#"{"version":2}"#).unwrap();
    fs::write(lh_dir.path().join("nodes.jsonl"), "").unwrap();
    fs::write(lh_dir.path().join("chains.jsonl"), "").unwrap();

    let mut store = Store::open_in_memory().unwrap();
    let err = import_learnharness(&mut store, lh_dir.path()).unwrap_err();
    assert!(matches!(err, StoreError::UnsupportedFormatVersion(2)));
}
