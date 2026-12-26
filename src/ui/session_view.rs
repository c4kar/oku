use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TryRecvError;
use std::thread;

use serde_json::json;
use tern_sdk::{
    Event, Font, Input, Options, Session, SurfaceOptions, nodes,
    ui::{self, Node, Side, SplitDir, Stick, TabsVariant, Tone, View},
    wire::feature,
};
use uuid::Uuid;

use crate::agent::AgentBackend;
use crate::agent::omp_rpc::{OmpEvent, OmpLaunchOptions, OmpRpc};
use crate::agent::tools::{
    PendingInteraction, ToolContext, ToolDispatchOutcome, ToolSideEffect, dispatch_host_tool,
    host_tool_definitions,
};
use crate::config::Config;
use crate::domain::phase::{PracticeGate, TeachEvent, advance_teach_phase};
use crate::domain::plan::{NodeStatus, PlanTree, derive_plan_statuses};
use crate::domain::question::{
    CONFIDENCE_STOPS, ConcludePayload, DEFAULT_CONFIDENCE_INDEX, ProblemPrompt, QuestionAnswer,
    QuestionPrompt, QuizType, compact_answer_for_model, grade_mc, question_needs_reveal,
    shuffle_indices,
};
use crate::prompts::{practitioner_system_prompt, prober_system_prompt, teacher_system_prompt};
use crate::store::{Mechanics, Phase, Proposition, Session as DbSession, SessionKind, Store};
use crate::ui::editor_buf::TextBuffer;

const COMPOSER_ID: &str = "dock.composer";
const THINKING_ID: &str = "main.thinking";
const ANSWER_ID: &str = "main.answer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Composer,
    Thinking,
    Answer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawerTab {
    Plan,
    Graph,
}

#[derive(Clone, Debug)]
pub enum UiMsg {
    SendComposer(String),
    Focus(FocusTarget),
    ToggleOption(usize),
    ToggleDontKnow,
    SetConfidence(usize),
    RevealCheck,
    SubmitPending,
    ToggleDrawer,
    SetDrawerTab(DrawerTab),
    SelectPlanNode(String),
    ToggleThought(usize),
    AbortTurn,
}

#[derive(Clone, Debug)]
pub enum TranscriptEntry {
    Learner(String),
    Assistant { text: String, streaming: bool },
    Thought { text: String, folded: bool },
    Notice(String),
    AnsweredSummary { question: String, detail: String },
    ConcludedProblem { statement: String, payload: ConcludePayload },
}

#[derive(Clone, Debug)]
pub struct ActiveQuestion {
    pub prompt: QuestionPrompt,
    pub display_order: Vec<usize>,
    pub selected: BTreeSet<usize>,
    pub dont_know: bool,
    pub confidence_idx: usize,
    pub revealed: bool,
    pub thinking: TextBuffer,
    pub answer: TextBuffer,
}

impl ActiveQuestion {
    pub fn new(prompt: QuestionPrompt, phase: Phase) -> Self {
        let display_order = if matches!(prompt.tool_name.as_str(), "probe" | "quiz") {
            shuffle_indices(prompt.options.len(), &prompt.tool_call_id)
        } else {
            (0..prompt.options.len()).collect()
        };
        let revealed = !question_needs_reveal(&prompt.tool_name, prompt.quiz_type, phase);
        Self {
            prompt,
            display_order,
            selected: BTreeSet::new(),
            dont_know: false,
            confidence_idx: DEFAULT_CONFIDENCE_INDEX,
            revealed,
            thinking: TextBuffer::default(),
            answer: TextBuffer::default(),
        }
    }

    pub fn is_graded_mc(&self) -> bool {
        matches!(self.prompt.tool_name.as_str(), "probe" | "quiz")
    }

    pub fn has_options(&self) -> bool {
        !self.prompt.options.is_empty()
    }

    pub fn build_answer(&self) -> QuestionAnswer {
        let mut selected_indices_authored = Vec::new();
        let mut selected_values = Vec::new();
        let mut selected_labels = Vec::new();
        if !self.dont_know {
            for &display_idx in &self.selected {
                if let Some(&orig_idx) = self.display_order.get(display_idx)
                    && let Some(opt) = self.prompt.options.get(orig_idx)
                {
                    selected_indices_authored.push(orig_idx);
                    selected_values.push(opt.value.clone());
                    selected_labels.push(opt.label.clone());
                }
            }
        }
        let correct = if self.is_graded_mc() {
            let correct_indices: Vec<usize> = self
                .prompt
                .options
                .iter()
                .enumerate()
                .filter(|(_, opt)| {
                    self.prompt
                        .correct_answers
                        .iter()
                        .any(|c| c == &opt.value || c == &opt.label)
                })
                .map(|(i, _)| i)
                .collect();
            Some(grade_mc(
                &selected_indices_authored,
                &correct_indices,
                self.dont_know,
            ))
        } else {
            None
        };
        let confidence = if self.is_graded_mc() && !self.dont_know {
            Some(CONFIDENCE_STOPS[self.confidence_idx])
        } else {
            None
        };
        let free_text = if !self.has_options() && !self.answer.text.trim().is_empty() {
            Some(self.answer.text.trim().to_owned())
        } else {
            None
        };
        let thinking = if !self.thinking.text.trim().is_empty() {
            Some(self.thinking.text.trim().to_owned())
        } else {
            None
        };

        QuestionAnswer {
            selected_values,
            selected_labels,
            free_text,
            dont_know: self.dont_know,
            correct,
            confidence,
            thinking,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ActiveProblem {
    pub prompt: ProblemPrompt,
    pub answer: TextBuffer,
    pub thinking: TextBuffer,
}

#[derive(Clone, Debug)]
pub enum ActiveInteraction {
    Question(ActiveQuestion),
    Problem(ActiveProblem),
}

pub struct SessionApp {
    pub session_id: String,
    pub kind: SessionKind,
    pub phase: Phase,
    pub mechanics: Mechanics,
    pub title: String,
    pub plan: Option<PlanTree>,
    pub tagged_node_ids: Vec<String>,
    pub practice_gate: PracticeGate,
    pub transcript: Vec<TranscriptEntry>,
    pub pending: Option<ActiveInteraction>,
    pub composer: TextBuffer,
    pub focus: FocusTarget,
    pub drawer_open: bool,
    pub drawer_tab: DrawerTab,
    pub working: bool,
    pub model_label: String,
    pub thinking_label: String,
}

impl SessionApp {
    pub fn from_session(session: &DbSession, model_label: String, thinking_label: String) -> Self {
        let plan = session
            .plan_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<PlanTree>(s).ok());
        Self {
            session_id: session.id.clone(),
            kind: session.kind,
            phase: session.phase,
            mechanics: session.mechanics,
            title: session.title.clone(),
            plan,
            tagged_node_ids: Vec::new(),
            practice_gate: PracticeGate::default(),
            transcript: Vec::new(),
            pending: None,
            composer: TextBuffer::default(),
            focus: FocusTarget::Composer,
            drawer_open: false,
            drawer_tab: DrawerTab::Plan,
            working: false,
            model_label,
            thinking_label,
        }
    }

    pub fn view(&self, propositions: &[Proposition]) -> View<UiMsg> {
        let mut main_children: Vec<Node<UiMsg>> = Vec::new();
        for (i, entry) in self.transcript.iter().enumerate() {
            match entry {
                TranscriptEntry::Learner(text) => {
                    main_children.push(
                        ui::card()
                            .key(format!("msg-{i}"))
                            .tone("user")
                            .prop("chatPart", "prompt")
                            .child(ui::md(text.clone()).key("md"))
                            .into(),
                    );
                }
                TranscriptEntry::Assistant { text, streaming } => {
                    main_children.push(
                        ui::card()
                            .key(format!("msg-{i}"))
                            .variant("bare")
                            .prop("chatPart", "reply")
                            .prop("live", *streaming)
                            .child(ui::md(text.clone()).key("md").stream(*streaming))
                            .into(),
                    );
                }
                TranscriptEntry::Thought { text, folded } => {
                    let toggle_btn = ui::button(if *folded {
                        "▸ Düşünce (aç)"
                    } else {
                        "▾ Düşünce (kapat)"
                    })
                    .key("toggle")
                    .variant("quiet")
                    .size("sm")
                    .on_click(UiMsg::ToggleThought(i));
                    let mut card = ui::card()
                        .key(format!("thought-{i}"))
                        .variant("bare")
                        .prop("chatPart", "thought")
                        .prop("folded", *folded)
                        .child(toggle_btn);
                    if !*folded {
                        card = card.child(ui::md(text.clone()).key("tmd"));
                    }
                    main_children.push(card.into());
                }
                TranscriptEntry::Notice(text) => {
                    main_children.push(
                        ui::text(text.clone())
                            .key(format!("notice-{i}"))
                            .prop("chatPart", "notice")
                            .into(),
                    );
                }
                TranscriptEntry::AnsweredSummary { question, detail } => {
                    main_children.push(
                        ui::card()
                            .key(format!("ans-{i}"))
                            .head(question.clone())
                            .child(ui::md(detail.clone()).key("d"))
                            .into(),
                    );
                }
                TranscriptEntry::ConcludedProblem { statement, payload } => {
                    let verdict = format!(
                        "**Sonuç:** {:?} · **Yeniden test:** {}\n\n{}",
                        payload.outcome,
                        if payload.retest { "evet" } else { "hayır" },
                        payload.verdict
                    );
                    main_children.push(
                        ui::card()
                            .key(format!("prob-{i}"))
                            .head(format!("Problem · {}", statement))
                            .child(ui::md(verdict).key("v"))
                            .into(),
                    );
                }
            }
        }

        if let Some(ref pending) = self.pending {
            main_children.push(self.render_pending(pending));
        }

        if self.working {
            main_children.push(
                ui::text("Düşünüyor…")
                    .key("working")
                    .prop("chatPart", "working")
                    .into(),
            );
        }

        let transcript_scroll: Node<UiMsg> = ui::scroll()
            .key("transcript")
            .stick(Stick::End)
            .children(main_children)
            .into();

        let main_node: Node<UiMsg> = if self.drawer_open {
            ui::split()
                .key("workspace")
                .dir(SplitDir::Row)
                .sizes(vec![0.66, 0.34])
                .child(transcript_scroll)
                .child(self.render_drawer(propositions))
                .into()
        } else {
            transcript_scroll
        };

        let composer = ui::editor()
            .key("composer")
            .text(self.composer.text.clone())
            .cursor(self.composer.utf16_cursor())
            .placeholder("Soru sor veya yanıt yaz… (Enter gönderir, Ctrl+P Plan/Graph)")
            .sendable(true)
            .prop("composerPart", "composer")
            .on_send(|text| UiMsg::SendComposer(text.to_owned()))
            .on_focus(UiMsg::Focus(FocusTarget::Composer));

        let bar = ui::status()
            .key("bar")
            .prop("composerPart", "bar")
            .child(ui::seg(format!("oku · {}", self.phase.as_str())).icon("book"))
            .child(ui::seg(format!(
                "{} · {}",
                self.model_label, self.thinking_label
            )))
            .child(
                ui::seg(if self.drawer_open {
                    "Ctrl+P paneli gizle"
                } else {
                    "Ctrl+P Plan/Graph"
                })
                .side(Side::Right)
                .tone(Tone::Muted),
            );

        View::new()
            .main(main_node)
            .dock(nodes![composer, bar])
    }

    fn render_pending(&self, pending: &ActiveInteraction) -> Node<UiMsg> {
        match pending {
            ActiveInteraction::Question(q) => {
                let title = match (&q.prompt.quiz_type, &q.prompt.node_id) {
                    (Some(QuizType::Predict), Some(nid)) => format!("Predict · {nid}"),
                    (Some(QuizType::Check), Some(nid)) => format!("Check · {nid}"),
                    _ => q.prompt.tool_name.clone(),
                };
                let mut card = ui::card()
                    .key(format!("pending-{}", q.prompt.tool_call_id))
                    .head(title);

                if !q.revealed {
                    card = card
                        .child(ui::text("Hazır olduğunda soruyu aç:"))
                        .child(
                            ui::button("Soruyu göster")
                                .key("reveal")
                                .variant("primary")
                                .on_click(UiMsg::RevealCheck),
                        );
                    return card.into();
                }

                card = card.child(ui::md(q.prompt.question.clone()).key("qtext"));
                if let Some(ref details) = q.prompt.details {
                    card = card.child(ui::md(details.clone()).key("qdet"));
                }

                if q.has_options() {
                    let mut opts_col = ui::col().key("opts");
                    for (disp_idx, &orig_idx) in q.display_order.iter().enumerate() {
                        let opt = &q.prompt.options[orig_idx];
                        let active = !q.dont_know && q.selected.contains(&disp_idx);
                        opts_col = opts_col.child(
                            ui::button(format!("[{}] {}", disp_idx + 1, opt.label))
                                .key(format!("opt-{disp_idx}"))
                                .variant(if active { "primary" } else { "quiet" })
                                .on(active)
                                .on_click(UiMsg::ToggleOption(disp_idx)),
                        );
                    }
                    if q.is_graded_mc() {
                        let dk_idx = q.display_order.len() + 1;
                        opts_col = opts_col.child(
                            ui::button(format!("[{dk_idx}] Bilmiyorum"))
                                .key("opt-dk")
                                .variant(if q.dont_know { "primary" } else { "quiet" })
                                .on(q.dont_know)
                                .on_click(UiMsg::ToggleDontKnow),
                        );
                    }
                    card = card.child(opts_col);
                } else {
                    card = card.child(
                        ui::editor()
                            .key("answer")
                            .text(q.answer.text.clone())
                            .cursor(q.answer.utf16_cursor())
                            .placeholder("Cevabını kendi sözlerinle yaz…")
                            .on_focus(UiMsg::Focus(FocusTarget::Answer)),
                    );
                }

                // Confidence selector is hidden when "Bilmiyorum" is chosen.
                if q.is_graded_mc() && !q.dont_know {
                    let mut conf_tabs = ui::tabs()
                        .key("confidence")
                        .variant(TabsVariant::Segmented)
                        .active(q.confidence_idx.to_string())
                        .on_select(|id| {
                            UiMsg::SetConfidence(id.parse::<usize>().unwrap_or(DEFAULT_CONFIDENCE_INDEX))
                        });
                    for (idx, pct) in CONFIDENCE_STOPS.iter().enumerate() {
                        conf_tabs = conf_tabs.tab(idx.to_string(), format!("{pct}%"));
                    }
                    card = card.child(ui::row().key("conf-row").child(ui::text("Güven:")).child(conf_tabs));
                }

                card = card
                    .child(ui::text("Düşüncen (opsiyonel):"))
                    .child(
                        ui::editor()
                            .key("thinking")
                            .text(q.thinking.text.clone())
                            .cursor(q.thinking.utf16_cursor())
                            .placeholder("Akıl yürütmen, tereddütlerin veya tahminin…")
                            .on_focus(UiMsg::Focus(FocusTarget::Thinking)),
                    )
                    .child(
                        ui::button("Gönder")
                            .key("submit-pending")
                            .variant("primary")
                            .keys(["ctrl+enter"])
                            .on_click(UiMsg::SubmitPending),
                    );
                card.into()
            }
            ActiveInteraction::Problem(p) => ui::card()
                .key(format!("pending-{}", p.prompt.tool_call_id))
                .head(format!("Problem · {:?}", p.prompt.mode))
                .child(ui::md(p.prompt.statement.clone()).key("stmt"))
                .child(ui::text("Çözümün:"))
                .child(
                    ui::editor()
                        .key("answer")
                        .text(p.answer.text.clone())
                        .cursor(p.answer.utf16_cursor())
                        .placeholder("Çözümünü yaz…")
                        .on_focus(UiMsg::Focus(FocusTarget::Answer)),
                )
                .child(ui::text("Düşüncen (opsiyonel):"))
                .child(
                    ui::editor()
                        .key("thinking")
                        .text(p.thinking.text.clone())
                        .cursor(p.thinking.utf16_cursor())
                        .placeholder("Nasıl yaklaştın?")
                        .on_focus(UiMsg::Focus(FocusTarget::Thinking)),
                )
                .child(
                    ui::button("Çözümü Gönder")
                        .key("submit-pending")
                        .variant("primary")
                        .keys(["ctrl+enter"])
                        .on_click(UiMsg::SubmitPending),
                )
                .into(),
        }
    }

    fn render_drawer(&self, propositions: &[Proposition]) -> Node<UiMsg> {
        let tabs = ui::tabs()
            .key("drawer-tabs")
            .variant(TabsVariant::Segmented)
            .active(match self.drawer_tab {
                DrawerTab::Plan => "plan",
                DrawerTab::Graph => "graph",
            })
            .tab("plan", "Plan")
            .tab("graph", "Graph")
            .on_select(|id| {
                if id == "graph" {
                    UiMsg::SetDrawerTab(DrawerTab::Graph)
                } else {
                    UiMsg::SetDrawerTab(DrawerTab::Plan)
                }
            });

        let body: Node<UiMsg> = match self.drawer_tab {
            DrawerTab::Plan => match &self.plan {
                Some(tree) => {
                    let refs: Vec<&str> = self.tagged_node_ids.iter().map(String::as_str).collect();
                    let statuses = derive_plan_statuses(tree, &refs);
                    let md_block = ui::md(format!("```mermaid\n{}```", tree.to_mermaid())).key("plan-md");
                    let items = tree.nodes.iter().map(|n| {
                        let mark = match statuses.get(&n.id).copied().unwrap_or(NodeStatus::Upcoming) {
                            NodeStatus::Current => "●",
                            NodeStatus::Visited => "✓",
                            NodeStatus::Upcoming => "○",
                        };
                        ui::item(format!("{mark} {}", n.title))
                            .key(n.id.clone())
                            .detail(n.id.clone())
                    });
                    ui::col()
                        .key("plan-body")
                        .child(md_block)
                        .child(
                            ui::list()
                                .key("plan-list")
                                .children(items)
                                .on_select(|id| UiMsg::SelectPlanNode(id.to_owned())),
                        )
                        .into()
                }
                None => ui::text("Henüz plan oluşturulmadı.").key("no-plan").into(),
            },
            DrawerTab::Graph => {
                if propositions.is_empty() {
                    ui::text("Bu oturuma bağlı önerme yok.").key("no-props").into()
                } else {
                    let items = propositions.iter().map(|p| {
                        ui::item(p.name.clone())
                            .key(p.id.clone())
                            .detail(p.id.clone())
                    });
                    ui::list().key("drawer-graph-list").children(items).into()
                }
            }
        };

        ui::card()
            .key("drawer")
            .head("Çalışma Paneli")
            .end(
                ui::button("×")
                    .key("drawer-close")
                    .variant("quiet")
                    .size("sm")
                    .on_click(UiMsg::ToggleDrawer),
            )
            .child(tabs)
            .child(body)
            .into()
    }

    pub fn append_text_delta(&mut self, delta: &str) {
        if let Some(TranscriptEntry::Assistant { text, streaming }) = self.transcript.last_mut()
            && *streaming
        {
            text.push_str(delta);
            return;
        }
        self.transcript.push(TranscriptEntry::Assistant {
            text: delta.to_owned(),
            streaming: true,
        });
    }

    pub fn append_thought_delta(&mut self, delta: &str) {
        if let Some(TranscriptEntry::Thought { text, .. }) = self.transcript.last_mut() {
            text.push_str(delta);
            return;
        }
        self.transcript.push(TranscriptEntry::Thought {
            text: delta.to_owned(),
            folded: true,
        });
    }

    pub fn finish_streaming(&mut self) {
        for entry in &mut self.transcript {
            if let TranscriptEntry::Assistant { streaming, .. } = entry {
                *streaming = false;
            }
        }
        self.working = false;
    }

    fn active_buffer_mut(&mut self) -> Option<&mut TextBuffer> {
        match (self.focus, self.pending.as_mut()) {
            (FocusTarget::Composer, _) => Some(&mut self.composer),
            (FocusTarget::Thinking, Some(ActiveInteraction::Question(q))) => Some(&mut q.thinking),
            (FocusTarget::Thinking, Some(ActiveInteraction::Problem(p))) => Some(&mut p.thinking),
            (FocusTarget::Answer, Some(ActiveInteraction::Question(q))) => Some(&mut q.answer),
            (FocusTarget::Answer, Some(ActiveInteraction::Problem(p))) => Some(&mut p.answer),
            _ => Some(&mut self.composer),
        }
    }

    fn focus_id(&self) -> &'static str {
        match self.focus {
            FocusTarget::Composer => COMPOSER_ID,
            FocusTarget::Thinking => THINKING_ID,
            FocusTarget::Answer => ANSWER_ID,
        }
    }

    fn cycle_focus(&mut self, reverse: bool) {
        let mut ring = vec![FocusTarget::Composer];
        if let Some(ref pending) = self.pending {
            match pending {
                ActiveInteraction::Question(q) if q.revealed => {
                    if !q.has_options() {
                        ring.push(FocusTarget::Answer);
                    }
                    ring.push(FocusTarget::Thinking);
                }
                ActiveInteraction::Problem(_) => {
                    ring.push(FocusTarget::Answer);
                    ring.push(FocusTarget::Thinking);
                }
                _ => {}
            }
        }
        let pos = ring.iter().position(|&f| f == self.focus).unwrap_or(0);
        let next = if reverse {
            (pos + ring.len() - 1) % ring.len()
        } else {
            (pos + 1) % ring.len()
        };
        self.focus = ring[next];
    }
}

pub fn run_session_surface(
    cfg: &Config,
    store: &Store,
    db_session: &DbSession,
    model: Option<String>,
    thinking: Option<String>,
    initial_topic: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(omp_bin) = cfg.omp_bin.clone() else {
        return Err("`omp` binary bulunamadı. PATH'e ekleyin veya OMP_BIN ayarlayın.".into());
    };

    let Some(mut session) = Session::<UiMsg>::connect(
        Options::new()
            .feature(feature::EDIT)
            .feature(feature::UNDO)
            .feature(feature::SEND)
            .feature(feature::PACE),
    )?
    else {
        return Err(
            "Oku etkileşimli öğrenme arayüzü Tern Surface Protocol gerektirir; Tern içinde çalıştırın."
                .into(),
        );
    };

    let sf = session.open(
        SurfaceOptions::inline()
            .chat(true)
            .font(Font::Sans)
            .role("omp.session")
            .title(format!("Oku · {}", db_session.title)),
    )?;

    let waker = session.waker();
    let wake_fn = move || {
        if let Some(ref w) = waker {
            w.wake();
        }
    };

    let mut app = SessionApp::from_session(
        db_session,
        model.clone().unwrap_or_else(|| "omp default".into()),
        thinking.clone().unwrap_or_else(|| "default".into()),
    );

    let system_prompt = build_phase_prompt(&app);
    let mut rpc = OmpRpc::spawn(
        &OmpLaunchOptions {
            omp_bin,
            cwd: std::env::current_dir().ok(),
            system_prompt,
            session_dir: Some(cfg.omp_session_dir.clone()),
            model: model.clone(),
            thinking: thinking.clone(),
            smol: false,
            continue_session: false,
            no_session: false,
        },
        wake_fn.clone(),
    )?;
    rpc.set_host_tools(&host_tool_definitions(app.phase, app.mechanics, true));
    rpc.set_event_filter();

    if let Some(topic) = initial_topic {
        let msg = format!("Konu: {topic}");
        app.transcript.push(TranscriptEntry::Learner(msg.clone()));
        let _ = store.append_message(
            &Uuid::new_v4().to_string(),
            &app.session_id,
            "user",
            "text",
            &json!({ "text": msg }).to_string(),
            &msg,
        );
        app.working = true;
        rpc.send_prompt(&msg);
    }

    let props = store.list_propositions().unwrap_or_default();
    session.render(sf, app.view(&props))?;
    session.focus(sf, Some(COMPOSER_ID))?;

    let extraction_in_flight = Arc::new(AtomicBool::new(false));

    loop {
        // Drain pending omp events first.
        let mut need_relaunch = false;
        let mut trigger_extract = false;
        loop {
            match rpc.receiver().try_recv() {
                Ok(ev) => {
                    if matches!(ev, OmpEvent::AgentEnd) && app.kind == SessionKind::Teach {
                        trigger_extract = true;
                    }
                    handle_omp_event(ev, store, &mut app, &mut rpc, &mut need_relaunch);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if trigger_extract && extraction_in_flight.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            let bg_cfg = cfg.clone();
            let bg_session_id = app.session_id.clone();
            let flag = Arc::clone(&extraction_in_flight);
            let _ = thread::Builder::new()
                .name("oku-extract".into())
                .spawn(move || {
                    if let Ok(mut bg_store) = Store::open(&bg_cfg.db_path)
                        && let Err(err) = crate::extract::extract_with_omp_smol(
                            &bg_cfg,
                            &mut bg_store,
                            &bg_session_id,
                            crate::extract::DEFAULT_EXTRACTION_CHUNK_TOKENS,
                        )
                    {
                        tracing::warn!(%err, "background graph extraction failed");
                    }
                    flag.store(false, Ordering::SeqCst);
                });
        }
        if need_relaunch {
            let new_prompt = build_phase_prompt(&app);
            rpc = OmpRpc::spawn(
                &OmpLaunchOptions {
                    omp_bin: cfg.omp_bin.clone().unwrap(),
                    cwd: std::env::current_dir().ok(),
                    system_prompt: new_prompt,
                    session_dir: Some(cfg.omp_session_dir.clone()),
                    model: model.clone(),
                    thinking: thinking.clone(),
                    smol: false,
                    continue_session: false,
                    no_session: false,
                },
                wake_fn.clone(),
            )?;
            rpc.set_host_tools(&host_tool_definitions(app.phase, app.mechanics, true));
            rpc.set_event_filter();
            app.working = true;
            rpc.send_prompt("Probing finished. Please create the Mermaid learning plan with `plan_init` and introduce the roadmap.");
        }

        let props = store.list_propositions().unwrap_or_default();
        session.render(sf, app.view(&props))?;

        let Some(input) = session.next(None)? else {
            continue;
        };

        let mut should_quit = false;
        match input {
            Input::Msg(msg, _) => match msg {
                UiMsg::SendComposer(text) => {
                    handle_composer_send(text, store, &mut app, &mut rpc, &mut should_quit);
                }
                UiMsg::Focus(target) => {
                    app.focus = target;
                    session.focus(sf, Some(app.focus_id()))?;
                }
                UiMsg::ToggleOption(idx) => {
                    if let Some(ActiveInteraction::Question(ref mut q)) = app.pending {
                        q.dont_know = false;
                        if q.prompt.multi_select {
                            if !q.selected.insert(idx) {
                                q.selected.remove(&idx);
                            }
                        } else {
                            q.selected.clear();
                            q.selected.insert(idx);
                        }
                    }
                }
                UiMsg::ToggleDontKnow => {
                    if let Some(ActiveInteraction::Question(ref mut q)) = app.pending {
                        q.dont_know = !q.dont_know;
                        if q.dont_know {
                            q.selected.clear();
                        }
                    }
                }
                UiMsg::SetConfidence(idx) => {
                    if let Some(ActiveInteraction::Question(ref mut q)) = app.pending {
                        q.confidence_idx = idx.min(CONFIDENCE_STOPS.len() - 1);
                    }
                }
                UiMsg::RevealCheck => {
                    if let Some(ActiveInteraction::Question(ref mut q)) = app.pending {
                        q.revealed = true;
                    }
                }
                UiMsg::SubmitPending => {
                    submit_pending(store, &mut app, &mut rpc);
                    session.focus(sf, Some(COMPOSER_ID))?;
                }
                UiMsg::ToggleDrawer => app.drawer_open = !app.drawer_open,
                UiMsg::SetDrawerTab(tab) => app.drawer_tab = tab,
                UiMsg::SelectPlanNode(_) => {}
                UiMsg::ToggleThought(idx) => {
                    if let Some(TranscriptEntry::Thought { folded, .. }) =
                        app.transcript.get_mut(idx)
                    {
                        *folded = !*folded;
                    }
                }
                UiMsg::AbortTurn => {
                    rpc.abort();
                    app.finish_streaming();
                }
            },
            Input::Event(Event::Edit(ev)) => {
                if let Some(buf) = app.active_buffer_mut() {
                    buf.apply_utf16_edit(ev.from, ev.to, &ev.text, ev.cursor, ev.len);
                }
            }
            Input::Key(key) => {
                if key.is("ctrl+c") {
                    should_quit = true;
                } else if key.is("ctrl+p") {
                    app.drawer_open = !app.drawer_open;
                } else if key.is("ctrl+enter") && app.pending.is_some() {
                    submit_pending(store, &mut app, &mut rpc);
                    session.focus(sf, Some(COMPOSER_ID))?;
                } else if key.is("escape") {
                    if app.working {
                        rpc.abort();
                        app.finish_streaming();
                    } else if app.drawer_open {
                        app.drawer_open = false;
                    } else {
                        should_quit = true;
                    }
                } else if key.is("tab") {
                    app.cycle_focus(false);
                    session.focus(sf, Some(app.focus_id()))?;
                } else if key.is("shift+tab") {
                    app.cycle_focus(true);
                    session.focus(sf, Some(app.focus_id()))?;
                } else if key.name == "enter" && !key.shift && !key.alt && app.focus == FocusTarget::Composer {
                    let text = app.composer.take();
                    handle_composer_send(text, store, &mut app, &mut rpc, &mut should_quit);
                } else if key.name == "enter" {
                    if let Some(buf) = app.active_buffer_mut() {
                        buf.insert("\n");
                    }
                } else {
                    match key.name.as_str() {
                        "backspace" => {
                            if let Some(buf) = app.active_buffer_mut() {
                                buf.backspace();
                            }
                        }
                        "delete" => {
                            if let Some(buf) = app.active_buffer_mut() {
                                buf.delete();
                            }
                        }
                        "left" => {
                            if let Some(buf) = app.active_buffer_mut() {
                                buf.move_left();
                            }
                        }
                        "right" => {
                            if let Some(buf) = app.active_buffer_mut() {
                                buf.move_right();
                            }
                        }
                        "home" => {
                            if let Some(buf) = app.active_buffer_mut() {
                                buf.home();
                            }
                        }
                        "end" => {
                            if let Some(buf) = app.active_buffer_mut() {
                                buf.end();
                            }
                        }
                        _ if !key.ctrl && !key.alt && !key.meta => {
                            if let Some(ref text) = key.text
                                && !text.is_empty()
                                && let Some(buf) = app.active_buffer_mut()
                            {
                                buf.insert(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        if should_quit {
            break;
        }
    }

    session.close()?;
    Ok(())
}

fn build_phase_prompt(app: &SessionApp) -> String {
    match app.phase {
        Phase::Probe => prober_system_prompt(app.mechanics, true),
        Phase::Plan | Phase::Teach => {
            let plan_m = app.plan.as_ref().map(PlanTree::to_mermaid);
            teacher_system_prompt(app.mechanics, plan_m.as_deref())
        }
        Phase::Practice => practitioner_system_prompt(true),
    }
}

fn handle_composer_send(
    raw: String,
    store: &Store,
    app: &mut SessionApp,
    rpc: &mut OmpRpc,
    should_quit: &mut bool,
) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    match trimmed {
        "/quit" | "/exit" => {
            *should_quit = true;
            return;
        }
        "/plan" => {
            app.drawer_open = true;
            app.drawer_tab = DrawerTab::Plan;
            return;
        }
        "/graph" => {
            app.drawer_open = true;
            app.drawer_tab = DrawerTab::Graph;
            return;
        }
        _ => {}
    }
    app.transcript
        .push(TranscriptEntry::Learner(trimmed.to_owned()));
    let _ = store.append_message(
        &Uuid::new_v4().to_string(),
        &app.session_id,
        "user",
        "text",
        &json!({ "text": trimmed }).to_string(),
        trimmed,
    );
    app.working = true;
    rpc.send_prompt(trimmed);
}

fn handle_omp_event(
    ev: OmpEvent,
    store: &Store,
    app: &mut SessionApp,
    rpc: &mut OmpRpc,
    need_relaunch: &mut bool,
) {
    match ev {
        OmpEvent::AgentStart => app.working = true,
        OmpEvent::TextDelta(delta) => app.append_text_delta(&delta),
        OmpEvent::ThoughtDelta(delta) => app.append_thought_delta(&delta),
        OmpEvent::HostToolCall {
            id,
            name,
            arguments,
        } => {
            let outcome = dispatch_host_tool(
                &mut ToolContext {
                    store,
                    phase: app.phase,
                    current_plan: app.plan.as_ref(),
                    practice_gate: &mut app.practice_gate,
                    has_unresolved_question: app.pending.is_some(),
                },
                &id,
                &name,
                &arguments,
            );
            match outcome {
                ToolDispatchOutcome::Immediate {
                    content,
                    details,
                    is_error,
                    side_effect,
                } => {
                    if let Some(effect) = side_effect {
                        match effect {
                            ToolSideEffect::ProbeDone { summary } => {
                                app.phase =
                                    advance_teach_phase(app.phase, &TeachEvent::ProbeDone);
                                let _ = store.update_session_phase_and_plan(
                                    &app.session_id,
                                    app.phase,
                                    None,
                                );
                                app.transcript.push(TranscriptEntry::Notice(format!(
                                    "Ölçme tamamlandı: {summary}"
                                )));
                                *need_relaunch = true;
                            }
                            ToolSideEffect::PlanUpdated { tree } => {
                                let json_s = serde_json::to_string(&tree).ok();
                                let _ = store.update_session_phase_and_plan(
                                    &app.session_id,
                                    app.phase,
                                    json_s.as_deref(),
                                );
                                app.plan = Some(tree);
                                app.drawer_open = true;
                                app.drawer_tab = DrawerTab::Plan;
                            }
                            ToolSideEffect::ProblemConcluded { payload } => {
                                app.transcript.push(TranscriptEntry::ConcludedProblem {
                                    statement: "Tamamlandı".into(),
                                    payload,
                                });
                            }
                        }
                    }
                    rpc.send_host_tool_result(&id, &content, &details, is_error);
                }
                ToolDispatchOutcome::AwaitLearner(PendingInteraction::Question(prompt)) => {
                    if let Some(ref nid) = prompt.node_id {
                        app.tagged_node_ids.push(nid.clone());
                        let next_phase = advance_teach_phase(
                            app.phase,
                            &TeachEvent::TaggedTeachQuestion {
                                node_id: nid.clone(),
                            },
                        );
                        if next_phase != app.phase {
                            app.phase = next_phase;
                            let plan_s = app
                                .plan
                                .as_ref()
                                .and_then(|p| serde_json::to_string(p).ok());
                            let _ = store.update_session_phase_and_plan(
                                &app.session_id,
                                app.phase,
                                plan_s.as_deref(),
                            );
                        }
                    }
                    app.working = false;
                    app.pending = Some(ActiveInteraction::Question(ActiveQuestion::new(
                        prompt, app.phase,
                    )));
                }
                ToolDispatchOutcome::AwaitLearner(PendingInteraction::Problem(prompt)) => {
                    app.working = false;
                    app.pending = Some(ActiveInteraction::Problem(ActiveProblem {
                        prompt,
                        answer: TextBuffer::default(),
                        thinking: TextBuffer::default(),
                    }));
                }
            }
        }
        OmpEvent::AgentEnd => {
            if let Some(TranscriptEntry::Assistant { text, streaming: true }) =
                app.transcript.last()
            {
                let saved = text.clone();
                let _ = store.append_message(
                    &Uuid::new_v4().to_string(),
                    &app.session_id,
                    "assistant",
                    "text",
                    &json!({ "text": saved }).to_string(),
                    &saved,
                );
            }
            app.finish_streaming();
        }
        OmpEvent::Ended(reason) => {
            app.finish_streaming();
            app.transcript
                .push(TranscriptEntry::Notice(format!("omp sonlandı: {reason}")));
        }
        _ => {}
    }
}

fn submit_pending(store: &Store, app: &mut SessionApp, rpc: &mut OmpRpc) {
    let Some(pending) = app.pending.take() else {
        return;
    };
    app.focus = FocusTarget::Composer;
    match pending {
        ActiveInteraction::Question(q) => {
            let answer = q.build_answer();
            let compact = compact_answer_for_model(&q.prompt.tool_name, &answer);
            let detail = match (answer.dont_know, answer.correct) {
                (true, _) => "Bilmiyorum".into(),
                (false, Some(true)) => "Doğru".into(),
                (false, Some(false)) => q
                    .prompt
                    .explanation
                    .clone()
                    .unwrap_or_else(|| "Yanlış".into()),
                (false, None) => answer
                    .free_text
                    .clone()
                    .unwrap_or_else(|| answer.selected_labels.join(", ")),
            };
            app.transcript.push(TranscriptEntry::AnsweredSummary {
                question: q.prompt.question.clone(),
                detail: detail.clone(),
            });
            let _ = store.append_message(
                &Uuid::new_v4().to_string(),
                &app.session_id,
                "user",
                "answer",
                &compact.to_string(),
                &detail,
            );
            app.working = true;
            rpc.send_host_tool_result(
                &q.prompt.tool_call_id,
                &compact.to_string(),
                &compact,
                false,
            );
        }
        ActiveInteraction::Problem(p) => {
            let payload = json!({
                "answer": p.answer.text.trim(),
                "thinking": p.thinking.text.trim(),
            });
            app.transcript.push(TranscriptEntry::AnsweredSummary {
                question: p.prompt.statement.clone(),
                detail: p.answer.text.trim().to_owned(),
            });
            let _ = store.append_message(
                &Uuid::new_v4().to_string(),
                &app.session_id,
                "user",
                "problem_attempt",
                &payload.to_string(),
                p.answer.text.trim(),
            );
            app.working = true;
            rpc.send_host_tool_result(
                &p.prompt.tool_call_id,
                &payload.to_string(),
                &payload,
                false,
            );
        }
    }
}
