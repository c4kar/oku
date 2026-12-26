use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use tern_sdk::{
    Event, Font, Input, Options, Session, Surface, SurfaceOptions,
    ui::{self, InputVariant, Node, Span, TabsVariant, Transition, View},
    wire::{Edit, feature},
};

use crate::agent::AgentBackend;
use crate::agent::engine::{
    EngineAction, EngineTranscriptEntry, NoticeTone, SessionEngine, SessionSpawnSpec,
    ToolExecStatus, spawn_omp_for_session,
};
use crate::agent::tools::PendingInteraction;
use crate::agent::trace::TraceLogger;
use crate::config::Config;
use crate::domain::plan::{NodeStatus, derive_plan_statuses};
use crate::domain::question::{
    CONFIDENCE_STOPS, DEFAULT_CONFIDENCE_INDEX, MissClass, PracticeOutcome, ProblemMode,
    ProblemPrompt, QuestionAnswer, QuestionPrompt, QuizType, grade_mc, question_needs_reveal,
    shuffle_indices,
};
use crate::store::{Phase, Proposition, Session as DbSession, Store};
use crate::ui::editor_buf::{KeyOutcome, TextBuffer};
use crate::ui::graph_view::item_key;

/// Derived TSP node IDs (matching `tern-acpchat` / `omp.session` hierarchy).
pub const COMPOSER_ID: &str = "dock.composer.editor.line.input";
pub const DIALOG_ANSWER_ID: &str = "dock.composer.dialog.pending.body.answer-field.answer";
pub const DIALOG_THINKING_ID: &str = "dock.composer.dialog.pending.body.think-field.thinking";
pub const DIALOG_OTHER_ID: &str = "dock.composer.dialog.pending.body.other-field.other";
const PLAN_LIST_PREFIX: &str = "layer.drawer.plan-body.plan-list.";
const EXIT_ARM_WINDOW: Duration = Duration::from_millis(1500);
const EFFORT_LEVELS: [&str; 6] = ["off", "minimal", "low", "medium", "high", "xhigh"];

/// Scoped TSP stylesheet refining Oku's docked question/problem dialog padding,
/// vertical rhythm, clickable markdown option rows, and rounded sans-serif inputs.
pub const OKU_SURFACE_CSS: &str = r#"
.sf-col[data-role='omp.dock.dialog'] > .sf-col[data-role='omp.overlay.ask'] > .sf-col[data-role='omp.ask.form'] {
	gap: 12px;
	padding: 16px 20px 18px;
}
.sf-col[data-role='omp.ask.form'] > [data-role='omp.ask.field'] {
	margin-top: 4px;
	gap: 8px;
}
.sf-col[data-role='omp.ask.form'] > .sf-row[data-role='oku.ask.head'] {
	gap: 8px;
	padding-bottom: 2px;
}
.sf-col[data-role='omp.ask.form'] .sf-col[data-role='oku.ask.options'] {
	gap: 6px;
}
.sf-row[data-role='oku.ask.option'] {
	align-items: flex-start;
	gap: 10px;
	padding: 8px 12px;
	border-radius: 10px;
	background: var(--fill-1);
	box-shadow: inset 0 0 0 1px var(--l1);
	cursor: pointer;
	transition: background-color 0.14s var(--ease), box-shadow 0.14s var(--ease);
}
.sf-row[data-role='oku.ask.option']:hover {
	background: var(--fill-2);
	box-shadow: inset 0 0 0 1px var(--l2);
}
.sf-row[data-role='oku.ask.option'][data-tone='accent'] {
	background: var(--accent-tint);
	box-shadow: inset 0 0 0 1px var(--accent-ring);
}
.sf-text[data-role='oku.ask.option.num'] {
	flex: none;
	min-width: 22px;
	height: 22px;
	padding: 0 6px;
	border-radius: 6px;
	background: var(--fill-2);
	box-shadow: inset 0 0 0 1px var(--l2);
	font: 600 12px/22px var(--sans);
	text-align: center;
	color: var(--t2);
}
.sf-row[data-role='oku.ask.option'][data-tone='accent'] .sf-text[data-role='oku.ask.option.num'] {
	background: var(--accent-fill);
	box-shadow: none;
	color: #fff;
}
.sf-md[data-role='oku.ask.option.label'] {
	font: 400 14px/20px var(--sans);
	color: var(--t1);
}
.sf-md[data-role='oku.ask.option.label'] .md p {
	margin: 0;
}
.sf-md[data-role='oku.ask.option.desc'] {
	font: 400 12px/17px var(--sans);
	color: var(--t3);
}
.sf-md[data-role='oku.ask.option.desc'] .md p {
	margin: 0;
}
.sf-col[data-role='omp.ask.form'] .sf-editor.sf,
.sf-col[data-role='omp.ask.form'] .sf-input.sf {
	border-radius: 10px;
	background: var(--fill-1);
	box-shadow: inset 0 0 0 1px var(--l2);
	font: 400 13px/19px var(--sans);
	letter-spacing: -0.003em;
}
.sf-col[data-role='omp.ask.form'] .sf-editor.sf {
	padding: 9px 12px;
}
.sf-col[data-role='omp.ask.form'] .sf-input.sf {
	height: 36px;
	padding: 0 12px;
}
.sf-col[data-role='omp.ask.form'] .sf-editor.sf.focused,
.sf-col[data-role='omp.ask.form'] .sf-input.sf.focused {
	background: var(--fill-2);
	box-shadow: inset 0 0 0 1px var(--accent-ring);
}
.sf-col[data-role='omp.ask.form'] .sf-editor.sf .sf-ed-scroll,
.sf-col[data-role='omp.ask.form'] .sf-input.sf .sf-ed-scroll {
	font: 400 13px/19px var(--sans);
}
.sf-col[data-role='omp.dock.dialog'] > .sf-col[data-role='omp.overlay.ask'] > .sf-row[data-role='omp.actions']:last-child {
	padding: 10px 16px;
}
.sf-card[data-role='oku.transcript.card'] > .sf-card-body {
	gap: 10px;
	padding: 10px 14px 12px;
}
"#;

/// Installs Oku's surface-scoped stylesheet when the terminal advertises `styles`.
pub fn install_session_stylesheet<M>(
    session: &mut Session<M>,
    sf: Surface,
) -> Result<(), tern_sdk::Error> {
    if session.caps().features.iter().any(|f| f == feature::STYLES) {
        session.stylesheet(sf, "oku-ui", Some(OKU_SURFACE_CSS))?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Composer,
    QuestionOptions,
    Confidence,
    Other,
    Answer,
    Thinking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawerTab {
    Plan,
    Graph,
}

#[derive(Clone, Debug)]
pub enum UiMsg {
    SendComposer(String),
    SubmitComposer,
    Focus(FocusTarget),
    EditField(String, Edit),
    UndoField(String),
    ToggleOption(usize),
    ToggleDontKnow,
    ToggleOther,
    SetConfidence(usize),
    RevealCheck,
    SubmitPending,
    ToggleDrawer,
    SetDrawerTab(DrawerTab),
    SelectPlanNode(String),
    ToggleThought(usize, usize, bool),
    CycleThinking,
    AbortTurn,
}

#[derive(Clone, Debug)]
pub struct ActiveQuestion {
    pub prompt: QuestionPrompt,
    pub display_order: Vec<usize>,
    pub selected: BTreeSet<usize>,
    pub dont_know: bool,
    pub use_other: bool,
    pub other: TextBuffer,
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
            use_other: false,
            other: TextBuffer::default(),
            confidence_idx: DEFAULT_CONFIDENCE_INDEX,
            revealed,
            thinking: TextBuffer::default(),
            answer: TextBuffer::default(),
        }
    }

    pub fn is_graded_mc(&self) -> bool {
        matches!(self.prompt.tool_name.as_str(), "probe" | "quiz")
    }

    pub fn allows_other(&self) -> bool {
        self.prompt.tool_name == "ask_user_question" && self.has_options()
    }

    pub fn has_options(&self) -> bool {
        !self.prompt.options.is_empty()
    }

    /// Validates that the learner actually selected an option or entered a response before submit.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.revealed {
            return Err("Önce soruyu açın.");
        }
        if self.has_options() {
            if self.dont_know {
                return Ok(());
            }
            if self.use_other {
                if self.other.text.trim().is_empty() {
                    return Err("Lütfen yanıtınızı yazın veya bir seçenek işaretleyin.");
                }
                return Ok(());
            }
            if self.selected.is_empty() {
                return Err("Lütfen en az bir seçenek seçin (veya Bilmiyorum).");
            }
            Ok(())
        } else if self.answer.text.trim().is_empty() {
            Err("Lütfen cevabınızı yazın.")
        } else {
            Ok(())
        }
    }

    pub fn build_answer(&self) -> QuestionAnswer {
        let mut selected_indices_authored = Vec::new();
        let mut selected_values = Vec::new();
        let mut selected_labels = Vec::new();
        if !self.dont_know && !self.use_other {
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
        let free_text = if self.use_other && !self.other.text.trim().is_empty() {
            Some(self.other.text.trim().to_owned())
        } else if !self.has_options() && !self.answer.text.trim().is_empty() {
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

impl ActiveProblem {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.answer.text.trim().is_empty() {
            Err("Lütfen çözümünüzü yazın.")
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug)]
pub enum ActiveInteraction {
    Question(Box<ActiveQuestion>),
    Problem(Box<ActiveProblem>),
}

impl ActiveInteraction {
    pub fn tool_call_id(&self) -> &str {
        match self {
            Self::Question(q) => &q.prompt.tool_call_id,
            Self::Problem(p) => &p.prompt.tool_call_id,
        }
    }
}

/// Interactive Tern UI wrapper around the headless [`SessionEngine`].
pub struct SessionApp<B: AgentBackend> {
    pub engine: SessionEngine<B>,
    pub active_pending: Option<ActiveInteraction>,
    pub composer: TextBuffer,
    pub focus: FocusTarget,
    pub drawer_open: bool,
    pub drawer_tab: DrawerTab,
    pub selected_plan_node: Option<String>,
    pub cached_propositions: Vec<Proposition>,
    pub props_dirty: bool,
    pub settled_ids: BTreeSet<String>,
    pub last_focus_id: Option<String>,
    pub validation_error: Option<String>,
    pub escape_armed_at: Option<Instant>,
    pub ctrl_c_armed_at: Option<Instant>,
    pub thought_started: BTreeMap<(usize, usize), Instant>,
    pub thought_took_ms: BTreeMap<(usize, usize), u64>,
    pub thought_folds: BTreeMap<(usize, usize), bool>,
    pub turn_started: Option<Instant>,
    pub turn_took_ms: BTreeMap<usize, u64>,
    pub model_override: Option<String>,
    pub thinking_override: Option<String>,
    pub pending_relaunch: bool,
    pub should_quit: bool,
}

impl<B: AgentBackend> SessionApp<B> {
    pub fn new(
        engine: SessionEngine<B>,
        model_override: Option<String>,
        thinking_override: Option<String>,
    ) -> Self {
        Self {
            engine,
            active_pending: None,
            composer: TextBuffer::default(),
            focus: FocusTarget::Composer,
            drawer_open: false,
            drawer_tab: DrawerTab::Plan,
            selected_plan_node: None,
            cached_propositions: Vec::new(),
            props_dirty: true,
            settled_ids: BTreeSet::new(),
            last_focus_id: None,
            validation_error: None,
            escape_armed_at: None,
            ctrl_c_armed_at: None,
            thought_started: BTreeMap::new(),
            thought_took_ms: BTreeMap::new(),
            thought_folds: BTreeMap::new(),
            turn_started: None,
            turn_took_ms: BTreeMap::new(),
            model_override,
            thinking_override,
            pending_relaunch: false,
            should_quit: false,
        }
    }

    pub fn refresh_propositions_if_needed(&mut self, store: &Store) {
        if self.props_dirty || (self.drawer_open && self.drawer_tab == DrawerTab::Graph && self.cached_propositions.is_empty()) {
            self.cached_propositions = store.list_propositions().unwrap_or_default();
            self.props_dirty = false;
        }
    }

    /// Synchronizes UI interactive state (`active_pending`, thought timers, focus) with `engine`.
    pub fn sync_from_engine(&mut self) {
        // Track turn start/duration for working elapsed & turn footers.
        if self.engine.working {
            self.turn_started.get_or_insert_with(Instant::now);
        } else if let Some(started) = self.turn_started.take() {
            let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            if let Some((idx, _)) = self
                .engine
                .transcript
                .iter()
                .enumerate()
                .rev()
                .find(|(_, e)| matches!(e, EngineTranscriptEntry::Assistant { .. }))
            {
                self.turn_took_ms.entry(idx).or_insert(ms);
            }
        }

        // Track thought timers for `omp.thinking.live` elapsed & `omp.thinking` `took`.
        for (i, entry) in self.engine.transcript.iter().enumerate() {
            if let EngineTranscriptEntry::Assistant { thoughts, .. } = entry {
                for (ti, th) in thoughts.iter().enumerate() {
                    let key = (i, ti);
                    if th.streaming {
                        self.thought_started.entry(key).or_insert_with(Instant::now);
                    } else if let Some(started) = self.thought_started.remove(&key) {
                        let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                        self.thought_took_ms.insert(key, ms);
                    }
                }
            }
        }

        // Synchronize pending question/problem widget state.
        match (&self.engine.pending, &self.active_pending) {
            (None, Some(_)) => {
                self.active_pending = None;
                self.validation_error = None;
                self.focus = FocusTarget::Composer;
            }
            (Some(eng_pending), cur) => {
                let eng_id = match eng_pending {
                    PendingInteraction::Question(q) => q.tool_call_id.as_str(),
                    PendingInteraction::Problem(p) => p.tool_call_id.as_str(),
                };
                if cur.as_ref().map(ActiveInteraction::tool_call_id) != Some(eng_id) {
                    self.validation_error = None;
                    let (active, initial_focus) = match eng_pending.clone() {
                        PendingInteraction::Question(prompt) => {
                            let aq = ActiveQuestion::new(prompt, self.engine.phase);
                            let focus = if !aq.revealed || aq.has_options() {
                                FocusTarget::QuestionOptions
                            } else {
                                FocusTarget::Answer
                            };
                            (ActiveInteraction::Question(Box::new(aq)), focus)
                        }
                        PendingInteraction::Problem(prompt) => (
                            ActiveInteraction::Problem(Box::new(ActiveProblem {
                                prompt,
                                answer: TextBuffer::default(),
                                thinking: TextBuffer::default(),
                            })),
                            FocusTarget::Answer,
                        ),
                    };
                    self.active_pending = Some(active);
                    self.focus = initial_focus;
                }
            }
            (None, None) => {}
        }

        // Default selected plan node to the current/first node when a plan arrives.
        if self.selected_plan_node.is_none()
            && let Some(ref tree) = self.engine.plan
        {
            self.selected_plan_node = self
                .engine
                .tagged_node_ids
                .last()
                .cloned()
                .or_else(|| tree.nodes.first().map(|n| n.id.clone()));
        }
    }

    /// Computes the exact derived TSP node ID that should hold keyboard caret focus,
    /// guaranteeing it matches an existing `editor` or `input` node in `view()`.
    pub fn desired_focus_id(&self) -> Option<&'static str> {
        match self.focus {
            FocusTarget::Composer => Some(COMPOSER_ID),
            FocusTarget::Answer => match &self.active_pending {
                Some(ActiveInteraction::Question(q)) if q.revealed && !q.has_options() => {
                    Some(DIALOG_ANSWER_ID)
                }
                Some(ActiveInteraction::Problem(_)) => Some(DIALOG_ANSWER_ID),
                _ => Some(COMPOSER_ID),
            },
            FocusTarget::Other => match &self.active_pending {
                Some(ActiveInteraction::Question(q))
                    if q.revealed && q.allows_other() && q.use_other =>
                {
                    Some(DIALOG_OTHER_ID)
                }
                _ => None,
            },
            FocusTarget::Thinking => match &self.active_pending {
                Some(ActiveInteraction::Question(q)) if q.revealed => Some(DIALOG_THINKING_ID),
                Some(ActiveInteraction::Problem(_)) => Some(DIALOG_THINKING_ID),
                _ => Some(COMPOSER_ID),
            },
            FocusTarget::QuestionOptions | FocusTarget::Confidence => None,
        }
    }

    fn buffer_by_id_mut(&mut self, id: &str) -> Option<&mut TextBuffer> {
        match id {
            COMPOSER_ID => Some(&mut self.composer),
            DIALOG_ANSWER_ID => match self.active_pending.as_mut() {
                Some(ActiveInteraction::Question(q)) => Some(&mut q.answer),
                Some(ActiveInteraction::Problem(p)) => Some(&mut p.answer),
                None => None,
            },
            DIALOG_OTHER_ID => match self.active_pending.as_mut() {
                Some(ActiveInteraction::Question(q)) => Some(&mut q.other),
                _ => None,
            },
            DIALOG_THINKING_ID => match self.active_pending.as_mut() {
                Some(ActiveInteraction::Question(q)) => Some(&mut q.thinking),
                Some(ActiveInteraction::Problem(p)) => Some(&mut p.thinking),
                None => None,
            },
            _ => None,
        }
    }

    fn active_editor_mut(&mut self) -> Option<(&mut TextBuffer, bool)> {
        match self.focus {
            FocusTarget::Composer => Some((&mut self.composer, true)),
            FocusTarget::Answer => match self.active_pending.as_mut() {
                Some(ActiveInteraction::Question(q)) if q.revealed && !q.has_options() => {
                    Some((&mut q.answer, true))
                }
                Some(ActiveInteraction::Problem(p)) => Some((&mut p.answer, true)),
                _ => None,
            },
            FocusTarget::Other => match self.active_pending.as_mut() {
                Some(ActiveInteraction::Question(q))
                    if q.revealed && q.allows_other() && q.use_other =>
                {
                    Some((&mut q.other, false))
                }
                _ => None,
            },
            FocusTarget::Thinking => match self.active_pending.as_mut() {
                Some(ActiveInteraction::Question(q)) if q.revealed => Some((&mut q.thinking, true)),
                Some(ActiveInteraction::Problem(p)) => Some((&mut p.thinking, true)),
                _ => None,
            },
            FocusTarget::QuestionOptions | FocusTarget::Confidence => None,
        }
    }

    pub fn cycle_focus(&mut self, reverse: bool) {
        let mut ring = Vec::new();
        if let Some(ref pending) = self.active_pending {
            match pending {
                ActiveInteraction::Question(q) if q.revealed => {
                    if q.has_options() {
                        ring.push(FocusTarget::QuestionOptions);
                        if q.allows_other() && q.use_other {
                            ring.push(FocusTarget::Other);
                        }
                        if q.is_graded_mc() && !q.dont_know {
                            ring.push(FocusTarget::Confidence);
                        }
                    } else {
                        ring.push(FocusTarget::Answer);
                    }
                    ring.push(FocusTarget::Thinking);
                }
                ActiveInteraction::Question(_) => {
                    ring.push(FocusTarget::QuestionOptions);
                }
                ActiveInteraction::Problem(_) => {
                    ring.push(FocusTarget::Answer);
                    ring.push(FocusTarget::Thinking);
                }
            }
        }
        ring.push(FocusTarget::Composer);

        let pos = ring.iter().position(|&f| f == self.focus).unwrap_or(0);
        let next = if reverse {
            (pos + ring.len() - 1) % ring.len()
        } else {
            (pos + 1) % ring.len()
        };
        self.focus = ring[next];
    }

    /// Returns node IDs of newly settled (finished) top-level transcript entries.
    pub fn collect_newly_settleable_ids(&mut self) -> Vec<String> {
        let mut newly = Vec::new();
        for (i, entry) in self.engine.transcript.iter().enumerate() {
            let done = match entry {
                EngineTranscriptEntry::Assistant {
                    streaming,
                    thoughts,
                    tools,
                    ..
                } => {
                    !*streaming
                        && thoughts.iter().all(|t| !t.streaming)
                        && tools.iter().all(|t| t.status != ToolExecStatus::Running)
                }
                _ => true,
            };
            if done {
                let id = format!("main.e{i}");
                if self.settled_ids.insert(id.clone()) {
                    newly.push(id);
                }
            }
        }
        newly
    }

    pub fn view(&self) -> View<UiMsg> {
        let mut main_children: Vec<Node<UiMsg>> = Vec::new();

        if self.engine.transcript.is_empty()
            && self.active_pending.is_none()
            && !self.engine.working
        {
            main_children.push(self.render_welcome());
        }

        for (i, entry) in self.engine.transcript.iter().enumerate() {
            self.render_transcript_entry(i, entry, &mut main_children);
        }

        let dock_nodes = self.render_dock();

        let mut view = View::new().main(ui::col().children(main_children)).dock(dock_nodes);
        if self.drawer_open {
            view = view.layer(vec![self.render_drawer_overlay()]);
        }
        view
    }

    fn render_welcome(&self) -> Node<UiMsg> {
        ui::card()
            .key("welcome")
            .role("omp.welcome")
            .prop("chatPart", "welcome")
            .child(
                ui::row()
                    .key("lockup")
                    .role("omp.welcome.lockup")
                    .align("center")
                    .gap("md")
                    .child(ui::icon("book").key("logo").tone("accent"))
                    .child(
                        ui::col()
                            .key("mark")
                            .role("omp.welcome.mark")
                            .child(
                                ui::text(Span::new("Oku").style("strong"))
                                    .key("wordmark")
                                    .role("omp.welcome.wordmark")
                                    .wrap("none"),
                            )
                            .child(
                                ui::text(
                                    Span::new(format!(
                                        "v{} · {} · {}",
                                        env!("CARGO_PKG_VERSION"),
                                        self.engine.phase.as_str(),
                                        self.engine.title
                                    ))
                                    .style("dim"),
                                )
                                .key("version")
                                .role("omp.welcome.version")
                                .wrap("none"),
                            ),
                    ),
            )
            .child(
                ui::row()
                    .key("tip")
                    .role("omp.welcome.tip")
                    .align("start")
                    .gap("sm")
                    .child(ui::icon("info").key("icon"))
                    .child(
                        ui::text(
                            "Öğrenmek istediğin konuyu yaz. Ctrl+P Plan/Graph · /model · /thinking · /phase",
                        )
                        .key("text")
                        .wrap("word"),
                    ),
            )
            .into()
    }

    fn render_transcript_entry(
        &self,
        i: usize,
        entry: &EngineTranscriptEntry,
        out: &mut Vec<Node<UiMsg>>,
    ) {
        match entry {
            EngineTranscriptEntry::Learner(text) => {
                out.push(
                    ui::card()
                        .key(format!("e{i}"))
                        .role("omp.user")
                        .tone("user")
                        .prop("chatPart", "prompt")
                        .child(ui::md(text.clone()).key("body"))
                        .into(),
                );
            }
            EngineTranscriptEntry::Assistant {
                text,
                streaming,
                interrupted,
                thoughts,
                tools,
                ..
            } => {
                // Tool executions sit as blocks in `main` so Tern's work-fold groups them cleanly.
                for (ti, tool) in tools.iter().enumerate() {
                    let status = match tool.status {
                        ToolExecStatus::Running => "running",
                        ToolExecStatus::Done => "done",
                        ToolExecStatus::Failed => "error",
                    };
                    let mut tn = ui::tool(tool.name.clone())
                        .key(format!("e{i}-t{ti}"))
                        .role(format!("omp.tool.{}", tool.name))
                        .title(tool.intent.clone().unwrap_or_else(|| tool.name.clone()))
                        .status(status);
                    if let Some(ref target) = tool.target {
                        tn = tn.target(target.clone());
                    }
                    out.push(tn.into());
                }

                let mut parts: Vec<Node<UiMsg>> = Vec::new();
                for (ti, th) in thoughts.iter().enumerate() {
                    let key = format!("th{ti}");
                    let id = format!("main.e{i}.{key}");
                    let head_id = format!("{id}.head");
                    if th.streaming {
                        let age_ms = self
                            .thought_started
                            .get(&(i, ti))
                            .map(|s| i64::try_from(s.elapsed().as_millis()).unwrap_or(0))
                            .unwrap_or(0);
                        let head = ui::row()
                            .key("head")
                            .gap("sm")
                            .child(
                                ui::spinner()
                                    .key("spin")
                                    .role("omp.thinking.spin")
                                    .style("starburst"),
                            )
                            .child(ui::text(Span::new("Düşünüyor…").style("muted")).key("label"))
                            .child(ui::elapsed().key("age").format("short").age(age_ms));
                        parts.push(
                            ui::section()
                                .key(key)
                                .role("omp.thinking.live")
                                .prop("chatPart", "thought")
                                .prop("live", true)
                                .collapsible(true)
                                .collapsed(false)
                                .head(head_id)
                                .child(head)
                                .child(ui::md(th.text.clone()).key("body").stream(true))
                                .into(),
                        );
                    } else {
                        let took = self.thought_took_ms.get(&(i, ti)).copied().unwrap_or(0);
                        let collapsed = self.thought_folds.get(&(i, ti)).copied().unwrap_or(th.folded);
                        let label = if took >= 1000 {
                            format!("Düşündü · {}", format_duration_ms(took))
                        } else {
                            "Düşünce".into()
                        };
                        let mut sec = ui::section()
                            .key(key)
                            .role("omp.thinking")
                            .prop("chatPart", "thought")
                            .collapsible(true)
                            .collapsed(collapsed)
                            .head(head_id)
                            .on_toggle(move |c| UiMsg::ToggleThought(i, ti, c))
                            .child(ui::text(Span::new(label).style("muted")).key("head"))
                            .child(ui::md(th.text.clone()).key("body"));
                        if took > 0 {
                            sec = sec.prop("took", took);
                        }
                        parts.push(sec.into());
                    }
                }

                if !text.is_empty() || *streaming {
                    let mut md = ui::md(text.clone()).key("body");
                    if *streaming {
                        md = md.stream(true);
                    }
                    parts.push(md.into());
                }

                if *interrupted {
                    parts.push(
                        ui::text(Span::new("Yanıt durduruldu").style("error"))
                            .key("abort")
                            .role("omp.assistant.abort")
                            .wrap("word")
                            .into(),
                    );
                } else if !*streaming
                    && let Some(&ms) = self.turn_took_ms.get(&i)
                    && ms > 0
                {
                    parts.push(
                        ui::row()
                            .key("usage")
                            .role("omp.turn.usage")
                            .gap("xs")
                            .align("center")
                            .child(ui::text(format_duration_ms(ms)).key("text"))
                            .into(),
                    );
                }

                let mut col = ui::col()
                    .key(format!("e{i}"))
                    .role("omp.assistant")
                    .prop("chatPart", "reply")
                    .children(parts);
                if *interrupted {
                    col = col.prop("interrupted", true);
                }
                out.push(col.into());
            }
            EngineTranscriptEntry::Notice { tone, text } => match tone {
                NoticeTone::Error => {
                    out.push(
                        ui::card()
                            .key(format!("e{i}"))
                            .role("omp.error")
                            .tone("error")
                            .prop("chatPart", "notice")
                            .head("Hata")
                            .child(
                                ui::text(text.clone())
                                    .key("message")
                                    .role("omp.error.message")
                                    .wrap("word"),
                            )
                            .into(),
                    );
                }
                NoticeTone::Info | NoticeTone::Warning => {
                    let tone_str = match tone {
                        NoticeTone::Info => "info",
                        NoticeTone::Warning => "warning",
                        NoticeTone::Error => "error",
                    };
                    let mut icon = ui::icon(tone_str).key("icon");
                    if *tone == NoticeTone::Warning {
                        icon = icon.tone("warning");
                    }
                    out.push(
                        ui::row()
                            .key(format!("e{i}"))
                            .role(format!("omp.notice.{tone_str}"))
                            .tone(tone_str)
                            .prop("chatPart", "notice")
                            .gap("sm")
                            .align("start")
                            .child(icon)
                            .child(
                                ui::text(text.clone())
                                    .key("text")
                                    .wrap("word")
                                    .grow(1.0)
                                    .shrink(1.0),
                            )
                            .into(),
                    );
                }
            },
            EngineTranscriptEntry::AnsweredQuestion {
                tool_name,
                question,
                quiz_type,
                node_id,
                answer,
                correct_labels,
                committed_answer,
                explanation,
            } => {
                let head = match (quiz_type, node_id.as_deref()) {
                    (Some(QuizType::Predict), Some(nid)) => format!("Predict · {nid}"),
                    (Some(QuizType::Check), Some(nid)) => format!("Check · {nid}"),
                    (_, Some(nid)) => format!("{tool_name} · {nid}"),
                    _ => tool_name.clone(),
                };
                let mut badges = ui::row().key("badges").gap("xs").wrap(true).align("center");
                if answer.dont_know {
                    badges = badges.child(ui::badge("Bilmiyorum").key("res").tone("muted"));
                } else if let Some(ok) = answer.correct {
                    if ok {
                        badges = badges.child(ui::badge("Doğru").key("res").tone("success"));
                    } else {
                        badges = badges.child(ui::badge("Yanlış").key("res").tone("error"));
                    }
                } else {
                    badges = badges.child(ui::badge(tool_name.clone()).key("res").tone("info"));
                }
                if let Some(conf) = answer.confidence {
                    badges = badges.child(ui::badge(format!("Güven: {conf}%")).key("conf"));
                }

                let mut body_md = format!("**Soru:** {}\n", normalize_inline_latex(question));
                if answer.dont_know {
                    body_md.push_str("\n**Yanıtın:** Bilmiyorum\n");
                } else if !answer.selected_labels.is_empty() {
                    let labels: Vec<String> = answer
                        .selected_labels
                        .iter()
                        .map(|l| normalize_inline_latex(l))
                        .collect();
                    body_md.push_str(&format!("\n**Yanıtın:** {}\n", labels.join(", ")));
                } else if let Some(ref ft) = answer.free_text {
                    body_md.push_str(&format!("\n**Yanıtın:** {ft}\n"));
                }
                if let Some(ref thinking) = answer.thinking {
                    body_md.push_str(&format!("\n**Düşüncen:** {thinking}\n"));
                }
                if answer.correct == Some(false) && !correct_labels.is_empty() {
                    let labels: Vec<String> = correct_labels
                        .iter()
                        .map(|l| normalize_inline_latex(l))
                        .collect();
                    body_md.push_str(&format!("\n**Doğru yanıt:** {}\n", labels.join(", ")));
                }
                if let Some(committed) = committed_answer
                    && !committed.trim().is_empty()
                {
                    body_md.push_str(&format!(
                        "\n**Referans yanıt:** {}\n",
                        normalize_inline_latex(committed)
                    ));
                }
                if let Some(exp) = explanation
                    && !exp.trim().is_empty()
                {
                    body_md.push_str(&format!(
                        "\n**Açıklama:** {}\n",
                        normalize_inline_latex(exp)
                    ));
                }

                out.push(
                    ui::card()
                        .key(format!("e{i}"))
                        .role("oku.transcript.card")
                        .head(head)
                        .child(badges)
                        .child(ui::md(body_md).key("body"))
                        .into(),
                );
            }
            EngineTranscriptEntry::ConcludedProblem {
                statement,
                mode,
                model_solution,
                targets,
                payload,
            } => {
                let (outcome_label, outcome_tone) = match payload.outcome {
                    PracticeOutcome::Solved => ("Çözüldü", "success"),
                    PracticeOutcome::SolvedWithHints => ("İpucuyla Çözüldü", "info"),
                    PracticeOutcome::MovedOn => ("Geçildi", "warning"),
                    PracticeOutcome::Surrendered => ("Bırakıldı", "warning"),
                    PracticeOutcome::Dismissed => ("İptal", "muted"),
                };
                let mut badges = ui::row()
                    .key("badges")
                    .gap("xs")
                    .wrap(true)
                    .align("center")
                    .child(ui::badge(problem_mode_label(*mode)).key("mode"))
                    .child(ui::badge(outcome_label).key("outcome").tone(outcome_tone))
                    .child(
                        ui::badge(if payload.retest {
                            "Yeniden test: evet"
                        } else {
                            "Yeniden test: hayır"
                        })
                        .key("retest"),
                    );
                if let Some(mc) = payload.miss_class {
                    badges = badges.child(
                        ui::badge(format!("Hata sınıfı: {}", miss_class_label(mc)))
                            .key("miss")
                            .tone("warning"),
                    );
                }
                if let Some(ref rung) = payload.rung {
                    badges = badges.child(ui::badge(format!("İpucu: {rung}")).key("rung"));
                }
                for (ti, t) in targets.iter().enumerate() {
                    badges = badges.child(ui::badge(t.clone()).key(format!("t{ti}")).tone("accent"));
                }

                let mut body = format!(
                    "**Problem:** {}\n\n**Değerlendirme:** {}",
                    normalize_inline_latex(statement),
                    normalize_inline_latex(&payload.verdict)
                );
                if !model_solution.trim().is_empty() {
                    body.push_str(&format!(
                        "\n\n**Model Çözüm:**\n{}",
                        normalize_inline_latex(model_solution)
                    ));
                }

                out.push(
                    ui::card()
                        .key(format!("e{i}"))
                        .role("oku.transcript.card")
                        .head(format!("Problem · {}", problem_mode_label(*mode)))
                        .child(badges)
                        .child(ui::md(body).key("body"))
                        .into(),
                );
            }
        }
    }

    fn render_dock(&self) -> Vec<Node<UiMsg>> {
        let mut nodes = Vec::new();

        if self.engine.working {
            let age = self
                .turn_started
                .map(|s| i64::try_from(s.elapsed().as_millis()).unwrap_or(0))
                .unwrap_or(0);
            let working_label = if self.engine.aborting {
                "Durduruluyor…"
            } else {
                "Düşünüyor…"
            };
            let working_row = ui::row()
                .key("working")
                .role("omp.working")
                .prop("chatPart", "working")
                .align("center")
                .gap("sm")
                .child(
                    ui::spinner()
                        .key("spinner")
                        .style("starburst")
                        .tone("accent"),
                )
                .child(ui::elapsed().key("elapsed").age(age).format("short"))
                .child(ui::text("·").key("sep").role("omp.working.sep"))
                .child(
                    ui::shimmer(Span::new(working_label).style("muted"))
                        .key("label")
                        .role("omp.working.label")
                        .mode("classic")
                        .prop("palette", json!({"high": "accent", "low": "dim", "mid": "muted"})),
                )
                .child(ui::row().key("fill").grow(1.0))
                .child(
                    ui::row()
                        .key("stop")
                        .role("omp.working.stop")
                        .align("center")
                        .gap("xs")
                        .title("Durdur  esc")
                        .on_click(UiMsg::AbortTurn)
                        .child(ui::kbd(["esc"]).key("k"))
                        .child(ui::text("Durdur").key("t")),
                );
            nodes.push(
                ui::col()
                    .key("hud")
                    .role("omp.hud.status")
                    .child(working_row)
                    .into(),
            );
        }

        let mut composer_col = ui::col().key("composer").transition(Transition::Layout);
        if let Some(ref pending) = self.active_pending {
            composer_col = composer_col.child(
                ui::col()
                    .key("dialog")
                    .role("omp.dock.dialog")
                    .motion_key("dialog")
                    .child(self.render_pending(pending)),
            );
        }
        composer_col = composer_col.child(self.render_composer());
        nodes.push(composer_col.into());
        nodes
    }

    fn render_composer(&self) -> Node<UiMsg> {
        let folded = self.active_pending.is_some() && self.focus != FocusTarget::Composer;
        let mut editor_col = ui::col()
            .key("editor")
            .role("omp.editor")
            .prop("composerPart", "composer")
            .prop("markdown", true)
            .prop("foldUnfocused", true);
        if self.engine.working {
            editor_col = editor_col.tone("pending");
        }
        if folded {
            editor_col = editor_col.prop("folded", true);
        }

        // Context hairline meter when usage window is known.
        if let Some((share, pct, total)) = self.context_meter_values() {
            editor_col = editor_col.child(
                ui::meter()
                    .key("context")
                    .role("omp.composer.context")
                    .style("bar")
                    .value(share)
                    .label(format!("{pct}%"))
                    .total(total)
                    .prop("thresholds", json!({"warn": 0.6, "bad": 0.85})),
            );
        }

        let input = ui::editor()
            .key("input")
            .text(self.composer.text.clone())
            .cursor(self.composer.utf16_cursor())
            .placeholder(if self.active_pending.is_some() {
                "Soru kartını yanıtla (Ctrl+Enter gönderir, Tab ile geçiş)…"
            } else {
                "Soru sor veya yanıt yaz… (Enter gönderir, Ctrl+P Plan/Graph)"
            })
            .sendable(!self.engine.working && self.active_pending.is_none())
            .prop("maxLines", 18)
            .on_edit(|e| UiMsg::EditField(COMPOSER_ID.into(), e.clone()))
            .on_undo(UiMsg::UndoField(COMPOSER_ID.into()))
            .on_send(|text| UiMsg::SendComposer(text.to_owned()))
            .on_focus(UiMsg::Focus(FocusTarget::Composer));

        editor_col = editor_col.child(
            ui::row()
                .key("line")
                .role("omp.composer.line")
                .prop("composerPart", "fold-row")
                .align("start")
                .gap("sm")
                .child(input),
        );

        let model_name = self
            .engine
            .usage
            .model
            .as_deref()
            .or(self.model_override.as_deref())
            .unwrap_or("omp default");
        let effort_raw = self
            .engine
            .usage
            .thinking
            .as_deref()
            .or(self.thinking_override.as_deref())
            .unwrap_or("medium");
        let effort_norm = normalize_effort(effort_raw);

        let model_chip = ui::row()
            .key("model")
            .role("omp.composer.model")
            .prop("composerPart", "model")
            .align("center")
            .gap("xs")
            .title(format!("Model: {model_name} · Düşünme: {effort_raw}"))
            .child(
                ui::effort(effort_norm)
                    .key("effort")
                    .role("omp.composer.model.effort")
                    .title(format!("Düşünme düzeyi: {effort_raw} (tıkla değiştir)"))
                    .on_click(UiMsg::CycleThinking),
            )
            .child(ui::text(model_name).key("name").wrap("none"));

        let mut extras = ui::status()
            .key("extras")
            .role("omp.composer.extras")
            .prop("composerPart", "extras")
            .transparent(true)
            .grow(1.0)
            .child(
                ui::seg(format!("oku · {}", self.engine.phase.as_str()))
                    .key("phase")
                    .role("omp.composer.fact")
                    .icon("book"),
            );
        extras = extras.child(
            ui::seg(if self.drawer_open {
                "Ctrl+P paneli kapat"
            } else {
                "Ctrl+P Plan/Graph"
            })
            .key("drawer-btn")
            .role("omp.composer.fact")
            .on_click(UiMsg::ToggleDrawer),
        );

        let mut bar = ui::row()
            .key("bar")
            .role("omp.composer.bar")
            .prop("composerPart", "bar")
            .prop("responsive", true)
            .align("center")
            .gap("sm")
            .child(model_chip)
            .child(extras);

        let usage_text = self.usage_bar_label();
        if !usage_text.is_empty() {
            bar = bar.child(
                ui::text(usage_text)
                    .key("usage")
                    .role("omp.composer.usage")
                    .prop("composerPart", "usage")
                    .wrap("none"),
            );
        }

        if self.engine.working {
            bar = bar.child(
                ui::text("Durdur")
                    .key("stop")
                    .role("omp.composer.stop")
                    .tone("error")
                    .title("Durdur  esc")
                    .on_click(UiMsg::AbortTurn),
            );
        } else {
            bar = bar.child(
                ui::kbd(["enter"])
                    .key("send")
                    .role("omp.composer.send")
                    .title("Gönder  enter")
                    .on_click(UiMsg::SubmitComposer),
            );
        }

        editor_col.child(bar).into()
    }

    fn context_meter_values(&self) -> Option<(f64, u64, String)> {
        let u = &self.engine.usage;
        let window = u.context_window.filter(|&w| w > 0)?;
        let share = if let Some(used) = u.context_tokens {
            (used as f64 / window as f64).clamp(0.0, 1.0)
        } else {
            (u.context_percent? / 100.0).clamp(0.0, 1.0)
        };
        let pct = (share * 100.0).round() as u64;
        Some((share, pct, compact_count(window)))
    }

    fn usage_bar_label(&self) -> String {
        let u = &self.engine.usage;
        if u.cost_total > 0.0 {
            format!("${:.2}", u.cost_total)
        } else {
            let total = u.input_tokens.saturating_add(u.output_tokens);
            if total > 0 {
                format!("{} tok", compact_count(total))
            } else {
                String::new()
            }
        }
    }

    fn render_pending(&self, pending: &ActiveInteraction) -> Node<UiMsg> {
        match pending {
            ActiveInteraction::Question(q) => {
                let title = match (&q.prompt.quiz_type, &q.prompt.node_id) {
                    (Some(QuizType::Predict), Some(nid)) => format!("Predict · {nid}"),
                    (Some(QuizType::Check), Some(nid)) => format!("Check · {nid}"),
                    (_, Some(nid)) => format!("{} · {nid}", q.prompt.tool_name),
                    _ => q.prompt.tool_name.clone(),
                };
                let head = ui::row()
                    .key("head")
                    .role("oku.ask.head")
                    .gap("sm")
                    .align("center")
                    .wrap(true)
                    .child(ui::badge(title).key("kind").tone("accent"))
                    .child(
                        ui::text(
                            Span::new("1–9 seç · ←→ güven · Tab geçiş · Ctrl+Enter gönder")
                                .style("muted"),
                        )
                        .key("hint"),
                    );

                if !q.revealed {
                    let body = ui::col()
                        .key("body")
                        .role("omp.ask.form")
                        .gap("md")
                        .child(head)
                        .child(
                            ui::text("Hazır olduğunda soruyu aç:")
                                .key("reveal-prompt")
                                .role("omp.ask.text"),
                        );
                    let actions = ui::row()
                        .key("actions")
                        .role("omp.actions")
                        .prop("composerPart", "actions")
                        .justify("end")
                        .child(
                            ui::button("Soruyu göster")
                                .key("reveal")
                                .variant("primary")
                                .keys(["enter"])
                                .on_click(UiMsg::RevealCheck),
                        );
                    return ui::col()
                        .key("pending")
                        .role("omp.overlay.ask")
                        .child(body)
                        .child(actions)
                        .into();
                }

                let mut body = ui::col()
                    .key("body")
                    .role("omp.ask.form")
                    .gap("md")
                    .child(head)
                    .child(
                        ui::md(normalize_inline_latex(&q.prompt.question))
                            .key("qtext")
                            .role("omp.ask.question"),
                    );
                if let Some(ref details) = q.prompt.details
                    && !details.trim().is_empty()
                {
                    body = body.child(
                        ui::md(normalize_inline_latex(details))
                            .key("qdet")
                            .role("omp.ask.text"),
                    );
                }

                if q.has_options() {
                    let mut opts_col = ui::col()
                        .key("opts")
                        .role("oku.ask.options")
                        .gap("xs");
                    for (disp_idx, &orig_idx) in q.display_order.iter().enumerate() {
                        let opt = &q.prompt.options[orig_idx];
                        let active = !q.dont_know && !q.use_other && q.selected.contains(&disp_idx);
                        opts_col = opts_col.child(render_option_row(
                            format!("opt-{disp_idx}"),
                            disp_idx + 1,
                            &opt.label,
                            opt.description.as_deref(),
                            active,
                            UiMsg::ToggleOption(disp_idx),
                        ));
                    }
                    if q.is_graded_mc() {
                        let dk_idx = q.display_order.len() + 1;
                        opts_col = opts_col.child(render_option_row(
                            "opt-dk".into(),
                            dk_idx,
                            "Bilmiyorum",
                            None,
                            q.dont_know,
                            UiMsg::ToggleDontKnow,
                        ));
                    }
                    if q.allows_other() {
                        let other_idx = q.display_order.len() + 1;
                        opts_col = opts_col.child(render_option_row(
                            "opt-other".into(),
                            other_idx,
                            "Diğer (kendi yanıtın)",
                            None,
                            q.use_other,
                            UiMsg::ToggleOther,
                        ));
                    }
                    body = body.child(
                        ui::col()
                            .key("opts-field")
                            .role("omp.ask.field")
                            .gap("xs")
                            .child(opts_col),
                    );

                    if q.allows_other() && q.use_other {
                        body = body.child(
                            ui::col()
                                .key("other-field")
                                .role("omp.ask.field")
                                .gap("xs")
                                .child(
                                    ui::text("Kendi yanıtın:")
                                        .key("other-lbl")
                                        .role("omp.ask.label"),
                                )
                                .child(
                                    ui::input()
                                        .key("other")
                                        .role("omp.ask.input")
                                        .variant(InputVariant::Field)
                                        .text(q.other.text.clone())
                                        .cursor(q.other.utf16_cursor())
                                        .placeholder("Kendi yanıtını yaz…")
                                        .on_edit(|e| {
                                            UiMsg::EditField(DIALOG_OTHER_ID.into(), e.clone())
                                        })
                                        .on_undo(UiMsg::UndoField(DIALOG_OTHER_ID.into()))
                                        .on_focus(UiMsg::Focus(FocusTarget::Other)),
                                ),
                        );
                    }
                } else {
                    body = body.child(
                        ui::col()
                            .key("answer-field")
                            .role("omp.ask.field")
                            .gap("xs")
                            .child(ui::text("Yanıtın:").key("ans-lbl").role("omp.ask.label"))
                            .child(
                                ui::editor()
                                    .key("answer")
                                    .role("omp.ask.input")
                                    .variant(InputVariant::Field)
                                    .max_lines(6u32)
                                    .text(q.answer.text.clone())
                                    .cursor(q.answer.utf16_cursor())
                                    .placeholder("Cevabını kendi sözlerinle yaz…")
                                    .on_edit(|e| {
                                        UiMsg::EditField(DIALOG_ANSWER_ID.into(), e.clone())
                                    })
                                    .on_undo(UiMsg::UndoField(DIALOG_ANSWER_ID.into()))
                                    .on_focus(UiMsg::Focus(FocusTarget::Answer)),
                            ),
                    );
                }

                // Confidence selector is hidden when "Bilmiyorum" is chosen.
                if q.is_graded_mc() && !q.dont_know {
                    let mut conf_tabs = ui::tabs()
                        .key("confidence")
                        .variant(TabsVariant::Segmented)
                        .active(q.confidence_idx.to_string())
                        .on_select(|id| {
                            UiMsg::SetConfidence(
                                id.parse::<usize>().unwrap_or(DEFAULT_CONFIDENCE_INDEX),
                            )
                        });
                    for (idx, pct) in CONFIDENCE_STOPS.iter().enumerate() {
                        conf_tabs = conf_tabs.tab(idx.to_string(), format!("{pct}%"));
                    }
                    body = body.child(
                        ui::row()
                            .key("conf-row")
                            .role("omp.ask.field")
                            .gap("sm")
                            .align("center")
                            .child(ui::text("Güven:").key("lbl").role("omp.ask.label"))
                            .child(conf_tabs),
                    );
                }

                body = body.child(
                    ui::col()
                        .key("think-field")
                        .role("omp.ask.field")
                        .gap("xs")
                        .child(
                            ui::text("Düşüncen (opsiyonel):")
                                .key("think-lbl")
                                .role("omp.ask.label"),
                        )
                        .child(
                            ui::editor()
                                .key("thinking")
                                .role("omp.ask.note.editor")
                                .variant(InputVariant::Field)
                                .max_lines(4u32)
                                .text(q.thinking.text.clone())
                                .cursor(q.thinking.utf16_cursor())
                                .placeholder("Akıl yürütmen, tereddütlerin veya tahminin…")
                                .on_edit(|e| {
                                    UiMsg::EditField(DIALOG_THINKING_ID.into(), e.clone())
                                })
                                .on_undo(UiMsg::UndoField(DIALOG_THINKING_ID.into()))
                                .on_focus(UiMsg::Focus(FocusTarget::Thinking)),
                        ),
                );

                if let Some(ref err) = self.validation_error {
                    body = body.child(
                        ui::text(err.clone())
                            .key("error")
                            .role("omp.ask.error")
                            .tone("error")
                            .wrap("word"),
                    );
                }

                let actions = ui::row()
                    .key("actions")
                    .role("omp.actions")
                    .prop("composerPart", "actions")
                    .justify("end")
                    .child(
                        ui::button("Gönder")
                            .key("submit-pending")
                            .variant("primary")
                            .keys(["ctrl+enter"])
                            .on_click(UiMsg::SubmitPending),
                    );

                ui::col()
                    .key("pending")
                    .role("omp.overlay.ask")
                    .child(body)
                    .child(actions)
                    .into()
            }
            ActiveInteraction::Problem(p) => {
                let mut head = ui::row()
                    .key("head")
                    .role("oku.ask.head")
                    .gap("xs")
                    .wrap(true)
                    .align("center")
                    .child(
                        ui::badge(problem_mode_label(p.prompt.mode))
                            .key("mode")
                            .tone("accent"),
                    );
                for (ti, t) in p.prompt.targets.iter().enumerate() {
                    head = head.child(ui::badge(t.clone()).key(format!("target-{ti}")));
                }

                let mut body = ui::col()
                    .key("body")
                    .role("omp.ask.form")
                    .gap("md")
                    .child(head)
                    .child(
                        ui::md(normalize_inline_latex(&p.prompt.statement))
                            .key("stmt")
                            .role("omp.ask.question"),
                    )
                    .child(
                        ui::col()
                            .key("answer-field")
                            .role("omp.ask.field")
                            .gap("xs")
                            .child(ui::text("Çözümün:").key("ans-lbl").role("omp.ask.label"))
                            .child(
                                ui::editor()
                                    .key("answer")
                                    .role("omp.ask.input")
                                    .variant(InputVariant::Field)
                                    .max_lines(6u32)
                                    .text(p.answer.text.clone())
                                    .cursor(p.answer.utf16_cursor())
                                    .placeholder("Çözümünü yaz…")
                                    .on_edit(|e| {
                                        UiMsg::EditField(DIALOG_ANSWER_ID.into(), e.clone())
                                    })
                                    .on_undo(UiMsg::UndoField(DIALOG_ANSWER_ID.into()))
                                    .on_focus(UiMsg::Focus(FocusTarget::Answer)),
                            ),
                    )
                    .child(
                        ui::col()
                            .key("think-field")
                            .role("omp.ask.field")
                            .gap("xs")
                            .child(
                                ui::text("Düşüncen (opsiyonel):")
                                    .key("think-lbl")
                                    .role("omp.ask.label"),
                            )
                            .child(
                                ui::editor()
                                    .key("thinking")
                                    .role("omp.ask.note.editor")
                                    .variant(InputVariant::Field)
                                    .max_lines(4u32)
                                    .text(p.thinking.text.clone())
                                    .cursor(p.thinking.utf16_cursor())
                                    .placeholder("Nasıl yaklaştın?")
                                    .on_edit(|e| {
                                        UiMsg::EditField(DIALOG_THINKING_ID.into(), e.clone())
                                    })
                                    .on_undo(UiMsg::UndoField(DIALOG_THINKING_ID.into()))
                                    .on_focus(UiMsg::Focus(FocusTarget::Thinking)),
                            ),
                    );

                if let Some(ref err) = self.validation_error {
                    body = body.child(
                        ui::text(err.clone())
                            .key("error")
                            .role("omp.ask.error")
                            .tone("error")
                            .wrap("word"),
                    );
                }

                let actions = ui::row()
                    .key("actions")
                    .role("omp.actions")
                    .prop("composerPart", "actions")
                    .justify("end")
                    .child(
                        ui::button("Çözümü Gönder")
                            .key("submit-pending")
                            .variant("primary")
                            .keys(["ctrl+enter"])
                            .on_click(UiMsg::SubmitPending),
                    );

                ui::col()
                    .key("pending")
                    .role("omp.overlay.ask")
                    .child(body)
                    .child(actions)
                    .into()
            }
        }
    }

    fn render_drawer_overlay(&self) -> Node<UiMsg> {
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
            DrawerTab::Plan => match &self.engine.plan {
                Some(tree) => {
                    let refs: Vec<&str> = self
                        .engine
                        .tagged_node_ids
                        .iter()
                        .map(String::as_str)
                        .collect();
                    let statuses = derive_plan_statuses(tree, &refs);
                    let md_block =
                        ui::md(format!("```mermaid\n{}```", tree.to_mermaid())).key("plan-md");
                    let items = tree.nodes.iter().map(|n| {
                        let mark = match statuses.get(&n.id).copied().unwrap_or(NodeStatus::Upcoming)
                        {
                            NodeStatus::Current => "●",
                            NodeStatus::Visited => "✓",
                            NodeStatus::Upcoming => "○",
                        };
                        ui::item(format!("{mark} {}", n.title))
                            .key(n.id.clone())
                            .detail(n.id.clone())
                    });
                    let mut list = ui::list()
                        .key("plan-list")
                        .children(items)
                        .on_select(|id| UiMsg::SelectPlanNode(id.to_owned()));
                    if let Some(ref sel) = self.selected_plan_node
                        && tree.nodes.iter().any(|n| &n.id == sel)
                    {
                        list = list.selected(format!("{PLAN_LIST_PREFIX}{sel}"));
                    }
                    let mut col = ui::col().key("plan-body").gap("sm").child(md_block).child(list);
                    if let Some(sel_id) = self.selected_plan_node.as_deref()
                        && let Some(node) = tree.nodes.iter().find(|n| n.id == sel_id)
                    {
                        let status_str = match statuses
                            .get(&node.id)
                            .copied()
                            .unwrap_or(NodeStatus::Upcoming)
                        {
                            NodeStatus::Current => "Aktif",
                            NodeStatus::Visited => "Tamamlandı",
                            NodeStatus::Upcoming => "Sırada",
                        };
                        col = col.child(
                            ui::card()
                                .key("plan-node-detail")
                                .head(node.title.clone())
                                .meta(format!("{} · {status_str}", node.id)),
                        );
                    }
                    col.into()
                }
                None => ui::text("Henüz plan oluşturulmadı.").key("no-plan").into(),
            },
            DrawerTab::Graph => {
                if self.cached_propositions.is_empty() {
                    ui::text("Bu oturuma bağlı önerme yok. Tam görünüm için `oku graph`.")
                        .key("no-props")
                        .into()
                } else {
                    let items = self.cached_propositions.iter().map(|p| {
                        ui::item(p.name.clone())
                            .key(p.id.clone())
                            .detail(p.id.clone())
                    });
                    ui::col()
                        .key("graph-body")
                        .gap("sm")
                        .child(ui::list().key("drawer-graph-list").children(items))
                        .child(
                            ui::text(
                                Span::new("Tam ekran gezgin: `oku graph` (Oku: Graph)").style("muted"),
                            )
                            .key("graph-hint"),
                        )
                        .into()
                }
            }
        };

        ui::overlay()
            .key("drawer")
            .role("omp.overlay.plan")
            .side("right")
            .size_fraction(0.38)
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

    /// Processes a single UI message or terminal input.
    pub fn handle_input(&mut self, store: &Store, input: Input<UiMsg>) {
        match input {
            Input::Msg(msg, _) => self.handle_msg(store, msg),
            Input::Event(Event::Edit(ev)) => {
                if let Some(buf) = self.buffer_by_id_mut(&ev.id) {
                    buf.apply_utf16_edit(ev.from, ev.to, &ev.text, ev.cursor, ev.len);
                    self.validation_error = None;
                }
            }
            Input::Event(Event::Undo(ev)) => {
                if let Some(buf) = self.buffer_by_id_mut(&ev.id) {
                    buf.undo();
                }
            }
            Input::Clipboard(bytes) => {
                if let Ok(text) = std::str::from_utf8(&bytes)
                    && let Some((buf, multiline)) = self.active_editor_mut()
                {
                    buf.insert_paste(text, multiline);
                    self.validation_error = None;
                }
            }
            Input::Key(key) => self.handle_key(store, &key),
            Input::Event(_) => {}
        }
    }

    pub fn handle_msg(&mut self, store: &Store, msg: UiMsg) {
        self.escape_armed_at = None;
        self.ctrl_c_armed_at = None;
        match msg {
            UiMsg::SendComposer(text) => {
                if text == self.composer.text {
                    let _ = self.composer.take_and_remember();
                }
                self.handle_composer_send(store, text);
            }
            UiMsg::SubmitComposer => {
                let text = self.composer.take_and_remember();
                self.handle_composer_send(store, text);
            }
            UiMsg::Focus(target) => {
                self.focus = target;
            }
            UiMsg::EditField(id, ev) => {
                if let Some(buf) = self.buffer_by_id_mut(&id) {
                    buf.apply_utf16_edit(ev.from, ev.to, &ev.text, ev.cursor, ev.len);
                    self.validation_error = None;
                }
            }
            UiMsg::UndoField(id) => {
                if let Some(buf) = self.buffer_by_id_mut(&id) {
                    buf.undo();
                }
            }
            UiMsg::ToggleOption(idx) => {
                if let Some(ActiveInteraction::Question(ref mut q)) = self.active_pending {
                    self.validation_error = None;
                    q.dont_know = false;
                    q.use_other = false;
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
                if let Some(ActiveInteraction::Question(ref mut q)) = self.active_pending {
                    self.validation_error = None;
                    q.dont_know = !q.dont_know;
                    if q.dont_know {
                        q.selected.clear();
                        q.use_other = false;
                    }
                }
            }
            UiMsg::ToggleOther => {
                if let Some(ActiveInteraction::Question(ref mut q)) = self.active_pending
                    && q.allows_other()
                {
                    self.validation_error = None;
                    q.use_other = !q.use_other;
                    if q.use_other {
                        q.dont_know = false;
                        q.selected.clear();
                        self.focus = FocusTarget::Other;
                    } else {
                        self.focus = FocusTarget::QuestionOptions;
                    }
                }
            }
            UiMsg::SetConfidence(idx) => {
                if let Some(ActiveInteraction::Question(ref mut q)) = self.active_pending {
                    q.confidence_idx = idx.min(CONFIDENCE_STOPS.len() - 1);
                }
            }
            UiMsg::RevealCheck => {
                if let Some(ActiveInteraction::Question(ref mut q)) = self.active_pending {
                    self.validation_error = None;
                    q.revealed = true;
                    self.focus = if q.has_options() {
                        FocusTarget::QuestionOptions
                    } else {
                        FocusTarget::Answer
                    };
                }
            }
            UiMsg::SubmitPending => {
                self.try_submit_pending(store);
            }
            UiMsg::ToggleDrawer => {
                self.drawer_open = !self.drawer_open;
                if self.drawer_open {
                    self.props_dirty = true;
                }
            }
            UiMsg::SetDrawerTab(tab) => {
                self.drawer_tab = tab;
                if tab == DrawerTab::Graph {
                    self.props_dirty = true;
                }
            }
            UiMsg::SelectPlanNode(id) => {
                let key = item_key(&id);
                if self
                    .engine
                    .plan
                    .as_ref()
                    .is_some_and(|tree| tree.nodes.iter().any(|n| n.id == key))
                {
                    self.selected_plan_node = Some(key.to_owned());
                }
            }
            UiMsg::ToggleThought(entry_idx, th_idx, collapsed) => {
                self.thought_folds.insert((entry_idx, th_idx), collapsed);
            }
            UiMsg::CycleThinking => {
                self.cycle_thinking_level();
            }
            UiMsg::AbortTurn => {
                if self.engine.working {
                    self.engine.abort_turn(store);
                }
            }
        }
    }

    fn handle_key(&mut self, store: &Store, key: &tern_sdk::Key) {
        if key.is("ctrl+c") {
            self.escape_armed_at = None;
            if !self.composer.text.is_empty() && self.focus == FocusTarget::Composer {
                self.composer.clear();
            } else if self.engine.working {
                self.engine.abort_turn(store);
            } else if self
                .ctrl_c_armed_at
                .take()
                .is_some_and(|at| at.elapsed() < EXIT_ARM_WINDOW)
            {
                self.should_quit = true;
            } else {
                self.ctrl_c_armed_at = Some(Instant::now());
                self.engine.transcript.push(EngineTranscriptEntry::Notice {
                    tone: NoticeTone::Info,
                    text: "Çıkmak için tekrar Ctrl+C basın (veya /quit).".into(),
                });
            }
            return;
        }
        self.ctrl_c_armed_at = None;

        if key.is("ctrl+p") {
            self.escape_armed_at = None;
            self.drawer_open = !self.drawer_open;
            if self.drawer_open {
                self.props_dirty = true;
            }
            return;
        }

        if key.is("ctrl+enter") && self.active_pending.is_some() {
            self.escape_armed_at = None;
            self.try_submit_pending(store);
            return;
        }

        if key.is("escape") {
            if self.engine.working {
                self.escape_armed_at = None;
                self.engine.abort_turn(store);
            } else if self.drawer_open {
                self.escape_armed_at = None;
                self.drawer_open = false;
            } else if self.active_pending.is_some() && self.focus == FocusTarget::Composer {
                // Reclaim keys back to the docked question/problem card.
                self.escape_armed_at = None;
                self.focus = match &self.active_pending {
                    Some(ActiveInteraction::Question(q)) if !q.revealed || q.has_options() => {
                        FocusTarget::QuestionOptions
                    }
                    _ => FocusTarget::Answer,
                };
            } else if self
                .escape_armed_at
                .take()
                .is_some_and(|at| at.elapsed() < EXIT_ARM_WINDOW)
            {
                self.should_quit = true;
            } else {
                self.escape_armed_at = Some(Instant::now());
                self.engine.transcript.push(EngineTranscriptEntry::Notice {
                    tone: NoticeTone::Info,
                    text: "Çıkmak için tekrar Esc basın (veya /quit).".into(),
                });
            }
            return;
        }
        self.escape_armed_at = None;

        if key.is("tab") {
            self.cycle_focus(false);
            return;
        }
        if key.is("shift+tab") {
            self.cycle_focus(true);
            return;
        }

        // Non-editor pending interaction hotkeys (`1`–`9`, `←`/`→`, `Enter`/`Space` reveal).
        if matches!(
            self.focus,
            FocusTarget::QuestionOptions | FocusTarget::Confidence
        ) && let Some(ActiveInteraction::Question(ref mut q)) = self.active_pending
        {
            if !q.revealed {
                if key.is("enter") || key.is("space") {
                    q.revealed = true;
                    self.validation_error = None;
                    self.focus = if q.has_options() {
                        FocusTarget::QuestionOptions
                    } else {
                        FocusTarget::Answer
                    };
                }
                return;
            }
            if !key.ctrl
                && !key.alt
                && !key.meta
                && let Some(d) = key
                    .typed()
                    .and_then(|t| t.chars().next().filter(|_| t.len() == 1))
                    .and_then(|c| c.to_digit(10))
                    .filter(|&d| (1..=9).contains(&d))
            {
                let idx = (d - 1) as usize;
                let opt_len = q.display_order.len();
                if idx < opt_len {
                    self.handle_msg(store, UiMsg::ToggleOption(idx));
                } else if q.is_graded_mc() && idx == opt_len {
                    self.handle_msg(store, UiMsg::ToggleDontKnow);
                } else if q.allows_other() && idx == opt_len {
                    self.handle_msg(store, UiMsg::ToggleOther);
                }
                return;
            }
            if q.is_graded_mc() && !q.dont_know {
                if key.is("left") {
                    q.confidence_idx = q.confidence_idx.saturating_sub(1);
                    return;
                }
                if key.is("right") {
                    q.confidence_idx = (q.confidence_idx + 1).min(CONFIDENCE_STOPS.len() - 1);
                    return;
                }
            }
            if key.is("enter") {
                self.try_submit_pending(store);
                return;
            }
            return;
        }

        // Editor input handling via TextBuffer::handle_key.
        let focus = self.focus;
        if let Some((buf, multiline)) = self.active_editor_mut() {
            match buf.handle_key(key, multiline) {
                KeyOutcome::Submit => {
                    if focus == FocusTarget::Composer {
                        let text = self.composer.take_and_remember();
                        self.handle_composer_send(store, text);
                    } else if focus == FocusTarget::Other {
                        self.try_submit_pending(store);
                    } else if let Some((buf2, _)) = self.active_editor_mut() {
                        buf2.insert("\n");
                    }
                }
                KeyOutcome::Handled => {
                    self.validation_error = None;
                }
                KeyOutcome::Ignored => {}
            }
        }
    }

    fn handle_composer_send(&mut self, store: &Store, raw: String) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(rest) = trimmed.strip_prefix('/') {
            let mut parts = rest.splitn(2, char::is_whitespace);
            let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
            let arg = parts.next().map(str::trim).filter(|s| !s.is_empty());
            match cmd.as_str() {
                "quit" | "exit" => {
                    self.should_quit = true;
                    return;
                }
                "plan" => {
                    self.drawer_open = true;
                    self.drawer_tab = DrawerTab::Plan;
                    return;
                }
                "graph" => {
                    self.drawer_open = true;
                    self.drawer_tab = DrawerTab::Graph;
                    self.props_dirty = true;
                    return;
                }
                "model" => {
                    match arg {
                        Some(m) => {
                            self.model_override = Some(m.to_owned());
                            self.engine.usage.model = Some(m.to_owned());
                            self.pending_relaunch = true;
                            self.engine.transcript.push(EngineTranscriptEntry::Notice {
                                tone: NoticeTone::Info,
                                text: format!("Model güncellendi: {m}"),
                            });
                        }
                        None => {
                            let cur = self
                                .engine
                                .usage
                                .model
                                .as_deref()
                                .unwrap_or("omp default");
                            self.engine.transcript.push(EngineTranscriptEntry::Notice {
                                tone: NoticeTone::Info,
                                text: format!("Aktif model: {cur} (değiştirmek için `/model <ad>`)"),
                            });
                        }
                    }
                    return;
                }
                "thinking" => {
                    match arg {
                        Some(lvl) => {
                            let norm = normalize_effort(lvl);
                            self.thinking_override = Some(norm.to_owned());
                            self.engine.usage.thinking = Some(norm.to_owned());
                            self.pending_relaunch = true;
                            self.engine.transcript.push(EngineTranscriptEntry::Notice {
                                tone: NoticeTone::Info,
                                text: format!("Düşünme düzeyi güncellendi: {norm}"),
                            });
                        }
                        None => {
                            self.cycle_thinking_level();
                        }
                    }
                    return;
                }
                "phase" => {
                    match arg {
                        Some(target) => {
                            let parsed = match target.to_ascii_lowercase().as_str() {
                                "probe" => Some(Phase::Probe),
                                "plan" => Some(Phase::Plan),
                                "teach" => Some(Phase::Teach),
                                "practice" => Some(Phase::Practice),
                                _ => None,
                            };
                            if let Some(p) = parsed {
                                self.engine.phase = p;
                                let plan_s = self
                                    .engine
                                    .plan
                                    .as_ref()
                                    .and_then(|pt| serde_json::to_string(pt).ok());
                                let _ = store.update_session_phase_and_plan(
                                    &self.engine.session_id,
                                    p,
                                    plan_s.as_deref(),
                                );
                                self.pending_relaunch = true;
                                self.engine.transcript.push(EngineTranscriptEntry::Notice {
                                    tone: NoticeTone::Info,
                                    text: format!("Aşama değiştirildi: {}", p.as_str()),
                                });
                            } else {
                                self.engine.transcript.push(EngineTranscriptEntry::Notice {
                                    tone: NoticeTone::Warning,
                                    text: "Geçersiz aşama. Kullanım: `/phase probe|plan|teach|practice`".into(),
                                });
                            }
                        }
                        None => {
                            self.engine.transcript.push(EngineTranscriptEntry::Notice {
                                tone: NoticeTone::Info,
                                text: format!("Aktif aşama: {}", self.engine.phase.as_str()),
                            });
                        }
                    }
                    return;
                }
                _ => {}
            }
        }

        if let Err(err) = self.engine.send_user_message(store, trimmed) {
            self.engine.transcript.push(EngineTranscriptEntry::Notice {
                tone: NoticeTone::Warning,
                text: err,
            });
        }
    }

    fn cycle_thinking_level(&mut self) {
        let cur = self
            .engine
            .usage
            .thinking
            .as_deref()
            .or(self.thinking_override.as_deref())
            .unwrap_or("medium");
        let idx = EFFORT_LEVELS
            .iter()
            .position(|&l| l.eq_ignore_ascii_case(cur))
            .unwrap_or(3);
        let next = EFFORT_LEVELS[(idx + 1) % EFFORT_LEVELS.len()];
        self.thinking_override = Some(next.to_owned());
        self.engine.usage.thinking = Some(next.to_owned());
        self.pending_relaunch = true;
        self.engine.transcript.push(EngineTranscriptEntry::Notice {
            tone: NoticeTone::Info,
            text: format!("Düşünme düzeyi: {next}"),
        });
    }

    fn try_submit_pending(&mut self, store: &Store) {
        let Some(ref pending) = self.active_pending else {
            return;
        };
        let check = match pending {
            ActiveInteraction::Question(q) => q.validate(),
            ActiveInteraction::Problem(p) => p.validate(),
        };
        if let Err(msg) = check {
            self.validation_error = Some(msg.to_owned());
            return;
        }
        self.validation_error = None;
        let Some(pending) = self.active_pending.take() else {
            return;
        };
        self.focus = FocusTarget::Composer;
        match pending {
            ActiveInteraction::Question(q) => {
                let answer = q.build_answer();
                if let Err(err) = self.engine.submit_question_answer(store, answer) {
                    self.engine.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Error,
                        text: err,
                    });
                }
            }
            ActiveInteraction::Problem(p) => {
                if let Err(err) =
                    self.engine
                        .submit_problem_attempt(store, &p.answer.text, &p.thinking.text)
                {
                    self.engine.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Error,
                        text: err,
                    });
                }
            }
        }
    }
}

/// Headless-testable session event loop driving `SessionApp<B>` over any `tern_sdk::Session`
/// and any `AgentBackend`.
pub fn run_session_loop<B, F, E>(
    session: &mut Session<UiMsg>,
    sf: Surface,
    store: &Store,
    app: &mut SessionApp<B>,
    mut on_relaunch: F,
    mut on_extract: E,
) -> Result<(), Box<dyn std::error::Error>>
where
    B: AgentBackend,
    F: FnMut(&SessionApp<B>, bool) -> Result<B, Box<dyn std::error::Error>>,
    E: FnMut(&str),
{
    install_session_stylesheet(session, sf)?;
    app.sync_from_engine();
    app.refresh_propositions_if_needed(store);
    render_and_sync(session, sf, app)?;

    loop {
        let actions = app.engine.drain_events(store);
        let mut need_probe_handoff = false;
        for action in actions {
            match action {
                EngineAction::PlanUpdated => {
                    app.drawer_open = true;
                    app.drawer_tab = DrawerTab::Plan;
                    app.props_dirty = true;
                }
                EngineAction::ProbeHandoffReady { .. } => {
                    need_probe_handoff = true;
                }
                EngineAction::ExtractionEligible => {
                    on_extract(&app.engine.session_id);
                }
                EngineAction::PhaseChanged { .. } | EngineAction::OmpEnded(_) => {}
            }
        }

        if need_probe_handoff {
            let new_backend = on_relaunch(app, false)?;
            app.engine.swap_backend(new_backend);
            let handoff = app.engine.build_teacher_handoff_prompt();
            let _ = app.engine.send_user_message(store, &handoff);
        } else if app.pending_relaunch {
            app.pending_relaunch = false;
            if let Ok(new_backend) = on_relaunch(app, true) {
                app.engine.swap_backend(new_backend);
            }
        }

        app.sync_from_engine();
        app.refresh_propositions_if_needed(store);
        render_and_sync(session, sf, app)?;

        if app.should_quit {
            break;
        }

        // Wait for the next input or wake, then coalesce any burst of queued inputs before re-rendering.
        match session.next(None) {
            Ok(Some(first)) => {
                app.handle_input(store, first);
                while !app.should_quit {
                    match session.next(Some(Duration::ZERO)) {
                        Ok(Some(next)) => app.handle_input(store, next),
                        Ok(None) => break,
                        Err(tern_sdk::Error::InputClosed) => {
                            app.should_quit = true;
                            break;
                        }
                        Err(err) => return Err(err.into()),
                    }
                }
            }
            Ok(None) => {}
            Err(tern_sdk::Error::InputClosed) => break,
            Err(err) => return Err(err.into()),
        }

        if app.should_quit {
            break;
        }
    }

    Ok(())
}

fn render_and_sync<B: AgentBackend>(
    session: &mut Session<UiMsg>,
    sf: Surface,
    app: &mut SessionApp<B>,
) -> Result<(), tern_sdk::Error> {
    session.render(sf, app.view())?;
    for id in app.collect_newly_settleable_ids() {
        session.settle(sf, &id)?;
    }
    let desired = app.desired_focus_id().map(str::to_owned);
    if desired != app.last_focus_id {
        session.focus(sf, desired.as_deref())?;
        app.last_focus_id = desired;
    }
    Ok(())
}

pub fn run_session_surface(
    cfg: &Config,
    store: &Store,
    db_session: &DbSession,
    model: Option<String>,
    thinking: Option<String>,
    initial_topic: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    if cfg.omp_bin.is_none() {
        return Err("`omp` binary bulunamadı. PATH'e ekleyin veya OMP_BIN ayarlayın.".into());
    }

    let Some(mut session) = Session::<UiMsg>::connect(
        Options::new()
            .app("oku")
            .version(env!("CARGO_PKG_VERSION"))
            .feature(feature::EDIT)
            .feature(feature::UNDO)
            .feature(feature::SEND),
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

    let trace = TraceLogger::from_optional_path(cfg.trace_path.as_deref(), &db_session.id)?;

    // Build initial system prompt using a temporary preview of phase/plan before spawning.
    let initial_plan = db_session
        .plan_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::domain::plan::PlanTree>(s).ok());
    let initial_prompt = match db_session.phase {
        Phase::Probe => crate::prompts::prober_system_prompt(db_session.mechanics, true),
        Phase::Plan | Phase::Teach => {
            let plan_m = initial_plan
                .as_ref()
                .map(crate::domain::plan::PlanTree::to_mermaid);
            crate::prompts::teacher_system_prompt(db_session.mechanics, plan_m.as_deref())
        }
        Phase::Practice => crate::prompts::practitioner_system_prompt(true),
    };

    let rpc = spawn_omp_for_session(
        cfg,
        &SessionSpawnSpec {
            session_id: db_session.id.clone(),
            system_prompt: initial_prompt,
            model: model.clone(),
            thinking: thinking.clone(),
            continue_if_present: initial_topic.is_none(),
        },
        trace.clone(),
        wake_fn.clone(),
    )?;

    let mut engine = SessionEngine::new(db_session, rpc, model.clone(), thinking.clone(), trace.clone());
    engine.hydrate_from_store(store)?;
    engine.init_backend();

    if let Some(topic) = initial_topic {
        let _ = engine.send_user_message(store, &format!("Konu: {topic}"));
    }

    let mut app = SessionApp::new(engine, model, thinking);
    let extraction_in_flight = Arc::new(AtomicBool::new(false));
    let bg_cfg_base = cfg.clone();

    let result = run_session_loop(
        &mut session,
        sf,
        store,
        &mut app,
        |app, continue_if_present| {
            let spec = SessionSpawnSpec {
                session_id: app.engine.session_id.clone(),
                system_prompt: app.engine.build_phase_system_prompt(),
                model: app.model_override.clone(),
                thinking: app.thinking_override.clone(),
                continue_if_present,
            };
            Ok(spawn_omp_for_session(cfg, &spec, trace.clone(), wake_fn.clone())?)
        },
        |session_id| {
            if extraction_in_flight
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                let bg_cfg = bg_cfg_base.clone();
                let bg_session_id = session_id.to_owned();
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
        },
    );

    session.close()?;
    result
}

fn normalize_effort(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => "off",
        "minimal" | "min" => "minimal",
        "low" => "low",
        "high" => "high",
        "xhigh" | "max" => "xhigh",
        _ => "medium",
    }
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let tenths = (ms + 50) / 100;
    if tenths < 100 {
        format!("{}.{}s", tenths / 10, tenths % 10)
    } else if tenths < 600 {
        format!("{}s", (tenths + 5) / 10)
    } else {
        let s = (ms + 500) / 1000;
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

fn compact_count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{}K", (n + 500) / 1000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

fn problem_mode_label(mode: ProblemMode) -> &'static str {
    match mode {
        ProblemMode::Recall => "recall",
        ProblemMode::Discrimination => "discrimination",
        ProblemMode::Composition => "composition",
    }
}

fn render_option_row(
    key: String,
    number: usize,
    label: &str,
    description: Option<&str>,
    active: bool,
    on_click: UiMsg,
) -> Node<UiMsg> {
    let mut content = ui::col()
        .key("content")
        .grow(1.0)
        .shrink(1.0)
        .gap("xs")
        .child(
            ui::md(normalize_inline_latex(label))
                .key("label")
                .role("oku.ask.option.label"),
        );
    if let Some(desc) = description
        && !desc.trim().is_empty()
    {
        content = content.child(
            ui::md(normalize_inline_latex(desc))
                .key("desc")
                .role("oku.ask.option.desc"),
        );
    }

    let mut row = ui::row()
        .key(key)
        .role("oku.ask.option")
        .align("start")
        .gap("sm")
        .on_click(on_click)
        .child(
            ui::text(number.to_string())
                .key("num")
                .role("oku.ask.option.num")
                .wrap("none"),
        )
        .child(content);
    if active {
        row = row.tone("accent");
    }
    row.into()
}

/// Normalizes model-emitted double-escaped LaTeX commands (`\\mapsto` -> `\mapsto`)
/// inside inline `$...$` math spans while leaving code spans, fenced code blocks,
/// and `\begin{...}` environments (matrices/aligned/cases `\\` row breaks) untouched.
pub fn normalize_inline_latex(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        // Skip fenced code blocks ```...``` verbatim.
        if bytes[i..].starts_with(b"```") {
            let start = i;
            i += 3;
            while i < len {
                if bytes[i..].starts_with(b"```") {
                    i += 3;
                    break;
                }
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }

        // Skip inline code spans `...` verbatim.
        if bytes[i] == b'`' {
            let start = i;
            let mut ticks = 0;
            while i < len && bytes[i] == b'`' {
                ticks += 1;
                i += 1;
            }
            while i < len {
                if bytes[i] == b'`' {
                    let close_start = i;
                    let mut close_ticks = 0;
                    while i < len && bytes[i] == b'`' {
                        close_ticks += 1;
                        i += 1;
                    }
                    if close_ticks == ticks {
                        break;
                    }
                    let _ = close_start;
                } else {
                    i += 1;
                }
            }
            out.push_str(&input[start..i]);
            continue;
        }

        // Skip display math `$$...$$` verbatim so multiline environments keep `\\`.
        if bytes[i..].starts_with(b"$$") {
            let start = i;
            i += 2;
            while i < len {
                if bytes[i..].starts_with(b"$$") {
                    i += 2;
                    break;
                }
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }

        // Inline math `$...$` (not escaped `\$`).
        if bytes[i] == b'$' && (i == 0 || bytes[i - 1] != b'\\') {
            let start = i + 1;
            let mut j = start;
            let mut found_close = false;
            while j < len {
                if bytes[j] == b'$' && bytes[j - 1] != b'\\' {
                    found_close = true;
                    break;
                }
                if bytes[j] == b'\n' {
                    break;
                }
                j += 1;
            }
            if found_close && j > start {
                let inner = &input[start..j];
                out.push('$');
                if inner.contains("\\begin{") {
                    out.push_str(inner);
                } else {
                    collapse_double_escaped_commands(inner, &mut out);
                }
                out.push('$');
                i = j + 1;
                continue;
            }
        }

        // Copy one full UTF-8 char.
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn collapse_double_escaped_commands(math: &str, out: &mut String) {
    let bytes = math.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if i + 2 < len
            && bytes[i] == b'\\'
            && bytes[i + 1] == b'\\'
            && bytes[i + 2].is_ascii_alphabetic()
            && (i == 0 || bytes[i - 1] != b'\\')
        {
            out.push('\\');
            i += 2;
            continue;
        }
        let ch = math[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
}

fn miss_class_label(mc: MissClass) -> &'static str {
    match mc {
        MissClass::Cue => "cue",
        MissClass::Discrimination => "discrimination",
        MissClass::Execution => "execution",
        MissClass::Careless => "careless",
        MissClass::Structural => "structural",
    }
}
