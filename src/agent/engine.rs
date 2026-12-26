use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent::AgentBackend;
use crate::agent::omp_rpc::{OmpEvent, OmpLaunchOptions, OmpRpc, TokenUsage};
use crate::agent::tools::{
    PendingInteraction, ToolContext, ToolDispatchOutcome, ToolSideEffect, dispatch_host_tool,
    host_tool_definitions,
};
use crate::agent::trace::TraceLogger;
use crate::config::Config;
use crate::domain::phase::{PracticeGate, TeachEvent, advance_teach_phase};
use crate::domain::plan::PlanTree;
use crate::domain::question::{
    ConcludePayload, ProblemMode, ProblemPrompt, QuestionAnswer, QuizType,
    compact_answer_for_model,
};
use crate::prompts::{practitioner_system_prompt, prober_system_prompt, teacher_system_prompt};
use crate::store::{Mechanics, MessageRecord, Phase, Session as DbSession, SessionKind, Store};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageState {
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub context_percent: Option<f64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_total: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExecStatus {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolExecution {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub status: ToolExecStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThoughtBlock {
    pub text: String,
    pub streaming: bool,
    pub folded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeTone {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EngineTranscriptEntry {
    Learner(String),
    Assistant {
        message_id: String,
        text: String,
        streaming: bool,
        interrupted: bool,
        thoughts: Vec<ThoughtBlock>,
        tools: Vec<ToolExecution>,
    },
    Notice {
        tone: NoticeTone,
        text: String,
    },
    AnsweredQuestion {
        tool_name: String,
        question: String,
        quiz_type: Option<QuizType>,
        node_id: Option<String>,
        answer: QuestionAnswer,
        correct_labels: Vec<String>,
        committed_answer: Option<String>,
        explanation: Option<String>,
    },
    ConcludedProblem {
        statement: String,
        mode: ProblemMode,
        model_solution: String,
        targets: Vec<String>,
        payload: ConcludePayload,
    },
}

#[derive(Debug, Clone)]
pub struct ActiveProblemState {
    pub prompt: ProblemPrompt,
    pub submitted_attempts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineAction {
    PhaseChanged { from: Phase, to: Phase },
    PlanUpdated,
    ProbeHandoffReady { summary: String },
    ExtractionEligible,
    OmpEnded(String),
}

/// Headless pedagogical session controller shared by Tern UI, deterministic replay tests,
/// and live `omp` prompt evaluations.
pub struct SessionEngine<B: AgentBackend> {
    pub session_id: String,
    pub kind: SessionKind,
    pub phase: Phase,
    pub mechanics: Mechanics,
    pub title: String,
    pub plan: Option<PlanTree>,
    pub tagged_node_ids: Vec<String>,
    pub practice_gate: PracticeGate,
    pub active_problem: Option<ActiveProblemState>,
    pub transcript: Vec<EngineTranscriptEntry>,
    pub pending: Option<PendingInteraction>,
    pub working: bool,
    pub aborting: bool,
    pub usage: UsageState,
    pub turn_id: u64,
    pub probe_summary: Option<String>,
    pub omp_session_id: Option<String>,
    pub backend: B,
    pub trace: Option<Arc<TraceLogger>>,

    in_flight_prompt_id: Option<String>,
    pending_get_state_id: Option<String>,
    persisted_assistant_ids: BTreeSet<String>,
    probe_qa_digest: Vec<String>,
    next_local_msg_seq: u64,
}

impl<B: AgentBackend> SessionEngine<B> {
    pub fn new(
        db_session: &DbSession,
        backend: B,
        model_label: Option<String>,
        thinking_label: Option<String>,
        trace: Option<Arc<TraceLogger>>,
    ) -> Self {
        let plan = db_session
            .plan_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<PlanTree>(s).ok());
        Self {
            session_id: db_session.id.clone(),
            kind: db_session.kind,
            phase: db_session.phase,
            mechanics: db_session.mechanics,
            title: db_session.title.clone(),
            plan,
            tagged_node_ids: Vec::new(),
            practice_gate: PracticeGate::default(),
            active_problem: None,
            transcript: Vec::new(),
            pending: None,
            working: false,
            aborting: false,
            usage: UsageState {
                model: model_label,
                thinking: thinking_label,
                ..UsageState::default()
            },
            turn_id: 0,
            probe_summary: None,
            omp_session_id: db_session.omp_session_id.clone(),
            backend,
            trace,
            in_flight_prompt_id: None,
            pending_get_state_id: None,
            persisted_assistant_ids: BTreeSet::new(),
            probe_qa_digest: Vec::new(),
            next_local_msg_seq: 0,
        }
    }

    /// Rehydrates transcript, `tagged_node_ids`, `active_problem`, and `practice_gate`
    /// from persisted SQLite messages (for `oku resume`).
    pub fn hydrate_from_store(&mut self, store: &Store) -> Result<(), crate::store::StoreError> {
        let records = store.list_messages(&self.session_id)?;
        self.transcript.clear();
        self.tagged_node_ids.clear();
        self.active_problem = None;
        self.practice_gate = PracticeGate::default();
        self.persisted_assistant_ids.clear();
        self.probe_qa_digest.clear();

        for rec in records {
            self.apply_persisted_message(&rec);
        }
        self.log_snapshot("hydrated");
        Ok(())
    }

    fn apply_persisted_message(&mut self, rec: &MessageRecord) {
        let val = serde_json::from_str::<Value>(&rec.payload_json).unwrap_or(Value::Null);
        match (rec.role.as_str(), rec.kind.as_str()) {
            ("user", "text") => {
                if let Some(text) = val.get("text").and_then(Value::as_str) {
                    self.transcript
                        .push(EngineTranscriptEntry::Learner(text.to_owned()));
                }
            }
            ("assistant", "text") => {
                let text = val
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let interrupted = val
                    .get("interrupted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.persisted_assistant_ids.insert(rec.id.clone());
                self.transcript.push(EngineTranscriptEntry::Assistant {
                    message_id: rec.id.clone(),
                    text,
                    streaming: false,
                    interrupted,
                    thoughts: Vec::new(),
                    tools: Vec::new(),
                });
            }
            ("assistant", "question_posed") => {
                if let Some(nid) = val
                    .get("node_id")
                    .or_else(|| val.get("nodeId"))
                    .and_then(Value::as_str)
                    && !nid.trim().is_empty()
                {
                    self.tagged_node_ids.push(nid.to_owned());
                }
            }
            ("user", "answer") => {
                if let Some(nid) = val
                    .get("node_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    && self.tagged_node_ids.last().map(String::as_str) != Some(nid)
                {
                    self.tagged_node_ids.push(nid.to_owned());
                }
                if let Ok(entry) = serde_json::from_value::<EngineTranscriptEntry>(val.clone()) {
                    self.transcript.push(entry);
                } else {
                    let q = val
                        .get("question")
                        .and_then(Value::as_str)
                        .unwrap_or("Soru")
                        .to_owned();
                    let detail = val
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| {
                            val.get("answers")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                        })
                        .unwrap_or_else(|| {
                            if val.get("dontKnow").and_then(Value::as_bool) == Some(true) {
                                "Bilmiyorum".into()
                            } else {
                                String::new()
                            }
                        });
                    self.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Info,
                        text: format!("{q}: {detail}"),
                    });
                }
            }
            ("assistant", "problem_posed") => {
                if let Ok(prompt) = serde_json::from_value::<ProblemPrompt>(val) {
                    let _ = self.practice_gate.start_problem();
                    self.active_problem = Some(ActiveProblemState {
                        prompt,
                        submitted_attempts: Vec::new(),
                    });
                }
            }
            ("user", "problem_attempt") => {
                let ans = val
                    .get("answer")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if let Some(ref mut ap) = self.active_problem {
                    ap.submitted_attempts.push(ans.clone());
                }
                if !ans.trim().is_empty() {
                    self.transcript.push(EngineTranscriptEntry::Learner(ans));
                }
            }
            ("assistant", "problem_concluded") => {
                let _ = self.practice_gate.conclude_problem();
                self.active_problem = None;
                if let Ok(entry) = serde_json::from_value::<EngineTranscriptEntry>(val) {
                    self.transcript.push(entry);
                }
            }
            ("system", "probe_done") => {
                if let Some(summary) = val.get("summary").and_then(Value::as_str) {
                    self.probe_summary = Some(summary.to_owned());
                    self.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Info,
                        text: format!("Ölçme tamamlandı: {summary}"),
                    });
                }
            }
            _ => {}
        }
    }

    /// Configures host tools, event filter, and queries initial model/thinking/usage state.
    pub fn init_backend(&mut self) {
        let defs = host_tool_definitions(self.phase, self.mechanics, true);
        self.backend.set_host_tools(&defs);
        self.backend.set_event_filter();
        self.pending_get_state_id = self.backend.get_state();
        self.log_snapshot("init_backend");
    }

    pub fn build_phase_system_prompt(&self) -> String {
        match self.phase {
            Phase::Probe => prober_system_prompt(self.mechanics, true),
            Phase::Plan | Phase::Teach => {
                let plan_m = self.plan.as_ref().map(PlanTree::to_mermaid);
                teacher_system_prompt(self.mechanics, plan_m.as_deref())
            }
            Phase::Practice => practitioner_system_prompt(true),
        }
    }

    /// Builds a context-preserving Teacher handoff prompt carrying the session topic,
    /// learner Q&A evidence from probing, and the prober's structured assessment.
    pub fn build_teacher_handoff_prompt(&self) -> String {
        let mut out = format!(
            "Probing is complete for the topic: \"{}\".\n\n",
            self.title
        );
        if !self.probe_qa_digest.is_empty() {
            out.push_str("Observed probing evidence:\n");
            for item in &self.probe_qa_digest {
                out.push_str("- ");
                out.push_str(item);
                out.push('\n');
            }
            out.push('\n');
        }
        if let Some(ref summary) = self.probe_summary
            && !summary.trim().is_empty()
        {
            out.push_str("Prober assessment:\n");
            out.push_str(summary.trim());
            out.push_str("\n\n");
        }
        out.push_str(
            "Now create the minimal dependency roadmap using `plan_init` (strict Mermaid `graph TD`), \
            briefly explain your teaching approach in prose (without duplicating the Mermaid diagram or outline), \
            and ask the learner to confirm the plan before teaching begins. Do NOT teach or call `quiz`/`explain` in this turn.",
        );
        out
    }

    pub fn swap_backend(&mut self, new_backend: B) {
        self.backend = new_backend;
        self.in_flight_prompt_id = None;
        self.pending_get_state_id = None;
        self.init_backend();
    }

    pub fn send_user_message(&mut self, store: &Store, raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty message".into());
        }
        if self.pending.is_some() {
            return Err(
                "a question or problem card is currently awaiting your response; submit it first"
                    .into(),
            );
        }
        self.turn_id += 1;
        self.transcript
            .push(EngineTranscriptEntry::Learner(trimmed.to_owned()));
        if self.phase == Phase::Probe {
            self.probe_qa_digest.push(format!("Learner: {trimmed}"));
        }
        let _ = store.append_message(
            &Uuid::new_v4().to_string(),
            &self.session_id,
            "user",
            "text",
            &json!({ "text": trimmed }).to_string(),
            trimmed,
        );
        self.working = true;
        self.aborting = false;
        let prompt_id = self.backend.send_prompt(trimmed);
        self.in_flight_prompt_id = Some(prompt_id.clone());
        self.log_trace(
            "user_action",
            json!({ "kind": "composer", "text": trimmed, "prompt_id": prompt_id }),
        );
        self.log_snapshot("user_message");
        Ok(prompt_id)
    }

    pub fn submit_question_answer(
        &mut self,
        store: &Store,
        answer: QuestionAnswer,
    ) -> Result<(), String> {
        let Some(PendingInteraction::Question(prompt)) = self.pending.take() else {
            return Err("no pending question to answer".into());
        };
        let compact = compact_answer_for_model(&prompt.tool_name, &answer);
        let correct_labels: Vec<String> = prompt
            .options
            .iter()
            .filter(|opt| {
                prompt
                    .correct_answers
                    .iter()
                    .any(|c| c == &opt.value || c == &opt.label)
            })
            .map(|opt| opt.label.clone())
            .collect();
        let committed_answer = if matches!(prompt.tool_name.as_str(), "recall" | "explain") {
            prompt.correct_answers.first().cloned()
        } else {
            None
        };

        if self.phase == Phase::Probe {
            self.probe_qa_digest.push(format!(
                "Q({}): {} -> {}",
                prompt.tool_name, prompt.question, compact
            ));
        }

        let entry = EngineTranscriptEntry::AnsweredQuestion {
            tool_name: prompt.tool_name.clone(),
            question: prompt.question.clone(),
            quiz_type: prompt.quiz_type,
            node_id: prompt.node_id.clone(),
            answer: answer.clone(),
            correct_labels,
            committed_answer,
            explanation: prompt.explanation.clone(),
        };
        let searchable = format!(
            "{} {} {}",
            prompt.question,
            answer.selected_labels.join(", "),
            answer.free_text.as_deref().unwrap_or("")
        );
        let persisted = serde_json::to_string(&entry).unwrap_or_else(|_| compact.to_string());
        let _ = store.append_message(
            &Uuid::new_v4().to_string(),
            &self.session_id,
            "user",
            "answer",
            &persisted,
            searchable.trim(),
        );
        self.transcript.push(entry);
        self.working = true;
        self.backend.send_host_tool_result(
            &prompt.tool_call_id,
            &compact.to_string(),
            &compact,
            false,
        );
        self.log_trace(
            "user_action",
            json!({
                "kind": "answer_question",
                "tool": prompt.tool_name,
                "call_id": prompt.tool_call_id,
                "payload": compact,
            }),
        );
        self.log_snapshot("answer_question");
        Ok(())
    }

    pub fn submit_problem_attempt(
        &mut self,
        store: &Store,
        answer_text: &str,
        thinking_text: &str,
    ) -> Result<(), String> {
        let Some(PendingInteraction::Problem(prompt)) = self.pending.take() else {
            return Err("no pending practice problem to answer".into());
        };
        let ans = answer_text.trim().to_owned();
        let think = thinking_text.trim().to_owned();
        let payload = json!({
            "answer": ans,
            "thinking": think,
        });
        if let Some(ref mut ap) = self.active_problem {
            ap.submitted_attempts.push(ans.clone());
        }
        if !ans.is_empty() {
            self.transcript
                .push(EngineTranscriptEntry::Learner(ans.clone()));
        }
        let _ = store.append_message(
            &Uuid::new_v4().to_string(),
            &self.session_id,
            "user",
            "problem_attempt",
            &payload.to_string(),
            &ans,
        );
        self.working = true;
        self.backend.send_host_tool_result(
            &prompt.tool_call_id,
            &payload.to_string(),
            &payload,
            false,
        );
        self.log_trace(
            "user_action",
            json!({
                "kind": "answer_problem",
                "call_id": prompt.tool_call_id,
                "payload": payload,
            }),
        );
        self.log_snapshot("answer_problem");
        Ok(())
    }

    pub fn abort_turn(&mut self, store: &Store) {
        self.aborting = true;
        self.persist_streaming_assistant(store, true);
        self.finish_streaming(true);
        self.backend.abort();
        self.log_trace("user_action", json!({ "kind": "abort" }));
        self.log_snapshot("abort_turn");
    }

    /// Drains all currently queued events from the backend receiver and applies them.
    pub fn drain_events(&mut self, store: &Store) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        while let Ok(ev) = self.backend.receiver().try_recv() {
            actions.extend(self.handle_event(store, ev));
        }
        actions
    }

    pub fn handle_event(&mut self, store: &Store, ev: OmpEvent) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        match ev {
            OmpEvent::Ready => {}
            OmpEvent::AgentStart => {
                self.working = true;
                self.aborting = false;
            }
            OmpEvent::MessageStart { role, model } => {
                if role == "assistant" {
                    if let Some(m) = model
                        && !m.trim().is_empty()
                    {
                        self.usage.model = Some(m);
                    }
                    self.start_new_assistant_entry();
                }
            }
            OmpEvent::ThoughtStart => {
                let entry = self.ensure_streaming_assistant();
                if let EngineTranscriptEntry::Assistant { thoughts, .. } = entry {
                    thoughts.push(ThoughtBlock {
                        text: String::new(),
                        streaming: true,
                        folded: true,
                    });
                }
            }
            OmpEvent::ThoughtDelta(delta) => {
                let entry = self.ensure_streaming_assistant();
                if let EngineTranscriptEntry::Assistant { thoughts, .. } = entry {
                    if let Some(last) = thoughts.last_mut()
                        && last.streaming
                    {
                        last.text.push_str(&delta);
                    } else {
                        thoughts.push(ThoughtBlock {
                            text: delta,
                            streaming: true,
                            folded: true,
                        });
                    }
                }
            }
            OmpEvent::ThoughtEnd => {
                if let Some(EngineTranscriptEntry::Assistant { thoughts, .. }) =
                    self.transcript.last_mut()
                    && let Some(last) = thoughts.last_mut()
                {
                    last.streaming = false;
                }
            }
            OmpEvent::TextStart => {
                self.ensure_streaming_assistant();
            }
            OmpEvent::TextDelta(delta) => {
                let entry = self.ensure_streaming_assistant();
                if let EngineTranscriptEntry::Assistant { text, .. } = entry {
                    text.push_str(&delta);
                }
            }
            OmpEvent::TextEnd => {}
            OmpEvent::ToolExecutionStart {
                id,
                name,
                intent,
                args,
            } => {
                let target = ["path", "pattern", "query", "session", "nodeId"]
                    .iter()
                    .find_map(|k| args.get(*k).and_then(Value::as_str))
                    .map(str::to_owned);
                let entry = self.ensure_streaming_assistant();
                if let EngineTranscriptEntry::Assistant { tools, .. } = entry {
                    tools.push(ToolExecution {
                        id,
                        name,
                        intent,
                        target,
                        status: ToolExecStatus::Running,
                    });
                }
            }
            OmpEvent::ToolExecutionEnd {
                id,
                name: _,
                is_error,
            } => {
                for entry in self.transcript.iter_mut().rev() {
                    if let EngineTranscriptEntry::Assistant { tools, .. } = entry
                        && let Some(tool) = tools.iter_mut().rev().find(|t| t.id == id)
                    {
                        tool.status = if is_error {
                            ToolExecStatus::Failed
                        } else {
                            ToolExecStatus::Done
                        };
                        break;
                    }
                }
            }
            OmpEvent::MessageEnd {
                message_id,
                role,
                text,
                stop_reason,
                error_message,
                usage,
            } => {
                if role == "assistant" {
                    if let Some(u) = usage {
                        self.apply_usage(u);
                    }
                    let final_text = self.reconcile_assistant_message_end(&message_id, &text);
                    if !final_text.trim().is_empty() {
                        let persist_id = if message_id.is_empty() {
                            Uuid::new_v4().to_string()
                        } else {
                            message_id.clone()
                        };
                        if self.persisted_assistant_ids.insert(persist_id.clone()) {
                            let _ = store.append_message(
                                &persist_id,
                                &self.session_id,
                                "assistant",
                                "text",
                                &json!({ "text": final_text, "interrupted": false }).to_string(),
                                &final_text,
                            );
                        }
                    }
                    if stop_reason.as_deref() == Some("error") {
                        let err_msg = error_message
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| "Assistant turn failed".into());
                        self.transcript.push(EngineTranscriptEntry::Notice {
                            tone: NoticeTone::Error,
                            text: err_msg,
                        });
                        self.working = false;
                    }
                    self.log_snapshot("message_end");
                }
            }
            OmpEvent::Response {
                id,
                command,
                success,
                error,
                data,
            } => {
                if self.pending_get_state_id.as_deref() == Some(id.as_str())
                    || command == "get_state"
                {
                    self.pending_get_state_id = None;
                    if success {
                        self.apply_get_state_data(&data);
                    }
                } else if !success {
                    let msg = error.unwrap_or_else(|| format!("omp refused `{command}`"));
                    self.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Error,
                        text: format!("omp `{command}` hatası: {msg}"),
                    });
                    let matches_in_flight = if !id.is_empty() {
                        self.in_flight_prompt_id.as_deref() == Some(id.as_str())
                    } else {
                        command == "prompt"
                    };
                    if matches_in_flight {
                        self.in_flight_prompt_id = None;
                        self.finish_streaming(false);
                    }
                    self.log_snapshot("response_error");
                } else {
                    let matches_in_flight = if !id.is_empty() {
                        self.in_flight_prompt_id.as_deref() == Some(id.as_str())
                    } else {
                        command == "prompt"
                    };
                    if matches_in_flight
                        && data.get("agentInvoked").and_then(Value::as_bool) == Some(false)
                    {
                        self.in_flight_prompt_id = None;
                        self.finish_streaming(false);
                        self.transcript.push(EngineTranscriptEntry::Notice {
                            tone: NoticeTone::Warning,
                            text: "Komut yerel olarak işlendi (agent çağrılmadı).".into(),
                        });
                        self.log_snapshot("prompt_local_only");
                    }
                }
            }
            OmpEvent::ExtensionUiRequest { id, .. } => {
                if !id.is_empty() {
                    self.backend.send_extension_ui_cancel(&id);
                }
            }
            OmpEvent::HostToolCall {
                id,
                name,
                arguments,
            } => {
                // Persist any assistant text streamed immediately before the tool call.
                self.persist_streaming_assistant(store, false);
                let outcome = dispatch_host_tool(
                    &mut ToolContext {
                        store,
                        phase: self.phase,
                        current_plan: self.plan.as_ref(),
                        practice_gate: &mut self.practice_gate,
                        has_unresolved_question: self.pending.is_some(),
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
                        self.log_trace(
                            "tool_dispatch",
                            json!({
                                "call_id": id,
                                "name": name,
                                "args": arguments,
                                "outcome": "immediate",
                                "is_error": is_error,
                                "content": content,
                            }),
                        );
                        if let Some(effect) = side_effect {
                            match effect {
                                ToolSideEffect::ProbeDone { summary } => {
                                    let prev = self.phase;
                                    self.phase =
                                        advance_teach_phase(self.phase, &TeachEvent::ProbeDone);
                                    self.probe_summary = Some(summary.clone());
                                    let _ = store.update_session_phase_and_plan(
                                        &self.session_id,
                                        self.phase,
                                        None,
                                    );
                                    let _ = store.append_message(
                                        &Uuid::new_v4().to_string(),
                                        &self.session_id,
                                        "system",
                                        "probe_done",
                                        &json!({ "summary": summary }).to_string(),
                                        &summary,
                                    );
                                    self.transcript.push(EngineTranscriptEntry::Notice {
                                        tone: NoticeTone::Info,
                                        text: format!("Ölçme tamamlandı: {summary}"),
                                    });
                                    self.log_trace(
                                        "phase_change",
                                        json!({
                                            "from": prev.as_str(),
                                            "to": self.phase.as_str(),
                                            "trigger": "probe_done",
                                        }),
                                    );
                                    if prev != self.phase {
                                        actions.push(EngineAction::PhaseChanged {
                                            from: prev,
                                            to: self.phase,
                                        });
                                    }
                                    actions.push(EngineAction::ProbeHandoffReady { summary });
                                }
                                ToolSideEffect::PlanUpdated { tree } => {
                                    let json_s = serde_json::to_string(&tree).ok();
                                    let _ = store.update_session_phase_and_plan(
                                        &self.session_id,
                                        self.phase,
                                        json_s.as_deref(),
                                    );
                                    self.plan = Some(tree);
                                    actions.push(EngineAction::PlanUpdated);
                                }
                                ToolSideEffect::ProblemConcluded { payload } => {
                                    let (statement, mode, model_solution, targets) =
                                        match self.active_problem.take() {
                                            Some(ap) => (
                                                ap.prompt.statement,
                                                ap.prompt.mode,
                                                ap.prompt.model_solution,
                                                ap.prompt.targets,
                                            ),
                                            None => (
                                                "Problem".into(),
                                                ProblemMode::Recall,
                                                String::new(),
                                                Vec::new(),
                                            ),
                                        };
                                    let entry = EngineTranscriptEntry::ConcludedProblem {
                                        statement: statement.clone(),
                                        mode,
                                        model_solution: model_solution.clone(),
                                        targets,
                                        payload: payload.clone(),
                                    };
                                    let persisted = serde_json::to_string(&entry)
                                        .unwrap_or_else(|_| json!({ "verdict": payload.verdict }).to_string());
                                    let _ = store.append_message(
                                        &Uuid::new_v4().to_string(),
                                        &self.session_id,
                                        "assistant",
                                        "problem_concluded",
                                        &persisted,
                                        &format!("{statement} {}", payload.verdict),
                                    );
                                    self.transcript.push(entry);
                                }
                            }
                        }
                        self.backend
                            .send_host_tool_result(&id, &content, &details, is_error);
                        self.log_snapshot("tool_immediate");
                    }
                    ToolDispatchOutcome::AwaitLearner(PendingInteraction::Question(prompt)) => {
                        self.log_trace(
                            "tool_dispatch",
                            json!({
                                "call_id": id,
                                "name": name,
                                "args": arguments,
                                "outcome": "await_question",
                                "is_error": false,
                                "node_id": prompt.node_id,
                                "quiz_type": prompt.quiz_type,
                            }),
                        );
                        if let Some(ref nid) = prompt.node_id {
                            self.tagged_node_ids.push(nid.clone());
                            let prev = self.phase;
                            let next_phase = advance_teach_phase(
                                self.phase,
                                &TeachEvent::TaggedTeachQuestion {
                                    node_id: nid.clone(),
                                },
                            );
                            if next_phase != prev {
                                self.phase = next_phase;
                                let plan_s = self
                                    .plan
                                    .as_ref()
                                    .and_then(|p| serde_json::to_string(p).ok());
                                let _ = store.update_session_phase_and_plan(
                                    &self.session_id,
                                    self.phase,
                                    plan_s.as_deref(),
                                );
                                self.log_trace(
                                    "phase_change",
                                    json!({
                                        "from": prev.as_str(),
                                        "to": self.phase.as_str(),
                                        "trigger": "tagged_teach_question",
                                        "node_id": nid,
                                    }),
                                );
                                actions.push(EngineAction::PhaseChanged {
                                    from: prev,
                                    to: self.phase,
                                });
                            }
                        }
                        let _ = store.append_message(
                            &Uuid::new_v4().to_string(),
                            &self.session_id,
                            "assistant",
                            "question_posed",
                            &json!({
                                "tool": prompt.tool_name,
                                "node_id": prompt.node_id,
                                "quiz_type": prompt.quiz_type,
                                "question": prompt.question,
                            })
                            .to_string(),
                            &prompt.question,
                        );
                        self.finish_streaming(false);
                        self.pending = Some(PendingInteraction::Question(prompt));
                        self.log_snapshot("await_question");
                    }
                    ToolDispatchOutcome::AwaitLearner(PendingInteraction::Problem(prompt)) => {
                        self.log_trace(
                            "tool_dispatch",
                            json!({
                                "call_id": id,
                                "name": name,
                                "args": arguments,
                                "outcome": "await_problem",
                                "is_error": false,
                                "mode": prompt.mode,
                            }),
                        );
                        let _ = store.append_message(
                            &Uuid::new_v4().to_string(),
                            &self.session_id,
                            "assistant",
                            "problem_posed",
                            &serde_json::to_string(&prompt).unwrap_or_default(),
                            &prompt.statement,
                        );
                        self.active_problem = Some(ActiveProblemState {
                            prompt: prompt.clone(),
                            submitted_attempts: Vec::new(),
                        });
                        self.finish_streaming(false);
                        self.pending = Some(PendingInteraction::Problem(prompt));
                        self.log_snapshot("await_problem");
                    }
                }
            }
            OmpEvent::HostToolCancel { target_id } => {
                let matched = match &self.pending {
                    Some(PendingInteraction::Question(q)) => q.tool_call_id == target_id,
                    Some(PendingInteraction::Problem(p)) => p.tool_call_id == target_id,
                    None => false,
                };
                if matched {
                    let was_problem = matches!(self.pending, Some(PendingInteraction::Problem(_)));
                    self.pending = None;
                    if was_problem {
                        self.active_problem = None;
                        self.practice_gate.dismiss_problem();
                    }
                    self.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Warning,
                        text: "Bekleyen etkileşim iptal edildi.".into(),
                    });
                    self.log_snapshot("host_tool_cancel");
                }
            }
            OmpEvent::PromptResult { id, status, error } => {
                if !id.is_empty() && self.in_flight_prompt_id.as_deref() != Some(id.as_str()) {
                    // Stale prompt_result from an earlier turn that arrived after the next prompt started.
                    return actions;
                }
                self.in_flight_prompt_id = None;
                let interrupted = status == "aborted" || self.aborting;
                self.persist_streaming_assistant(store, interrupted);
                self.finish_streaming(interrupted);
                self.aborting = false;
                if status == "error" {
                    let msg = error.unwrap_or_else(|| "omp turn failed".into());
                    self.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Error,
                        text: msg,
                    });
                } else if status == "aborted" {
                    self.transcript.push(EngineTranscriptEntry::Notice {
                        tone: NoticeTone::Warning,
                        text: "Yanıt durduruldu.".into(),
                    });
                }
                self.log_snapshot("prompt_result");
            }
            OmpEvent::AgentEnd => {
                let interrupted = self.aborting;
                self.persist_streaming_assistant(store, interrupted);
                self.finish_streaming(interrupted);
                self.aborting = false;
                if self.kind == SessionKind::Teach {
                    actions.push(EngineAction::ExtractionEligible);
                }
                self.log_snapshot("agent_end");
            }
            OmpEvent::Ended(reason) => {
                self.persist_streaming_assistant(store, true);
                self.finish_streaming(true);
                self.pending = None;
                self.in_flight_prompt_id = None;
                self.aborting = false;
                self.transcript.push(EngineTranscriptEntry::Notice {
                    tone: NoticeTone::Error,
                    text: format!("omp sonlandı: {reason}"),
                });
                self.log_snapshot("omp_ended");
                actions.push(EngineAction::OmpEnded(reason));
            }
            OmpEvent::Other(_) => {}
        }
        actions
    }

    fn start_new_assistant_entry(&mut self) {
        self.next_local_msg_seq += 1;
        let id = format!("local_m_{}", self.next_local_msg_seq);
        self.transcript.push(EngineTranscriptEntry::Assistant {
            message_id: id,
            text: String::new(),
            streaming: true,
            interrupted: false,
            thoughts: Vec::new(),
            tools: Vec::new(),
        });
    }

    fn ensure_streaming_assistant(&mut self) -> &mut EngineTranscriptEntry {
        let needs_new = !matches!(
            self.transcript.last(),
            Some(EngineTranscriptEntry::Assistant {
                streaming: true,
                ..
            })
        );
        if needs_new {
            self.start_new_assistant_entry();
        }
        self.transcript.last_mut().expect("just pushed")
    }

    fn reconcile_assistant_message_end(&mut self, message_id: &str, final_text: &str) -> String {
        for entry in self.transcript.iter_mut().rev() {
            if let EngineTranscriptEntry::Assistant {
                message_id: mid,
                text,
                streaming,
                thoughts,
                ..
            } = entry
            {
                if *streaming || (!message_id.is_empty() && mid == message_id) {
                    if !message_id.is_empty() {
                        *mid = message_id.to_owned();
                    }
                    if !final_text.is_empty() {
                        *text = final_text.to_owned();
                    }
                    *streaming = false;
                    for t in thoughts {
                        t.streaming = false;
                    }
                    return text.clone();
                }
                break;
            }
        }
        if !final_text.trim().is_empty() {
            let mid = if message_id.is_empty() {
                Uuid::new_v4().to_string()
            } else {
                message_id.to_owned()
            };
            self.transcript.push(EngineTranscriptEntry::Assistant {
                message_id: mid,
                text: final_text.to_owned(),
                streaming: false,
                interrupted: false,
                thoughts: Vec::new(),
                tools: Vec::new(),
            });
            return final_text.to_owned();
        }
        String::new()
    }

    fn persist_streaming_assistant(&mut self, store: &Store, interrupted: bool) {
        for entry in self.transcript.iter_mut().rev() {
            if let EngineTranscriptEntry::Assistant {
                message_id,
                text,
                streaming,
                interrupted: entry_interrupted,
                ..
            } = entry
                && *streaming
            {
                if interrupted {
                    *entry_interrupted = true;
                }
                if !text.trim().is_empty()
                    && self.persisted_assistant_ids.insert(message_id.clone())
                {
                    let db_id = if message_id.starts_with("local_m_") {
                        Uuid::new_v4().to_string()
                    } else {
                        message_id.clone()
                    };
                    let _ = store.append_message(
                        &db_id,
                        &self.session_id,
                        "assistant",
                        "text",
                        &json!({ "text": text, "interrupted": interrupted }).to_string(),
                        text,
                    );
                }
                break;
            }
        }
    }

    fn finish_streaming(&mut self, interrupted: bool) {
        for entry in &mut self.transcript {
            if let EngineTranscriptEntry::Assistant {
                streaming,
                interrupted: entry_interrupted,
                thoughts,
                ..
            } = entry
            {
                if *streaming && interrupted {
                    *entry_interrupted = true;
                }
                *streaming = false;
                for t in thoughts {
                    t.streaming = false;
                }
            }
        }
        self.working = false;
    }

    fn apply_usage(&mut self, u: TokenUsage) {
        self.usage.input_tokens = self.usage.input_tokens.saturating_add(u.input_tokens);
        self.usage.output_tokens = self.usage.output_tokens.saturating_add(u.output_tokens);
        if let Some(cost) = u.cost_total {
            self.usage.cost_total += cost;
        }
    }

    fn apply_get_state_data(&mut self, data: &Value) {
        if let Some(model) = data
            .pointer("/model/name")
            .or_else(|| data.pointer("/model/id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.usage.model = Some(model.to_owned());
        }
        if let Some(thinking) = data
            .get("thinkingLevel")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.usage.thinking = Some(thinking.to_owned());
        }
        if let Some(sid) = data
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.omp_session_id = Some(sid.to_owned());
        }
        if let Some(cu) = data.get("contextUsage") {
            self.usage.context_tokens = cu.get("tokens").and_then(Value::as_u64);
            self.usage.context_window = cu.get("contextWindow").and_then(Value::as_u64);
            self.usage.context_percent = cu.get("percent").and_then(Value::as_f64);
        }
    }

    fn log_trace(&self, kind: &str, payload: Value) {
        if let Some(ref tr) = self.trace {
            tr.log(Some(self.phase), self.turn_id, kind, payload);
        }
    }

    fn log_snapshot(&self, trigger: &str) {
        if let Some(ref tr) = self.trace {
            let pending_kind = match &self.pending {
                Some(PendingInteraction::Question(q)) => Some(q.tool_name.as_str()),
                Some(PendingInteraction::Problem(_)) => Some("problem"),
                None => None,
            };
            tr.log(
                Some(self.phase),
                self.turn_id,
                "ui_snapshot",
                json!({
                    "trigger": trigger,
                    "phase": self.phase.as_str(),
                    "working": self.working,
                    "pending": pending_kind,
                    "plan_nodes": self.plan.as_ref().map(|p| p.nodes.len()).unwrap_or(0),
                    "tagged_node_ids": self.tagged_node_ids,
                    "transcript_len": self.transcript.len(),
                    "practice_active": self.practice_gate.is_active(),
                    "model": self.usage.model,
                    "thinking": self.usage.thinking,
                }),
            );
        }
    }
}

/// Checks whether a per-session `omp` directory already has a saved session file
/// so `--continue` can safely resume it.
pub fn has_existing_omp_session(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("jsonl"))
}

/// Parameters for spawning an `OmpRpc` child bound to an Oku session.
#[derive(Debug, Clone)]
pub struct SessionSpawnSpec {
    pub session_id: String,
    pub system_prompt: String,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub continue_if_present: bool,
}

/// Spawns a traced `OmpRpc` configured for the given `SessionEngine` with per-session
/// `omp-sessions/<session_id>/` isolation.
pub fn spawn_omp_for_session(
    cfg: &Config,
    spec: &SessionSpawnSpec,
    trace: Option<Arc<TraceLogger>>,
    wake: impl Fn() + Send + 'static,
) -> io::Result<OmpRpc> {
    let omp_bin = cfg
        .omp_bin
        .clone()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "omp binary not found"))?;
    let session_dir = cfg.session_omp_dir(&spec.session_id);
    let continue_session = spec.continue_if_present && has_existing_omp_session(&session_dir);
    OmpRpc::spawn_traced(
        &OmpLaunchOptions {
            omp_bin,
            cwd: std::env::current_dir().ok(),
            system_prompt: spec.system_prompt.clone(),
            session_dir: Some(session_dir),
            model: spec.model.clone(),
            thinking: spec.thinking.clone(),
            smol: false,
            continue_session,
            no_session: false,
        },
        wake,
        trace,
    )
}
