use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::domain::phase::PracticeGate;
use crate::domain::plan::{PlanTree, parse_mermaid_plan};
use crate::domain::question::{
    ConcludePayload, MissClass, PracticeOutcome, ProblemMode, ProblemPrompt, QuestionOption,
    QuestionPrompt, QuizType,
};
use crate::store::{Mechanics, Phase, Store};

#[derive(Debug, Clone)]
pub enum PendingInteraction {
    Question(QuestionPrompt),
    Problem(ProblemPrompt),
}

#[derive(Debug, Clone)]
pub enum ToolSideEffect {
    ProbeDone { summary: String },
    PlanUpdated { tree: PlanTree },
    ProblemConcluded { payload: ConcludePayload },
}

#[derive(Debug, Clone)]
pub enum ToolDispatchOutcome {
    Immediate {
        content: String,
        details: Value,
        is_error: bool,
        side_effect: Option<ToolSideEffect>,
    },
    AwaitLearner(PendingInteraction),
}

impl ToolDispatchOutcome {
    fn ok(content: impl Into<String>, details: Value, side_effect: Option<ToolSideEffect>) -> Self {
        Self::Immediate {
            content: content.into(),
            details,
            is_error: false,
            side_effect,
        }
    }

    fn err(message: impl Into<String>) -> Self {
        let msg = message.into();
        Self::Immediate {
            content: msg.clone(),
            details: json!({ "ok": false, "error": msg }),
            is_error: true,
            side_effect: None,
        }
    }
}

/// Returns `set_host_tools`-compatible definitions for the active phase and mechanics.
pub fn host_tool_definitions(phase: Phase, mechanics: Mechanics, graph_tools: bool) -> Vec<Value> {
    let mut tools = Vec::new();
    match phase {
        Phase::Probe => {
            tools.push(match mechanics {
                Mechanics::Mc => probe_tool_def(),
                Mechanics::Explain => recall_tool_def(),
            });
            tools.push(ask_user_question_def());
            tools.push(probe_done_def());
            if graph_tools {
                tools.push(list_sessions_def());
                tools.push(list_propositions_def());
            }
            tools.push(query_sessions_def());
            tools.push(grep_sessions_def());
        }
        Phase::Plan | Phase::Teach => {
            tools.push(plan_init_def());
            tools.push(match mechanics {
                Mechanics::Mc => quiz_tool_def(),
                Mechanics::Explain => explain_tool_def(),
            });
            tools.push(ask_user_question_def());
            tools.push(query_sessions_def());
            tools.push(grep_sessions_def());
        }
        Phase::Practice => {
            tools.push(problem_def());
            tools.push(conclude_def());
            if graph_tools {
                tools.push(list_sessions_def());
                tools.push(list_propositions_def());
            }
            tools.push(query_sessions_def());
            tools.push(grep_sessions_def());
        }
    }
    tools
}

pub struct ToolContext<'a> {
    pub store: &'a Store,
    pub phase: Phase,
    pub current_plan: Option<&'a PlanTree>,
    pub practice_gate: &'a mut PracticeGate,
    pub has_unresolved_question: bool,
}

pub fn dispatch_host_tool(
    ctx: &mut ToolContext<'_>,
    call_id: &str,
    name: &str,
    args: &Value,
) -> ToolDispatchOutcome {
    let store = ctx.store;
    let phase = ctx.phase;
    let current_plan = ctx.current_plan;
    let practice_gate = &mut *ctx.practice_gate;
    let has_unresolved_question = ctx.has_unresolved_question;
    match name {
        "probe" => parse_mc_question(call_id, name, args, None, false),
        "quiz" => parse_mc_question(call_id, name, args, current_plan, true),
        "recall" => parse_open_question(call_id, name, args, None, false),
        "explain" => parse_open_question(call_id, name, args, current_plan, true),
        "ask_user_question" => parse_ask_user_question(call_id, args),
        "probe_done" => {
            if phase != Phase::Probe {
                return ToolDispatchOutcome::err("`probe_done` is only valid during probe phase");
            }
            if has_unresolved_question {
                return ToolDispatchOutcome::err(
                    "cannot finish probing while a question is still awaiting the learner",
                );
            }
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            ToolDispatchOutcome::ok(
                "Probe completed. Transitioning to planning.",
                json!({ "ok": true, "summary": summary }),
                Some(ToolSideEffect::ProbeDone { summary }),
            )
        }
        "plan_init" => {
            let Some(mermaid) = args.get("mermaid").and_then(Value::as_str) else {
                return ToolDispatchOutcome::err("missing required string field `mermaid`");
            };
            match parse_mermaid_plan(mermaid) {
                Ok(tree) => {
                    let node_ids: Vec<&str> = tree.nodes.iter().map(|n| n.id.as_str()).collect();
                    ToolDispatchOutcome::ok(
                        format!("Plan initialized with {} nodes.", tree.nodes.len()),
                        json!({ "ok": true, "nodeIds": node_ids, "tree": tree }),
                        Some(ToolSideEffect::PlanUpdated { tree }),
                    )
                }
                Err(errs) => {
                    let joined = errs
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ");
                    ToolDispatchOutcome::err(format!("invalid Mermaid plan: {joined}"))
                }
            }
        }
        "problem" => {
            if let Err(msg) = practice_gate.start_problem() {
                return ToolDispatchOutcome::err(msg);
            }
            let statement = args
                .get("statement")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let model_solution = args
                .get("modelSolution")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let mode = match args.get("mode").and_then(Value::as_str) {
                Some("recall") => ProblemMode::Recall,
                Some("discrimination") => ProblemMode::Discrimination,
                Some("composition") => ProblemMode::Composition,
                _ => {
                    practice_gate.dismiss_problem();
                    return ToolDispatchOutcome::err(
                        "invalid `mode`: expected `recall`, `discrimination`, or `composition`",
                    );
                }
            };
            if statement.is_empty() || model_solution.is_empty() {
                practice_gate.dismiss_problem();
                return ToolDispatchOutcome::err(
                    "`statement` and `modelSolution` must be non-empty strings",
                );
            }
            let targets = args
                .get("target")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            ToolDispatchOutcome::AwaitLearner(PendingInteraction::Problem(ProblemPrompt {
                tool_call_id: call_id.to_owned(),
                statement: statement.to_owned(),
                mode,
                model_solution: model_solution.to_owned(),
                targets,
            }))
        }
        "conclude" => {
            if let Err(msg) = practice_gate.conclude_problem() {
                return ToolDispatchOutcome::err(msg);
            }
            let outcome = match args.get("outcome").and_then(Value::as_str) {
                Some("solved") => PracticeOutcome::Solved,
                Some("solvedWithHints") => PracticeOutcome::SolvedWithHints,
                Some("movedOn") => PracticeOutcome::MovedOn,
                Some("surrendered") => PracticeOutcome::Surrendered,
                _ => {
                    return ToolDispatchOutcome::err(
                        "invalid `outcome`: expected solved|solvedWithHints|movedOn|surrendered",
                    );
                }
            };
            let verdict = args
                .get("verdict")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let miss_class = match args.get("missClass").and_then(Value::as_str) {
                Some("cue") => Some(MissClass::Cue),
                Some("discrimination") => Some(MissClass::Discrimination),
                Some("execution") => Some(MissClass::Execution),
                Some("careless") => Some(MissClass::Careless),
                Some("structural") => Some(MissClass::Structural),
                _ => None,
            };
            let retest = args.get("retest").and_then(Value::as_bool).unwrap_or(false);
            let payload = ConcludePayload {
                outcome,
                verdict,
                miss_class,
                retest,
            };
            ToolDispatchOutcome::ok(
                "Practice problem concluded.",
                json!({ "ok": true, "conclude": payload }),
                Some(ToolSideEffect::ProblemConcluded { payload }),
            )
        }
        "list_sessions" => match store.list_birth_sources() {
            Ok(sources) => {
                let text = if sources.is_empty() {
                    "No prior sessions or imported sources in the Knowledge Graph.".into()
                } else {
                    sources
                        .iter()
                        .map(|s| {
                            format!(
                                "- {} ({}, {} propositions, {})",
                                s.label, s.source_id, s.proposition_count, s.created_at
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                ToolDispatchOutcome::ok(text, json!({ "sources": sources }), None)
            }
            Err(e) => ToolDispatchOutcome::err(e.to_string()),
        },
        "list_propositions" => {
            let Some(session) = args.get("session").and_then(Value::as_str) else {
                return ToolDispatchOutcome::err("missing required string field `session`");
            };
            match store.list_propositions_by_birth_source(session) {
                Ok(props) => {
                    let text = if props.is_empty() {
                        format!("No propositions found for source `{session}`.")
                    } else {
                        props
                            .iter()
                            .map(|p| format!("- {}", p.name))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    let names: Vec<&str> = props.iter().map(|p| p.name.as_str()).collect();
                    ToolDispatchOutcome::ok(text, json!({ "names": names }), None)
                }
                Err(e) => ToolDispatchOutcome::err(e.to_string()),
            }
        }
        "query_sessions" | "grep_sessions" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return ToolDispatchOutcome::err("missing non-empty `query` string");
            }
            match store.search_messages_fts(query, 10) {
                Ok(hits) => {
                    let text = if hits.is_empty() {
                        format!("No session matches for `{query}`.")
                    } else {
                        hits.iter()
                            .map(|(sid, mid, snip)| format!("- [{sid}/{mid}] {snip}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    ToolDispatchOutcome::ok(text, json!({ "count": hits.len() }), None)
                }
                Err(e) => ToolDispatchOutcome::err(e.to_string()),
            }
        }
        other => ToolDispatchOutcome::err(format!("unknown host tool `{other}`")),
    }
}

fn parse_mc_question(
    call_id: &str,
    tool_name: &str,
    args: &Value,
    current_plan: Option<&PlanTree>,
    require_teach_fields: bool,
) -> ToolDispatchOutcome {
    let (quiz_type, node_id) = if require_teach_fields {
        let qt = match args.get("type").and_then(Value::as_str) {
            Some("predict") => QuizType::Predict,
            Some("check") => QuizType::Check,
            _ => {
                return ToolDispatchOutcome::err("`type` must be `predict` or `check`");
            }
        };
        let Some(nid) = args.get("nodeId").and_then(Value::as_str).map(str::trim) else {
            return ToolDispatchOutcome::err("missing required string field `nodeId`");
        };
        if let Some(plan) = current_plan {
            if !plan.has_node(nid) {
                return ToolDispatchOutcome::err(format!(
                    "unknown `nodeId` `{nid}` (not in current plan)"
                ));
            }
        } else {
            return ToolDispatchOutcome::err("cannot call `quiz` before `plan_init`");
        }
        (Some(qt), Some(nid.to_owned()))
    } else {
        (None, None)
    };

    let question = args
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let explanation = args
        .get("explanation")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if question.is_empty() || explanation.is_empty() {
        return ToolDispatchOutcome::err("`question` and `explanation` must be non-empty");
    }

    let Some(raw_opts) = args.get("options").and_then(Value::as_array) else {
        return ToolDispatchOutcome::err("missing required array field `options`");
    };
    if raw_opts.len() < 2 {
        return ToolDispatchOutcome::err("`options` must contain at least 2 items");
    }
    let mut options = Vec::with_capacity(raw_opts.len());
    let mut keys = BTreeSet::new();
    for item in raw_opts {
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(label);
        if label.is_empty() || !keys.insert(value.to_owned()) {
            return ToolDispatchOutcome::err("option labels/values must be non-empty and unique");
        }
        options.push(QuestionOption {
            label: label.to_owned(),
            value: value.to_owned(),
            description: None,
        });
    }

    let multi_select = args
        .get("multiSelect")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let correct_answers: Vec<String> = match args.get("correctAnswer") {
        Some(Value::String(s)) => vec![s.trim().to_owned()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_owned())
            .collect(),
        _ => return ToolDispatchOutcome::err("missing required field `correctAnswer`"),
    };
    if correct_answers.is_empty() || correct_answers.iter().any(|c| !keys.contains(c)) {
        return ToolDispatchOutcome::err("every `correctAnswer` must match an option value/label");
    }
    if correct_answers.len() > 1 && !multi_select {
        return ToolDispatchOutcome::err("multiple correct answers require `multiSelect: true`");
    }

    ToolDispatchOutcome::AwaitLearner(PendingInteraction::Question(QuestionPrompt {
        tool_call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        question: question.to_owned(),
        details: args
            .get("details")
            .and_then(Value::as_str)
            .map(str::to_owned),
        quiz_type,
        node_id,
        options,
        multi_select,
        correct_answers,
        explanation: Some(explanation.to_owned()),
    }))
}

fn parse_open_question(
    call_id: &str,
    tool_name: &str,
    args: &Value,
    current_plan: Option<&PlanTree>,
    require_teach_fields: bool,
) -> ToolDispatchOutcome {
    let (quiz_type, node_id) = if require_teach_fields {
        let qt = match args.get("type").and_then(Value::as_str) {
            Some("predict") => QuizType::Predict,
            Some("check") => QuizType::Check,
            _ => return ToolDispatchOutcome::err("`type` must be `predict` or `check`"),
        };
        let Some(nid) = args.get("nodeId").and_then(Value::as_str).map(str::trim) else {
            return ToolDispatchOutcome::err("missing required string field `nodeId`");
        };
        if let Some(plan) = current_plan {
            if !plan.has_node(nid) {
                return ToolDispatchOutcome::err(format!(
                    "unknown `nodeId` `{nid}` (not in current plan)"
                ));
            }
        } else {
            return ToolDispatchOutcome::err("cannot call `explain` before `plan_init`");
        }
        (Some(qt), Some(nid.to_owned()))
    } else {
        (None, None)
    };

    let question = args
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let correct = args
        .get("correctAnswer")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if question.is_empty() || correct.is_empty() {
        return ToolDispatchOutcome::err("`question` and `correctAnswer` must be non-empty");
    }

    ToolDispatchOutcome::AwaitLearner(PendingInteraction::Question(QuestionPrompt {
        tool_call_id: call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        question: question.to_owned(),
        details: args
            .get("details")
            .and_then(Value::as_str)
            .map(str::to_owned),
        quiz_type,
        node_id,
        options: Vec::new(),
        multi_select: false,
        correct_answers: vec![correct.to_owned()],
        explanation: None,
    }))
}

fn parse_ask_user_question(call_id: &str, args: &Value) -> ToolDispatchOutcome {
    let question = args
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if question.is_empty() {
        return ToolDispatchOutcome::err("`question` must be non-empty");
    }
    let options = args
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let label = item.get("label").and_then(Value::as_str)?.trim();
                    if label.is_empty() {
                        return None;
                    }
                    let value = item
                        .get("value")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(label);
                    Some(QuestionOption {
                        label: label.to_owned(),
                        value: value.to_owned(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    ToolDispatchOutcome::AwaitLearner(PendingInteraction::Question(QuestionPrompt {
        tool_call_id: call_id.to_owned(),
        tool_name: "ask_user_question".into(),
        question: question.to_owned(),
        details: args
            .get("details")
            .and_then(Value::as_str)
            .map(str::to_owned),
        quiz_type: None,
        node_id: None,
        options,
        multi_select: args
            .get("multiSelect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        correct_answers: Vec::new(),
        explanation: None,
    }))
}

fn probe_tool_def() -> Value {
    json!({
        "name": "probe",
        "description": "Ask a graded diagnostic multiple-choice question during probing.",
        "parameters": {
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "details": { "type": "string" },
                "options": {
                    "type": "array",
                    "minItems": 2,
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "value": { "type": "string" }
                        },
                        "required": ["label"]
                    }
                },
                "multiSelect": { "type": "boolean" },
                "correctAnswer": { "oneOf": [{ "type": "string" }, { "type": "array", "items": { "type": "string" } }] },
                "explanation": { "type": "string" }
            },
            "required": ["question", "options", "correctAnswer", "explanation"]
        }
    })
}

fn quiz_tool_def() -> Value {
    json!({
        "name": "quiz",
        "description": "Ask a graded multiple-choice predict/check question tied to a plan node.",
        "parameters": {
            "type": "object",
            "properties": {
                "type": { "type": "string", "enum": ["predict", "check"] },
                "nodeId": { "type": "string" },
                "question": { "type": "string" },
                "details": { "type": "string" },
                "options": {
                    "type": "array",
                    "minItems": 2,
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "value": { "type": "string" }
                        },
                        "required": ["label"]
                    }
                },
                "multiSelect": { "type": "boolean" },
                "correctAnswer": { "oneOf": [{ "type": "string" }, { "type": "array", "items": { "type": "string" } }] },
                "explanation": { "type": "string" }
            },
            "required": ["type", "nodeId", "question", "options", "correctAnswer", "explanation"]
        }
    })
}

fn recall_tool_def() -> Value {
    json!({
        "name": "recall",
        "description": "Ask a graded free-recall diagnostic question during probing.",
        "parameters": {
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "details": { "type": "string" },
                "correctAnswer": { "type": "string" }
            },
            "required": ["question", "correctAnswer"]
        }
    })
}

fn explain_tool_def() -> Value {
    json!({
        "name": "explain",
        "description": "Ask a graded free-recall predict/check question tied to a plan node.",
        "parameters": {
            "type": "object",
            "properties": {
                "type": { "type": "string", "enum": ["predict", "check"] },
                "nodeId": { "type": "string" },
                "question": { "type": "string" },
                "details": { "type": "string" },
                "correctAnswer": { "type": "string" }
            },
            "required": ["type", "nodeId", "question", "correctAnswer"]
        }
    })
}

fn ask_user_question_def() -> Value {
    json!({
        "name": "ask_user_question",
        "description": "Ask an ungraded clarification question.",
        "parameters": {
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "details": { "type": "string" },
                "options": {
                    "type": "array",
                    "minItems": 2,
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "value": { "type": "string" },
                            "description": { "type": "string" }
                        },
                        "required": ["label"]
                    }
                },
                "multiSelect": { "type": "boolean" }
            },
            "required": ["question"]
        }
    })
}

fn probe_done_def() -> Value {
    json!({
        "name": "probe_done",
        "description": "Finish diagnostic probing and transition to planning.",
        "parameters": {
            "type": "object",
            "properties": {
                "summary": { "type": "string" }
            },
            "required": ["summary"]
        }
    })
}

fn plan_init_def() -> Value {
    json!({
        "name": "plan_init",
        "description": "Initialize or replace the lesson plan DAG using strict Mermaid graph TD syntax.",
        "parameters": {
            "type": "object",
            "properties": {
                "mermaid": { "type": "string" }
            },
            "required": ["mermaid"]
        }
    })
}

fn problem_def() -> Value {
    json!({
        "name": "problem",
        "description": "Pose a single practice problem with a hidden committed solution.",
        "parameters": {
            "type": "object",
            "properties": {
                "statement": { "type": "string" },
                "mode": { "type": "string", "enum": ["recall", "discrimination", "composition"] },
                "modelSolution": { "type": "string" },
                "target": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["statement", "mode", "modelSolution"]
        }
    })
}

fn conclude_def() -> Value {
    json!({
        "name": "conclude",
        "description": "Conclude the active practice problem and reveal the committed solution.",
        "parameters": {
            "type": "object",
            "properties": {
                "outcome": { "type": "string", "enum": ["solved", "solvedWithHints", "movedOn", "surrendered"] },
                "verdict": { "type": "string" },
                "missClass": { "type": ["string", "null"], "enum": ["cue", "discrimination", "execution", "careless", "structural", null] },
                "retest": { "type": "boolean" }
            },
            "required": ["outcome", "verdict", "retest"]
        }
    })
}

fn list_sessions_def() -> Value {
    json!({
        "name": "list_sessions",
        "description": "List birth sessions and imported sources in the Knowledge Graph.",
        "parameters": { "type": "object", "properties": {} }
    })
}

fn list_propositions_def() -> Value {
    json!({
        "name": "list_propositions",
        "description": "List proposition names born in a given source ID.",
        "parameters": {
            "type": "object",
            "properties": { "session": { "type": "string" } },
            "required": ["session"]
        }
    })
}

fn query_sessions_def() -> Value {
    json!({
        "name": "query_sessions",
        "description": "Full-text search across saved teaching and practice sessions.",
        "parameters": {
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        }
    })
}

fn grep_sessions_def() -> Value {
    json!({
        "name": "grep_sessions",
        "description": "Search saved session excerpts for a keyword or phrase.",
        "parameters": {
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        }
    })
}
