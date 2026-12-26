use oku::domain::plan::parse_mermaid_plan;
use oku::domain::question::{QuestionOption, QuestionPrompt, QuizType};
use oku::store::{Mechanics, Phase, ProvenancePoint, SessionKind, Store};
use oku::ui::editor_buf::TextBuffer;
use oku::ui::graph_view::GraphApp;
use oku::ui::session_view::{ActiveInteraction, ActiveQuestion, DrawerTab, SessionApp};

fn dump_nodes<M>(view: &tern_sdk::ui::View<M>) -> String {
    let regions: Vec<_> = view
        .regions()
        .into_iter()
        .flatten()
        .map(tern_sdk::ui::Node::to_json)
        .collect();
    serde_json::to_string(&regions).unwrap()
}

#[test]
fn text_buffer_handles_turkish_emoji_and_utf16_edits() {
    let mut buf = TextBuffer::default();
    buf.insert("ğü😀ş");
    assert_eq!(buf.cursor, 4);
    assert_eq!(buf.utf16_cursor(), 5); // emoji takes 2 UTF-16 units

    buf.move_left();
    buf.insert("ı");
    assert_eq!(buf.text, "ğü😀ış");

    buf.backspace();
    assert_eq!(buf.text, "ğü😀ş");

    // Stale expected_len is ignored
    assert!(!buf.apply_utf16_edit(0, 1, "X", 1, 999));

    let cur_len = buf.utf16_len();
    assert!(buf.apply_utf16_edit(0, 2, "ÖÇ", 2, cur_len));
    assert_eq!(buf.text, "ÖÇ😀ş");
}

#[test]
fn session_view_renders_question_reveal_confidence_and_plan_drawer() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s1", SessionKind::Teach, "QUIC", Mechanics::Mc)
        .unwrap();
    let mut app = SessionApp::from_session(&sess, "test/model".into(), "medium".into());
    app.phase = Phase::Teach;
    app.plan = Some(parse_mermaid_plan("graph TD\n  hol[HoL] --> mux[Mux]").unwrap());
    app.tagged_node_ids.push("mux".into());
    app.drawer_open = true;
    app.drawer_tab = DrawerTab::Plan;

    let prompt = QuestionPrompt {
        tool_call_id: "q1".into(),
        tool_name: "quiz".into(),
        question: "What does QUIC fix?".into(),
        details: None,
        quiz_type: Some(QuizType::Check),
        node_id: Some("mux".into()),
        options: vec![
            QuestionOption {
                label: "HoL blocking".into(),
                value: "hol".into(),
                description: None,
            },
            QuestionOption {
                label: "DNS caching".into(),
                value: "dns".into(),
                description: None,
            },
        ],
        multi_select: false,
        correct_answers: vec!["hol".into()],
        explanation: Some("Independent streams.".into()),
    };
    let mut active = ActiveQuestion::new(prompt, Phase::Teach);
    assert!(!active.revealed); // check question starts behind reveal

    active.revealed = true;
    active.dont_know = true;
    let ans = active.build_answer();
    assert!(ans.confidence.is_none());
    assert_eq!(ans.correct, Some(false));

    app.pending = Some(ActiveInteraction::Question(active));
    let view = app.view(&[]);
    let dump = dump_nodes(&view);
    assert!(dump.contains("```mermaid"));
    assert!(dump.contains("● Mux"));
    assert!(dump.contains("Bilmiyorum"));
    // Confidence tab strip is omitted when dont_know is true
    assert!(!dump.contains("\"key\":\"confidence\""));
}

#[test]
fn graph_view_filters_and_renders_empty_state() {
    let store = Store::open_in_memory().unwrap();
    let empty_app = GraphApp::from_store(&store).unwrap();
    let empty_dump = dump_nodes(&empty_app.view());
    assert!(empty_dump.contains("Henüz önerme yok"));

    store
        .upsert_proposition(
            "n1",
            "TCP HoL",
            "Single queue stalls all streams.",
            &[],
            &[ProvenancePoint {
                source_id: "chat_1".into(),
                message_id: "m1".into(),
            }],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();
    store
        .upsert_proposition(
            "n2",
            "QUIC Mux",
            "Streams recover independently.",
            &[],
            &[ProvenancePoint {
                source_id: "chat_1".into(),
                message_id: "m2".into(),
            }],
            "2026-12-01T00:01:00Z",
        )
        .unwrap();

    let mut app = GraphApp::from_store(&store).unwrap();
    assert_eq!(app.filtered_propositions().len(), 2);
    app.filter.insert("quic");
    assert_eq!(app.filtered_propositions().len(), 1);
    assert_eq!(app.filtered_propositions()[0].id, "n2");
}
