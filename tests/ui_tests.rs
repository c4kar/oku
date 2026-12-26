#[path = "support/tsp_doc.rs"]
mod tsp_doc;

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use oku::agent::AgentBackend;
use oku::agent::engine::{EngineTranscriptEntry, SessionEngine};
use oku::agent::omp_rpc::{OmpEvent, TokenUsage};
use oku::domain::plan::parse_mermaid_plan;
use oku::domain::question::{
    ConcludePayload, MissClass, PracticeOutcome, ProblemMode, QuestionOption, QuestionPrompt,
    QuizType,
};
use oku::store::{Mechanics, Phase, ProvenancePoint, SessionKind, Store};
use oku::ui::editor_buf::{KeyOutcome, TextBuffer};
use oku::ui::graph_view::{GraphApp, run_graph_loop};
use oku::ui::session_view::{
    ActiveInteraction, ActiveQuestion, COMPOSER_ID, DIALOG_ANSWER_ID, DIALOG_OTHER_ID,
    DIALOG_THINKING_ID, DrawerTab, FocusTarget, SessionApp, UiMsg, install_session_stylesheet,
    normalize_inline_latex, run_session_loop,
};
use serde_json::{Value, json};
use tern_sdk::{Font, Key, Options, SurfaceOptions, wire::feature};
use tsp_doc::{ScriptHarness, TspDoc};

type PromptLog = Arc<Mutex<Vec<String>>>;
type ToolResultLog = Arc<Mutex<Vec<(String, String, bool)>>>;
type AbortCount = Arc<Mutex<usize>>;

struct MockBackend {
    rx: Receiver<OmpEvent>,
    sent_prompts: PromptLog,
    tool_results: ToolResultLog,
    aborted: AbortCount,
}

impl MockBackend {
    fn channel() -> (Self, Sender<OmpEvent>, PromptLog, ToolResultLog, AbortCount) {
        let (tx, rx) = mpsc::channel();
        let sent_prompts = Arc::new(Mutex::new(Vec::new()));
        let tool_results = Arc::new(Mutex::new(Vec::new()));
        let aborted = Arc::new(Mutex::new(0));
        (
            Self {
                rx,
                sent_prompts: Arc::clone(&sent_prompts),
                tool_results: Arc::clone(&tool_results),
                aborted: Arc::clone(&aborted),
            },
            tx,
            sent_prompts,
            tool_results,
            aborted,
        )
    }
}

impl AgentBackend for MockBackend {
    fn send_prompt(&mut self, message: &str) -> String {
        self.sent_prompts.lock().unwrap().push(message.to_owned());
        "p1".into()
    }

    fn send_host_tool_result(&mut self, id: &str, content: &str, _details: &Value, is_error: bool) {
        self.tool_results
            .lock()
            .unwrap()
            .push((id.to_owned(), content.to_owned(), is_error));
    }

    fn abort(&mut self) {
        *self.aborted.lock().unwrap() += 1;
    }

    fn receiver(&self) -> &Receiver<OmpEvent> {
        &self.rx
    }
}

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
fn text_buffer_undo_redo_readline_word_ops_multiline_and_history() {
    let mut buf = TextBuffer::default();
    // Typing burst coalesces single chars into one undo step.
    for ch in ["h", "e", "l", "l", "o"] {
        buf.insert(ch);
    }
    buf.break_undo_burst();
    buf.insert_paste(" dünya 😀", false);
    assert_eq!(buf.text, "hello dünya 😀");

    // Undo paste -> back to "hello"; undo burst -> back to ""; redo twice restores.
    assert!(buf.undo());
    assert_eq!(buf.text, "hello");
    assert!(buf.undo());
    assert_eq!(buf.text, "");
    assert!(!buf.undo());
    assert!(buf.redo());
    assert_eq!(buf.text, "hello");
    assert!(buf.redo());
    assert_eq!(buf.text, "hello dünya 😀");

    // Word motion & kill + yank.
    buf.move_word_left();
    assert_eq!(buf.cursor, 12); // before 😀
    buf.delete_word_back(); // deletes "dünya "
    assert_eq!(buf.text, "hello 😀");
    buf.move_line_start();
    assert_eq!(buf.cursor, 0);
    buf.yank();
    assert_eq!(buf.text, "dünya hello 😀");

    // Readline Ctrl+K / Ctrl+U / Ctrl+E / Ctrl+A via handle_key.
    buf.clear();
    buf.insert("birinci satır");
    assert_eq!(
        buf.handle_key(&Key { shift: true, ..Key::named("enter") }, true),
        KeyOutcome::Handled
    );
    buf.insert("ikinci");
    assert_eq!(buf.text, "birinci satır\nikinci");
    // Up preserves column (col 6 -> index 6 on line 1), Down returns to line 2 col 6.
    assert!(buf.move_up());
    assert_eq!(buf.cursor, 6);
    assert!(!buf.move_up(), "already on first line");
    assert!(buf.move_down());
    assert_eq!(buf.cursor, "birinci satır\nikinci".chars().count());
    assert!(!buf.move_down(), "already on last line");

    // Ctrl+A moves to start of line 2 (after '\n'), Ctrl+K kills line 2.
    buf.handle_key(&Key { ctrl: true, ..Key::named("a") }, true);
    assert_eq!(buf.cursor, "birinci satır\n".chars().count());
    buf.handle_key(&Key { ctrl: true, ..Key::named("k") }, true);
    assert_eq!(buf.text, "birinci satır\n");
    // Ctrl+Z undoes the kill.
    buf.handle_key(&Key { ctrl: true, ..Key::named("z") }, true);
    assert_eq!(buf.text, "birinci satır\nikinci");

    // Prompt history preserves draft.
    let sent1 = buf.take_and_remember();
    assert_eq!(sent1, "birinci satır\nikinci");
    buf.insert("ikinci soru");
    let _ = buf.take_and_remember();
    buf.insert("taslak");
    assert!(buf.history_prev());
    assert_eq!(buf.text, "ikinci soru");
    assert!(buf.history_prev());
    assert_eq!(buf.text, "birinci satır\nikinci");
    assert!(!buf.history_prev());
    assert!(buf.history_next());
    assert_eq!(buf.text, "ikinci soru");
    assert!(buf.history_next());
    assert_eq!(buf.text, "taslak");
    assert!(!buf.history_next());

    // Plain Enter submits.
    assert_eq!(buf.handle_key(&Key::named("enter"), true), KeyOutcome::Submit);
}

#[test]
fn session_view_renders_question_reveal_confidence_and_plan_overlay() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s1", SessionKind::Teach, "QUIC", Mechanics::Mc)
        .unwrap();
    let (backend, _tx, _, _, _) = MockBackend::channel();
    let mut engine = SessionEngine::new(&sess, backend, Some("test/model".into()), Some("medium".into()), None);
    engine.phase = Phase::Teach;
    engine.plan = Some(parse_mermaid_plan("graph TD\n  hol[HoL] --> mux[Mux]").unwrap());
    engine.tagged_node_ids.push("mux".into());
    let mut app = SessionApp::new(engine, Some("test/model".into()), Some("medium".into()));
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
                description: Some("Stream-level loss isolation.".into()),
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

    app.active_pending = Some(ActiveInteraction::Question(Box::new(active)));
    let view = app.view();
    let dump = dump_nodes(&view);
    assert!(dump.contains("```mermaid"));
    assert!(dump.contains("● Mux"));
    assert!(dump.contains("Bilmiyorum"));
    assert!(dump.contains("Stream-level loss isolation."));
    // Confidence tab strip is omitted when dont_know is true
    assert!(!dump.contains("\"key\":\"confidence\""));
}

#[test]
fn session_view_omp_session_welcome_streaming_thoughts_tools_hud_settle_and_jsonl() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_omp", SessionKind::Teach, "HTTP/3", Mechanics::Mc)
        .unwrap();
    let (backend, tx, _prompts, _tool_res, _aborts) = MockBackend::channel();
    let engine = SessionEngine::new(&sess, backend, None, None, None);
    let mut app = SessionApp::new(engine, None, None);

    let rec_dir = tempfile::tempdir().unwrap();
    let rec_path = rec_dir.path().join("session.jsonl");
    let opts = Options::new()
        .app("oku")
        .version("0.1.0")
        .feature(feature::EDIT)
        .feature(feature::UNDO)
        .feature(feature::SEND)
        .record(Some(rec_path.clone()));
    let (mut session, harness) = ScriptHarness::connect(opts);
    let sf = session
        .open(
            SurfaceOptions::inline()
                .chat(true)
                .font(Font::Sans)
                .role("omp.session")
                .title("Oku · HTTP/3"),
        )
        .unwrap();

    // 1. Initial empty render should show `omp.welcome` and focus COMPOSER_ID.
    session.render(sf, app.view()).unwrap();
    session.focus(sf, app.desired_focus_id()).unwrap();
    let mut doc_welcome = TspDoc::default();
    doc_welcome.apply(&harness.all_messages());
    let hello = doc_welcome.hello.as_ref().expect("hello sent");
    let feats = hello["features"].as_array().expect("features array");
    assert!(
        !feats.iter().any(|f| f.as_str() == Some("pace")),
        "client Options must not send terminal feature::PACE"
    );
    let surf_w = doc_welcome.surface("s1");
    assert!(
        surf_w.node("main.welcome").is_some(),
        "empty session must show omp.welcome card"
    );
    assert_eq!(surf_w.focus.as_deref(), Some(COMPOSER_ID));
    assert!(
        surf_w.validate_omp_session().is_empty(),
        "welcome state omp.session errors: {:?}",
        surf_w.validate_omp_session()
    );

    // 2. Drive streaming turn with live model/thinking/context, thought, tool execution, prose, and settle.
    let _ = app.engine.send_user_message(&store, "HTTP/3 neden QUIC kullanır?");
    tx.send(OmpEvent::Response {
        id: "r_state".into(),
        command: "get_state".into(),
        success: true,
        error: None,
        data: json!({
            "model": { "name": "claude-sonnet-4" },
            "thinkingLevel": "high",
            "contextUsage": { "tokens": 24000, "contextWindow": 200000, "percent": 12.0 }
        }),
    })
    .unwrap();
    tx.send(OmpEvent::AgentStart).unwrap();
    tx.send(OmpEvent::MessageStart {
        role: "assistant".into(),
        model: Some("claude-sonnet-4".into()),
    })
    .unwrap();
    tx.send(OmpEvent::ThoughtStart).unwrap();
    tx.send(OmpEvent::ThoughtDelta("TCP HoL etkisini özetleyeyim.".into()))
        .unwrap();
    tx.send(OmpEvent::ToolExecutionStart {
        id: "tc_r1".into(),
        name: "read".into(),
        intent: Some("Notları oku".into()),
        args: json!({ "path": "quic.md" }),
    })
    .unwrap();

    // Drain mid-turn (still streaming!) and render -> verify live working row in dock & live thinking section.
    let _ = app.engine.drain_events(&store);
    app.sync_from_engine();
    session.render(sf, app.view()).unwrap();
    let mut doc_live = TspDoc::default();
    doc_live.apply(&harness.all_messages());
    let surf_live = doc_live.surface("s1");
    assert!(
        surf_live.validate_omp_session().is_empty(),
        "live streaming omp.session errors: {:?}\n{}",
        surf_live.validate_omp_session(),
        surf_live.snapshot()
    );
    assert!(surf_live.node("dock.hud.working").is_some(), "working row must be in dock");
    assert_eq!(
        surf_live
            .node("dock.composer.editor")
            .and_then(|n| n.prop_str("tone")),
        Some("pending")
    );
    assert!(
        surf_live.node("dock.composer.editor.context").is_some(),
        "context meter should render from get_state"
    );
    assert_eq!(
        surf_live
            .node("dock.composer.editor.bar.model.effort")
            .and_then(|n| n.prop_str("level")),
        Some("high")
    );
    assert_eq!(
        surf_live
            .node("main.e1.th0")
            .and_then(|n| n.role()),
        Some("omp.thinking.live")
    );
    assert_eq!(
        surf_live
            .node("main.e1-t0")
            .and_then(|n| n.role()),
        Some("omp.tool.read")
    );

    // 3. Finish thought, tool, and assistant text via run_session_loop -> verify settle & final state.
    tx.send(OmpEvent::ThoughtEnd).unwrap();
    tx.send(OmpEvent::ToolExecutionEnd {
        id: "tc_r1".into(),
        name: "read".into(),
        is_error: false,
    })
    .unwrap();
    tx.send(OmpEvent::TextDelta("QUIC her akışı bağımsız taşır.".into()))
        .unwrap();
    tx.send(OmpEvent::MessageEnd {
        message_id: "m_1".into(),
        role: "assistant".into(),
        text: "QUIC her akışı bağımsız taşır.".into(),
        stop_reason: Some("end_turn".into()),
        error_message: None,
        usage: Some(TokenUsage {
            input_tokens: 1000,
            output_tokens: 200,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            total_tokens: 1200,
            cost_total: Some(0.04),
        }),
    })
    .unwrap();
    tx.send(OmpEvent::AgentEnd).unwrap();
    // Quit via /quit after the turn settles.
    harness.push_key_text("/quit\r");

    let mut extracted = false;
    run_session_loop(
        &mut session,
        sf,
        &store,
        &mut app,
        |_, _| unreachable!("no relaunch expected"),
        |_| extracted = true,
    )
    .unwrap();
    session.close().unwrap();

    assert!(extracted, "AgentEnd in Teach session should trigger extraction hook");

    let mut doc_done = TspDoc::default();
    doc_done.apply(&harness.all_messages());
    let surf_done = doc_done.surface("s1");
    assert!(
        surf_done.validate_omp_session().is_empty(),
        "settled omp.session errors: {:?}",
        surf_done.validate_omp_session()
    );
    assert!(surf_done.settled.contains("main.e0"), "learner turn must be settled");
    assert!(surf_done.settled.contains("main.e1"), "finished assistant turn must be settled");
    assert_eq!(
        surf_done.node("main.e1.th0").and_then(|n| n.role()),
        Some("omp.thinking")
    );
    assert_eq!(
        surf_done
            .node("dock.composer.editor.bar.usage")
            .and_then(|n| n.prop_str("text")),
        Some("$0.04")
    );

    let jsonl = std::fs::read_to_string(&rec_path).unwrap();
    let lines: Vec<Value> = jsonl
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl"))
        .collect();
    assert!(lines.iter().any(|l| l["verb"] == "o"));
    assert!(lines.iter().any(|l| l["verb"] == "f"));
    assert!(lines.iter().any(|l| l["verb"] == "x"));
}

#[test]
fn session_view_question_hotkeys_validation_edit_undo_other_and_answered_card() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_q", SessionKind::Teach, "QUIC", Mechanics::Mc)
        .unwrap();
    let (backend, tx, _prompts, tool_results, _aborts) = MockBackend::channel();
    let mut engine = SessionEngine::new(&sess, backend, Some("m1".into()), Some("medium".into()), None);
    engine.phase = Phase::Teach;
    engine.plan = Some(parse_mermaid_plan("graph TD\n  hol[HoL] --> mux[Mux]").unwrap());
    let mut app = SessionApp::new(engine, Some("m1".into()), Some("medium".into()));

    let (mut session, harness) = ScriptHarness::connect(
        Options::new()
            .app("oku")
            .feature(feature::EDIT)
            .feature(feature::UNDO)
            .feature(feature::SEND),
    );
    let sf = session
        .open(
            SurfaceOptions::inline()
                .chat(true)
                .font(Font::Sans)
                .role("omp.session"),
        )
        .unwrap();

    // Pose a Check quiz (starts collapsed behind reveal).
    tx.send(OmpEvent::HostToolCall {
        id: "call_q1".into(),
        name: "quiz".into(),
        arguments: json!({
            "type": "check",
            "nodeId": "mux",
            "question": "Bir paket kaybolduğunda ne olur?",
            "options": [
                {"label": "Tüm bağlantı bekler", "value": "all", "description": "TCP davranışı"},
                {"label": "Yalnızca ilgili akış bekler", "value": "one", "description": "QUIC akış izolasyonu"}
            ],
            "correctAnswer": "one",
            "explanation": "QUIC akışları bağımsızdır."
        }),
    })
    .unwrap();

    // 1. Drain tool call -> check starts behind reveal & composer folds.
    let _ = app.engine.drain_events(&store);
    app.sync_from_engine();
    session.render(sf, app.view()).unwrap();
    assert_eq!(app.focus, FocusTarget::QuestionOptions);
    assert_eq!(app.desired_focus_id(), None);

    // 2. Press Enter to reveal; press Ctrl+Enter with 0 selections -> validation blocks submit!
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("enter")));
    app.handle_input(
        &store,
        tern_sdk::Input::Key(Key {
            ctrl: true,
            ..Key::named("enter")
        }),
    );
    assert!(app.active_pending.is_some(), "0-selection submit must be rejected");
    assert!(app.validation_error.is_some(), "validation error must be shown");

    // 3. Press '1' to pick option 1, '→' to bump confidence (50% -> 70%), Tab -> Confidence -> Thinking.
    app.handle_input(
        &store,
        tern_sdk::Input::Key(Key {
            text: Some("1".into()),
            ..Key::named("1")
        }),
    );
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("right")));
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("tab"))); // Confidence
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("tab"))); // Thinking
    assert_eq!(app.focus, FocusTarget::Thinking);
    assert_eq!(app.desired_focus_id(), Some(DIALOG_THINKING_ID));

    // Render and focus DIALOG_THINKING_ID -> verify TspDoc sees zero focus violations!
    session.render(sf, app.view()).unwrap();
    session.focus(sf, app.desired_focus_id()).unwrap();

    // Route Edit + Undo strictly by ev.id on DIALOG_THINKING_ID.
    app.handle_input(
        &store,
        tern_sdk::Input::Event(tern_sdk::Event::Edit(tern_sdk::wire::Edit {
            sf: Some("s1".into()),
            id: DIALOG_THINKING_ID.into(),
            from: 0,
            to: 0,
            text: "ilk fikir".into(),
            cursor: 9,
            len: 0,
            raw: serde_json::Map::new(),
        })),
    );
    app.handle_input(
        &store,
        tern_sdk::Input::Event(tern_sdk::Event::Edit(tern_sdk::wire::Edit {
            sf: Some("s1".into()),
            id: DIALOG_THINKING_ID.into(),
            from: 0,
            to: 9,
            text: "yanlış edit".into(),
            cursor: 11,
            len: 9,
            raw: serde_json::Map::new(),
        })),
    );
    app.handle_input(
        &store,
        tern_sdk::Input::Event(tern_sdk::Event::Undo(tern_sdk::wire::Undo {
            sf: Some("s1".into()),
            id: DIALOG_THINKING_ID.into(),
            raw: serde_json::Map::new(),
        })),
    );

    // Submit with Ctrl+Enter!
    app.handle_input(
        &store,
        tern_sdk::Input::Key(Key {
            ctrl: true,
            ..Key::named("enter")
        }),
    );
    assert!(app.active_pending.is_none());
    {
        let results = tool_results.lock().unwrap();
        assert_eq!(results.len(), 1);
        let (_, ref payload_str, is_err) = results[0];
        assert!(!is_err);
        assert!(payload_str.contains("\"confidence\":70"), "got {payload_str}");
        assert!(payload_str.contains("\"thinking\":\"ilk fikir\""), "got {payload_str}");
    }

    // Render AnsweredQuestion card and validate omp.session contract.
    session.render(sf, app.view()).unwrap();
    session.focus(sf, app.desired_focus_id()).unwrap();

    // 4. Test `ask_user_question` "Other" free-text input & real DIALOG_OTHER_ID focus.
    tx.send(OmpEvent::HostToolCall {
        id: "call_ask1".into(),
        name: "ask_user_question".into(),
        arguments: json!({
            "question": "Hangi örneği tercih edersin?",
            "options": [
                {"label": "HTTP/3", "value": "http3"},
                {"label": "gRPC", "value": "grpc"}
            ]
        }),
    })
    .unwrap();
    let _ = app.engine.drain_events(&store);
    app.sync_from_engine();
    app.handle_msg(&store, UiMsg::RevealCheck);
    app.handle_msg(&store, UiMsg::ToggleOther);
    assert_eq!(app.focus, FocusTarget::Other);
    assert_eq!(app.desired_focus_id(), Some(DIALOG_OTHER_ID));
    session.render(sf, app.view()).unwrap();
    session.focus(sf, app.desired_focus_id()).unwrap();
    app.handle_input(
        &store,
        tern_sdk::Input::Key(Key {
            name: "paste".into(),
            text: Some("WebTransport".into()),
            ..Key::default()
        }),
    );
    app.handle_msg(&store, UiMsg::SubmitPending);
    assert_eq!(tool_results.lock().unwrap().len(), 2);
    assert!(tool_results.lock().unwrap()[1].1.contains("WebTransport"));

    session.render(sf, app.view()).unwrap();
    session.close().unwrap();

    let mut doc = TspDoc::default();
    doc.apply(&harness.all_messages());
    let surf = doc.surface("s1");
    assert!(
        surf.validate_omp_session().is_empty(),
        "question flow omp.session errors: {:?}",
        surf.validate_omp_session()
    );
    let main_text = surf.subtree_text("main");
    assert!(main_text.contains("Güven: 70%"), "answered card should show confidence:\n{main_text}");
    assert!(main_text.contains("QUIC akışları bağımsızdır"), "answered card should show explanation");
}

#[test]
fn session_view_ask_dialog_padding_sans_inputs_markdown_options_and_latex_normalization() {
    // 1. Unit-check inline LaTeX normalization edge cases (including Turkish UTF-8 & matrices).
    assert_eq!(
        normalize_inline_latex(r"Önce $A$, sonra $B$ uygulanır: $x \\mapsto B(Ax)$"),
        r"Önce $A$, sonra $B$ uygulanır: $x \mapsto B(Ax)$"
    );
    assert_eq!(
        normalize_inline_latex(r"$x \mapsto Ax$ ve $\alpha + \beta$"),
        r"$x \mapsto Ax$ ve $\alpha + \beta$"
    );
    assert_eq!(
        normalize_inline_latex(r"`$x \\mapsto y$` kodu ve $$\begin{pmatrix} a & b \\ c & d \end{pmatrix}$$"),
        r"`$x \\mapsto y$` kodu ve $$\begin{pmatrix} a & b \\ c & d \end{pmatrix}$$"
    );
    assert_eq!(
        normalize_inline_latex(r"İçerik $\begin{cases} 1 \\ 0 \end{cases}$ değişmez"),
        r"İçerik $\begin{cases} 1 \\ 0 \end{cases}$ değişmez"
    );

    // 2. Headless TSP verification of docked probe card structure, stylesheet, sans field inputs & md options.
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_math", SessionKind::Teach, "Lineer Cebir", Mechanics::Mc)
        .unwrap();
    let (backend, tx, _prompts, _tool_results, _aborts) = MockBackend::channel();
    let engine = SessionEngine::new(&sess, backend, Some("m1".into()), Some("medium".into()), None);
    let mut app = SessionApp::new(engine, Some("m1".into()), Some("medium".into()));

    let (mut session, harness) = ScriptHarness::connect(
        Options::new()
            .app("oku")
            .feature(feature::EDIT)
            .feature(feature::UNDO)
            .feature(feature::SEND),
    );
    let sf = session
        .open(
            SurfaceOptions::inline()
                .chat(true)
                .font(Font::Sans)
                .role("omp.session"),
        )
        .unwrap();
    install_session_stylesheet(&mut session, sf).unwrap();

    tx.send(OmpEvent::HostToolCall {
        id: "call_probe_math".into(),
        name: "probe".into(),
        arguments: json!({
            "question": r"$2 \times 2$ bir $A$ matrisini düşünelim ($x \\mapsto Ax$). $AB$ hangisidir?",
            "details": r"Bileşim sırası ($B$ sonra $A$) kontrol edilir.",
            "options": [
                {"label": r"Önce $A$, sonra $B$ uygulanır: $x \\mapsto B(Ax)$", "value": "ab", "description": r"Ters sıra: $B(Ax)$"},
                {"label": r"Önce $B$, sonra $A$ uygulanır: $x \\mapsto A(Bx)$", "value": "ba"}
            ],
            "correctAnswer": "ba",
            "explanation": r"$AB(x) = A(Bx)$ olduğundan önce $B$, sonra $A$ uygulanır."
        }),
    })
    .unwrap();
    let _ = app.engine.drain_events(&store);
    app.sync_from_engine();

    session.render(sf, app.view()).unwrap();
    session.focus(sf, Some(DIALOG_THINKING_ID)).unwrap();
    session.close().unwrap();

    let mut doc = TspDoc::default();
    doc.apply(&harness.all_messages());
    let surf = doc.surface("s1");
    assert!(
        surf.validate_omp_session().is_empty(),
        "docked probe omp.session errors: {:?}",
        surf.validate_omp_session()
    );

    // Stylesheet installed with dialog padding, option cards, and sans-serif rounded inputs.
    let css = surf
        .stylesheets
        .get("oku-ui")
        .expect("oku-ui stylesheet should be installed");
    assert!(css.contains("padding: 16px 20px 18px"));
    assert!(css.contains("border-radius: 10px"));
    assert!(css.contains("var(--sans)"));

    // Padded scrollable body + hairline footer contract.
    assert_eq!(
        surf.node("dock.composer.dialog.pending.body")
            .and_then(|n| n.role()),
        Some("omp.ask.form")
    );
    assert_eq!(
        surf.node("dock.composer.dialog.pending.actions")
            .and_then(|n| n.role()),
        Some("omp.actions")
    );

    // Thinking editor uses `variant="field"` (sans-serif rounded well) and `omp.ask.note.editor`.
    let thinking = surf
        .node(DIALOG_THINKING_ID)
        .expect("thinking editor exists at DIALOG_THINKING_ID");
    assert_eq!(thinking.kind, "editor");
    assert_eq!(thinking.role(), Some("omp.ask.note.editor"));
    assert_eq!(thinking.prop_str("variant"), Some("field"));

    // Clickable option rows render labels via `md` with normalized inline LaTeX (`\mapsto`, not `\\mapsto`).
    let opt0 = surf
        .node("dock.composer.dialog.pending.body.opts-field.opts.opt-0")
        .expect("clickable option row exists");
    assert_eq!(opt0.kind, "row");
    assert_eq!(opt0.role(), Some("oku.ask.option"));
    assert_eq!(
        opt0.props
            .get("actions")
            .and_then(|a| a.get("click"))
            .and_then(Value::as_str),
        Some("click")
    );

    let opt0_md = surf
        .node("dock.composer.dialog.pending.body.opts-field.opts.opt-0.content.label")
        .expect("option label must be an md node");
    assert_eq!(opt0_md.kind, "md");
    assert_eq!(opt0_md.role(), Some("oku.ask.option.label"));
    let opt_texts: Vec<&str> = surf
        .find_by_role("oku.ask.option.label")
        .into_iter()
        .filter_map(|n| n.prop_str("text"))
        .collect();
    assert!(
        opt_texts.iter().any(|t| t.contains(r"$x \mapsto B(Ax)$")),
        "expected normalized \\mapsto in option markdown, got: {opt_texts:?}"
    );
    assert!(
        opt_texts.iter().all(|t| !t.contains(r"\\mapsto")),
        "double-escaped \\\\mapsto must not remain in option markdown: {opt_texts:?}"
    );
}

#[test]
fn session_view_practice_conclude_abort_overlay_drawer_and_slash_commands() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_proposition(
            "n_quic",
            "QUIC Akış İzolasyonu",
            "Akışlar bağımsızdır",
            &[],
            &[],
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
    let sess = store
        .create_session("s_prac", SessionKind::Practice, "QUIC Pratik", Mechanics::Mc)
        .unwrap();
    let (backend, tx, sent_prompts, _tool_results, aborts) = MockBackend::channel();
    let mut engine = SessionEngine::new(&sess, backend, Some("m1".into()), Some("low".into()), None);
    engine.plan = Some(parse_mermaid_plan("graph TD\n  hol[TCP HoL] --> mux[QUIC Mux]").unwrap());
    let mut app = SessionApp::new(engine, Some("m1".into()), Some("low".into()));

    let (mut session, harness) = ScriptHarness::connect(
        Options::new()
            .app("oku")
            .feature(feature::EDIT)
            .feature(feature::UNDO)
            .feature(feature::SEND),
    );
    let sf = session
        .open(
            SurfaceOptions::inline()
                .chat(true)
                .font(Font::Sans)
                .role("omp.session"),
        )
        .unwrap();

    // 1. Pose a practice problem -> verify mode badge, target chips, hidden modelSolution, DIALOG_ANSWER_ID focus.
    tx.send(OmpEvent::HostToolCall {
        id: "call_p1".into(),
        name: "problem".into(),
        arguments: json!({
            "statement": "QUIC ve TCP paket kaybı farkını açıkla.",
            "mode": "discrimination",
            "modelSolution": "GIZLI_MODEL_COZUM_123",
            "target": ["n_quic"]
        }),
    })
    .unwrap();
    let _ = app.engine.drain_events(&store);
    app.sync_from_engine();
    assert_eq!(app.desired_focus_id(), Some(DIALOG_ANSWER_ID));
    session.render(sf, app.view()).unwrap();
    session.focus(sf, app.desired_focus_id()).unwrap();

    let mut doc_p = TspDoc::default();
    doc_p.apply(&harness.all_messages());
    let before_conclude = doc_p.surface("s1").subtree_text("dock");
    assert!(before_conclude.contains("discrimination"));
    assert!(before_conclude.contains("n_quic"));
    assert!(
        !before_conclude.contains("GIZLI_MODEL_COZUM_123"),
        "modelSolution must remain hidden before conclude!"
    );

    // Submit problem attempt & conclude -> modelSolution + missClass + rung + retest revealed!
    app.handle_input(
        &store,
        tern_sdk::Input::Key(Key {
            name: "paste".into(),
            text: Some("QUIC akışları ayırır.".into()),
            ..Key::default()
        }),
    );
    app.handle_msg(&store, UiMsg::SubmitPending);
    tx.send(OmpEvent::HostToolCall {
        id: "call_c1".into(),
        name: "conclude".into(),
        arguments: json!({
            "outcome": "solvedWithHints",
            "verdict": "Doğru ayrım yapıldı.",
            "rung": "R2",
            "missClass": "discrimination",
            "retest": true
        }),
    })
    .unwrap();
    let _ = app.engine.drain_events(&store);
    app.sync_from_engine();
    session.render(sf, app.view()).unwrap();

    // 2. Abort active streaming turn via Escape -> reply marked interrupted + omp.assistant.abort.
    tx.send(OmpEvent::AgentStart).unwrap();
    tx.send(OmpEvent::TextDelta("Yarım kalan metin".into())).unwrap();
    let _ = app.engine.drain_events(&store);
    app.sync_from_engine();
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("escape")));
    assert_eq!(*aborts.lock().unwrap(), 1);
    assert!(!app.should_quit, "Esc while working aborts, never quits");

    // 3. Ctrl+P opens layer overlay drawer (`omp.overlay.plan`), SelectPlanNode handles full derived ID.
    app.handle_input(
        &store,
        tern_sdk::Input::Key(Key {
            ctrl: true,
            ..Key::named("p")
        }),
    );
    assert!(app.drawer_open);
    app.handle_msg(
        &store,
        UiMsg::SelectPlanNode("layer.drawer.plan-body.plan-list.mux".into()),
    );
    assert_eq!(app.selected_plan_node.as_deref(), Some("mux"));
    session.render(sf, app.view()).unwrap();

    // 4. Slash commands `/model`, `/thinking`, `/phase`, `/graph` stay local (never sent to omp!).
    let prompts_before = sent_prompts.lock().unwrap().len();
    for cmd in ["/model gpt-5", "/thinking high", "/phase teach", "/graph"] {
        app.handle_msg(&store, UiMsg::SendComposer(cmd.into()));
    }
    assert_eq!(
        sent_prompts.lock().unwrap().len(),
        prompts_before,
        "slash commands must not leak as raw chat to omp"
    );
    assert_eq!(app.engine.usage.model.as_deref(), Some("gpt-5"));
    assert_eq!(app.engine.usage.thinking.as_deref(), Some("high"));
    assert_eq!(app.engine.phase, Phase::Teach);
    assert_eq!(app.drawer_tab, DrawerTab::Graph);

    // 5. Esc closes drawer; single idle Esc arms exit (doesn't quit); second Esc quits!
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("escape")));
    assert!(!app.drawer_open);
    assert!(!app.should_quit);
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("escape")));
    assert!(!app.should_quit, "first idle Esc must only arm exit, never quit immediately");
    app.handle_input(&store, tern_sdk::Input::Key(Key::named("escape")));
    assert!(app.should_quit, "second Esc within window should quit");

    session.render(sf, app.view()).unwrap();
    session.close().unwrap();

    let mut doc = TspDoc::default();
    doc.apply(&harness.all_messages());
    let surf = doc.surface("s1");
    assert!(
        surf.validate_omp_session().is_empty(),
        "practice/abort/overlay errors: {:?}",
        surf.validate_omp_session()
    );
    let main_text = surf.subtree_text("main");
    assert!(main_text.contains("GIZLI_MODEL_COZUM_123"), "conclude must reveal modelSolution");
    assert!(main_text.contains("R2"), "conclude must show rung");
    assert!(main_text.contains("Yanıt durduruldu"), "abort must render omp.assistant.abort");
    assert!(
        surf.nodes.values().any(|n| n.prop_bool("interrupted") == Some(true)),
        "aborted reply must set interrupted=true"
    );
}

#[test]
fn session_view_resume_hydrates_prior_transcript_and_plan() {
    let store = Store::open_in_memory().unwrap();
    let sess = store
        .create_session("s_res", SessionKind::Teach, "Rust Ownership", Mechanics::Mc)
        .unwrap();
    let plan = parse_mermaid_plan("graph TD\n  own[Ownership] --> bor[Borrowing]").unwrap();
    store
        .update_session_phase_and_plan(
            &sess.id,
            Phase::Teach,
            Some(&serde_json::to_string(&plan).unwrap()),
        )
        .unwrap();
    store
        .append_message(
            "m1",
            &sess.id,
            "user",
            "text",
            &json!({ "text": "Ownership nedir?" }).to_string(),
            "Ownership nedir?",
        )
        .unwrap();
    store
        .append_message(
            "m2",
            &sess.id,
            "assistant",
            "text",
            &json!({ "text": "Her değerin tek bir sahibi vardır.", "interrupted": false }).to_string(),
            "Her değerin tek bir sahibi vardır.",
        )
        .unwrap();
    store
        .append_message(
            "m3",
            &sess.id,
            "assistant",
            "question_posed",
            &json!({ "node_id": "bor" }).to_string(),
            "bor",
        )
        .unwrap();
    let concluded_entry = EngineTranscriptEntry::ConcludedProblem {
        statement: "Borrow checker sorusu".into(),
        mode: ProblemMode::Recall,
        model_solution: "Tek mutable referans".into(),
        targets: vec!["n_bor".into()],
        payload: ConcludePayload {
            outcome: PracticeOutcome::Solved,
            verdict: "Harika".into(),
            rung: None,
            miss_class: Some(MissClass::Cue),
            retest: false,
        },
    };
    store
        .append_message(
            "m4",
            &sess.id,
            "assistant",
            "problem_concluded",
            &serde_json::to_string(&concluded_entry).unwrap(),
            "Borrow checker sorusu",
        )
        .unwrap();

    let reloaded = store.get_session(&sess.id).unwrap().unwrap();
    let (backend, _tx, _, _, _) = MockBackend::channel();
    let mut engine = SessionEngine::new(&reloaded, backend, Some("m1".into()), Some("medium".into()), None);
    engine.hydrate_from_store(&store).unwrap();
    let mut app = SessionApp::new(engine, Some("m1".into()), Some("medium".into()));
    app.drawer_open = true;
    app.sync_from_engine();

    let (mut session, harness) = ScriptHarness::connect(Options::new().app("oku"));
    let sf = session
        .open(
            SurfaceOptions::inline()
                .chat(true)
                .font(Font::Sans)
                .role("omp.session"),
        )
        .unwrap();
    session.render(sf, app.view()).unwrap();
    session.close().unwrap();

    let mut doc = TspDoc::default();
    doc.apply(&harness.all_messages());
    let surf = doc.surface("s1");
    assert!(
        surf.validate_omp_session().is_empty(),
        "resumed session omp.session errors: {:?}",
        surf.validate_omp_session()
    );
    let main_text = surf.subtree_text("main");
    assert!(main_text.contains("Ownership nedir?"));
    assert!(main_text.contains("Her değerin tek bir sahibi vardır."));
    assert!(main_text.contains("Tek mutable referans"));
    assert!(surf.node("main.welcome").is_none(), "resumed session must not show welcome");
    let layer_text = surf.subtree_text("layer");
    assert!(layer_text.contains("● Borrowing"), "plan progress should be hydrated:\n{layer_text}");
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

#[test]
fn graph_view_derived_id_select_list_props_split_grow_and_neighbor_wrap() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_proposition(
            "n1",
            "TCP HoL",
            "Single queue stalls all streams.",
            &[],
            &[],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();
    store
        .upsert_proposition(
            "n2",
            "QUIC Mux",
            "Streams recover independently.",
            &[],
            &[],
            "2026-12-01T00:01:00Z",
        )
        .unwrap();
    store
        .upsert_chain("c1", &["n1".into()], "n2", &[], "2026-12-01T00:02:00Z")
        .unwrap();

    let mut app = GraphApp::from_store(&store).unwrap();
    // Clicking a list row in Tern sends the full derived node ID (`main.split.prop-list.n2`).
    app.select("main.split.prop-list.n2".into());
    assert_eq!(app.selected_id.as_deref(), Some("n2"));

    let (mut session, harness) = ScriptHarness::connect(Options::new().app("oku"));
    let sf = session
        .open(SurfaceOptions::screen().font(Font::Sans).closable(true))
        .unwrap();
    session.render(sf, app.view()).unwrap();
    session.close().unwrap();

    let mut doc = TspDoc::default();
    doc.apply(&harness.all_messages());
    let surf = doc.surface("s1");
    assert!(surf.violations.is_empty(), "violations: {:?}", surf.violations);

    let split = surf.node("main.split").expect("split node");
    assert_eq!(split.prop_f64("grow"), Some(1.0), "split must fill screen height");

    let list = surf.node("main.split.prop-list").expect("prop-list node");
    assert_eq!(
        list.prop_str("selected"),
        Some("main.split.prop-list.n2"),
        "list must mirror selected derived item id"
    );

    let incoming = surf
        .node("main.split.detail-n2.incoming")
        .expect("incoming neighbor row");
    assert_eq!(incoming.prop_bool("wrap"), Some(true));
    assert_eq!(incoming.prop_str("gap"), Some("xs"));
}

#[test]
fn graph_view_turkish_case_folding_and_zero_match_empty_state() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_proposition(
            "n1",
            "İstanbul İşlem Akışı",
            "Çift yönlü bağlantı.",
            &["Işık Hızı".into()],
            &[],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();

    let mut app = GraphApp::from_store(&store).unwrap();
    app.filter.insert("İSTANBUL");
    assert_eq!(app.filtered_propositions().len(), 1);

    app.filter.clear();
    app.filter.insert("ışık");
    assert_eq!(app.filtered_propositions().len(), 1);

    app.filter.clear();
    app.filter.insert("işlem");
    let (mut session, harness) = ScriptHarness::connect(Options::new().app("oku"));
    let sf = session.open(SurfaceOptions::screen().font(Font::Sans)).unwrap();
    session.render(sf, app.view()).unwrap();
    let mut doc = TspDoc::default();
    doc.apply(&harness.all_messages());
    assert_eq!(
        doc.surface("s1")
            .node("main.split.prop-list")
            .and_then(|n| n.prop_str("filter")),
        Some("işlem"),
        "list should receive filter prop for <mark> highlights"
    );

    app.filter.clear();
    app.filter.insert("eslesmeyen-terim");
    session.render(sf, app.view()).unwrap();
    session.close().unwrap();

    let mut doc2 = TspDoc::default();
    doc2.apply(&harness.all_messages());
    let text = doc2.surface("s1").subtree_text("main");
    assert!(
        text.contains("Eşleşen önerme yok"),
        "expected zero-match copy, got:\n{text}"
    );
    assert!(
        !text.contains("Henüz önerme yok"),
        "should not show empty-DB onboarding when propositions exist"
    );
}

#[test]
fn graph_loop_headless_end_to_end_select_filter_undo_and_jsonl_record() {
    let store = Store::open_in_memory().unwrap();
    store
        .upsert_proposition(
            "n1",
            "TCP HoL Blocking",
            "Tek sıra tamponu tüm akışları bekletir.",
            &[],
            &[],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();
    store
        .upsert_proposition(
            "n2",
            "QUIC Akış İzolasyonu",
            "Paket kaybı yalnızca ilgili akışı etkiler.",
            &[],
            &[],
            "2026-12-01T00:01:00Z",
        )
        .unwrap();
    store
        .upsert_chain("c1", &["n1".into()], "n2", &[], "2026-12-01T00:02:00Z")
        .unwrap();

    let rec_dir = tempfile::tempdir().unwrap();
    let rec_path = rec_dir.path().join("graph.jsonl");
    let opts = Options::new()
        .app("oku")
        .version("0.1.0")
        .feature(feature::EDIT)
        .feature(feature::UNDO)
        .record(Some(rec_path.clone()));
    let (session, harness) = ScriptHarness::connect(opts);

    harness.push_select("s1", "main.split.prop-list", "main.split.prop-list.n2");
    harness.push_key_text("/");
    harness.push_key_text("izolas");
    harness.push_edit("s1", "main.graph-filter", 0, 6, "QUIC", 4, 6);
    harness.push_undo("s1", "main.graph-filter");
    harness.push_raw(b"\x1b");
    harness.push_key_text("q");

    run_graph_loop(session, &store).unwrap();

    let mut doc = TspDoc::default();
    doc.apply(&harness.all_messages());
    let hello = doc.hello.as_ref().expect("hello query sent");
    assert_eq!(hello["app"].as_str(), Some("oku"));

    let surf = doc.surface("s1");
    assert!(surf.violations.is_empty(), "TSP violations: {:?}", surf.violations);
    assert_eq!(surf.open["closable"].as_bool(), Some(true));
    assert_eq!(surf.open["font"].as_str(), Some("sans"));
    assert!(surf.closed, "surface should close cleanly on quit");
    assert!(harness.restored(), "terminal should restore on close");
    assert_eq!(surf.focus, None, "Escape should clear focus before quit");

    let filter_node = surf.node("main.graph-filter").expect("filter input");
    assert_eq!(filter_node.prop_str("text"), Some("izolas"));
    let list_node = surf.node("main.split.prop-list").expect("prop-list");
    assert_eq!(list_node.prop_str("selected"), Some("main.split.prop-list.n2"));
    assert_eq!(list_node.prop_str("filter"), Some("izolas"));
    assert!(
        surf.node("main.split.detail-n2").is_some(),
        "detail card for n2 should be mounted:\n{}",
        surf.snapshot()
    );

    let jsonl = std::fs::read_to_string(&rec_path).unwrap();
    let lines: Vec<serde_json::Value> = jsonl
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl line"))
        .collect();
    assert!(lines.iter().any(|l| l["verb"] == "o"));
    assert!(lines.iter().any(|l| l["verb"] == "f"));
    assert!(lines.iter().any(|l| l["verb"] == "x"));
}
