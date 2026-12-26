use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::domain::phase::PracticeGate;
use crate::domain::plan::{PlanTree, parse_mermaid_plan_next};
use crate::domain::question::{
    ConcludePayload, MissClass, PracticeOutcome, ProbeAssessment, ProbeStrand, ProblemMode,
    ProblemPrompt, QuestionOption, QuestionPrompt, QuizType,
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
/// Every definition includes `"label"` and `"loadMode": "essential"` (matching Tern's
/// production `omp --mode rpc` contract) and preserves authoring property order.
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

/// Strips stray outer quotes, backticks, or whitespace from weak-model enum/identifier wobbles
/// (e.g. `"\"predict\""` -> `"predict"`, ``"`tcp_hol`"`` -> `"tcp_hol"`).
pub fn strip_model_value_debris(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let next = if s.len() >= 2
            && ((s.starts_with('"') && s.ends_with('"'))
                || (s.starts_with('\'') && s.ends_with('\''))
                || (s.starts_with('`') && s.ends_with('`')))
        {
            s[1..s.len() - 1].trim()
        } else {
            s
        };
        if next == s {
            break;
        }
        s = next;
    }
    s.to_owned()
}

/// Parses a value as a JSON array even when weak models emit it as a JSON-encoded string.
fn parse_array_or_stringified(val: &Value) -> Option<Vec<Value>> {
    match val {
        Value::Array(arr) => Some(arr.clone()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                serde_json::from_str::<Vec<Value>>(trimmed).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parses an object even when weak models serialize it as a JSON-encoded string.
fn parse_object_or_stringified(val: &Value) -> Option<Value> {
    match val {
        Value::Object(_) => Some(val.clone()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') && trimmed.ends_with('}') {
                serde_json::from_str::<Value>(trimmed)
                    .ok()
                    .filter(Value::is_object)
            } else {
                None
            }
        }
        _ => None,
    }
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
        "probe" => {
            if phase != Phase::Probe {
                return ToolDispatchOutcome::err("`probe` is only valid during probe phase");
            }
            parse_mc_question(call_id, name, args, None, false)
        }
        "quiz" => {
            if !matches!(phase, Phase::Plan | Phase::Teach) {
                return ToolDispatchOutcome::err("`quiz` is only valid during plan/teach phase");
            }
            parse_mc_question(call_id, name, args, current_plan, true)
        }
        "recall" => {
            if phase != Phase::Probe {
                return ToolDispatchOutcome::err("`recall` is only valid during probe phase");
            }
            parse_open_question(call_id, name, args, None, false)
        }
        "explain" => {
            if !matches!(phase, Phase::Plan | Phase::Teach) {
                return ToolDispatchOutcome::err("`explain` is only valid during plan/teach phase");
            }
            parse_open_question(call_id, name, args, current_plan, true)
        }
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
            let (summary, assessment) = parse_probe_done_args(args);
            if summary.is_empty() {
                return ToolDispatchOutcome::err(
                    "`probe_done` requires a non-empty `assessment` (with strands) or `summary`",
                );
            }
            ToolDispatchOutcome::ok(
                "Assessment recorded — transitioning to planning. End your turn here.",
                json!({ "ok": true, "summary": summary, "assessment": assessment }),
                Some(ToolSideEffect::ProbeDone { summary }),
            )
        }
        "plan_init" => {
            if !matches!(phase, Phase::Plan | Phase::Teach) {
                return ToolDispatchOutcome::err(
                    "`plan_init` is only valid during plan/teach phase (call `probe_done` first)",
                );
            }
            let Some(mermaid) = args.get("mermaid").and_then(Value::as_str) else {
                return ToolDispatchOutcome::err("missing required string field `mermaid`");
            };
            match parse_mermaid_plan_next(mermaid, current_plan) {
                Ok(tree) => {
                    let node_ids: Vec<&str> = tree.nodes.iter().map(|n| n.id.as_str()).collect();
                    ToolDispatchOutcome::ok(
                        format!(
                            "Plan initialized (v{}) with {} nodes.",
                            tree.version,
                            tree.nodes.len()
                        ),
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
            if phase != Phase::Practice {
                return ToolDispatchOutcome::err("`problem` is only valid during practice phase");
            }
            if practice_gate.is_active() {
                return ToolDispatchOutcome::err(
                    "a practice problem is already active; conclude it before posing another",
                );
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
            let mode_raw = args
                .get("mode")
                .and_then(Value::as_str)
                .map(strip_model_value_debris);
            let mode = match mode_raw.as_deref() {
                Some("recall") => ProblemMode::Recall,
                Some("discrimination") => ProblemMode::Discrimination,
                Some("composition") => ProblemMode::Composition,
                _ => {
                    return ToolDispatchOutcome::err(
                        "invalid `mode`: expected `recall`, `discrimination`, or `composition`",
                    );
                }
            };
            if statement.is_empty() || model_solution.is_empty() {
                return ToolDispatchOutcome::err(
                    "`statement` and `modelSolution` must be non-empty strings",
                );
            }
            let raw_targets: Vec<String> = args
                .get("target")
                .and_then(parse_array_or_stringified)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(strip_model_value_debris)
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();

            let targets = if raw_targets.is_empty() {
                Vec::new()
            } else {
                match resolve_practice_targets(store, &raw_targets) {
                    Ok(resolved) => resolved,
                    Err(msg) => return ToolDispatchOutcome::err(msg),
                }
            };

            if let Err(msg) = practice_gate.start_problem() {
                return ToolDispatchOutcome::err(msg);
            }
            ToolDispatchOutcome::AwaitLearner(PendingInteraction::Problem(ProblemPrompt {
                tool_call_id: call_id.to_owned(),
                statement: statement.to_owned(),
                mode,
                model_solution: model_solution.to_owned(),
                targets,
            }))
        }
        "conclude" => {
            if phase != Phase::Practice {
                return ToolDispatchOutcome::err("`conclude` is only valid during practice phase");
            }
            if !practice_gate.is_active() {
                return ToolDispatchOutcome::err("no active practice problem to conclude");
            }
            let outcome_raw = args
                .get("outcome")
                .and_then(Value::as_str)
                .map(strip_model_value_debris);
            let outcome = match outcome_raw.as_deref() {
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
            if verdict.is_empty() {
                return ToolDispatchOutcome::err("`verdict` must be a non-empty string");
            }
            let rung = match args.get("rung") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let cleaned = strip_model_value_debris(s);
                    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("null") {
                        None
                    } else if matches!(
                        cleaned.as_str(),
                        "R0" | "R1" | "R2" | "R3" | "R4" | "R5"
                    ) {
                        Some(cleaned)
                    } else {
                        return ToolDispatchOutcome::err(
                            "invalid `rung`: expected R0|R1|R2|R3|R4|R5 or null",
                        );
                    }
                }
                _ => {
                    return ToolDispatchOutcome::err(
                        "invalid `rung`: expected R0|R1|R2|R3|R4|R5 or null",
                    );
                }
            };
            let miss_class = match args.get("missClass") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => {
                    let cleaned = strip_model_value_debris(s);
                    match cleaned.as_str() {
                        "" | "null" => None,
                        "cue" => Some(MissClass::Cue),
                        "discrimination" => Some(MissClass::Discrimination),
                        "execution" => Some(MissClass::Execution),
                        "careless" => Some(MissClass::Careless),
                        "structural" => Some(MissClass::Structural),
                        _ => {
                            return ToolDispatchOutcome::err(
                                "invalid `missClass`: expected cue|discrimination|execution|careless|structural or null",
                            );
                        }
                    }
                }
                _ => {
                    return ToolDispatchOutcome::err(
                        "invalid `missClass`: expected cue|discrimination|execution|careless|structural or null",
                    );
                }
            };
            let retest = match args.get("retest") {
                Some(Value::Bool(b)) => *b,
                Some(Value::String(s)) => strip_model_value_debris(s) == "true",
                _ => false,
            };

            // Only mutate PracticeGate AFTER every argument passes validation.
            if let Err(msg) = practice_gate.conclude_problem() {
                return ToolDispatchOutcome::err(msg);
            }
            let payload = ConcludePayload {
                outcome,
                verdict,
                rung,
                miss_class,
                retest,
            };
            ToolDispatchOutcome::ok(
                "Practice problem concluded and committed solution revealed. End your turn and wait for the learner's go-ahead before posing the next problem.",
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
            let session = strip_model_value_debris(session);
            match store.list_propositions_by_birth_source(&session) {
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
        "query_sessions" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return ToolDispatchOutcome::err("missing non-empty `query` string");
            }
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, 30))
                .unwrap_or(10);
            match store.search_messages_fts(query, limit) {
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
        "grep_sessions" => {
            let query = args
                .get("query")
                .or_else(|| args.get("pattern"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return ToolDispatchOutcome::err("missing non-empty `query` string");
            }
            let session_filter = args
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, 50))
                .unwrap_or(15);
            match grep_stored_sessions(store, query, session_filter, limit) {
                Ok(hits) => {
                    let text = if hits.is_empty() {
                        format!("No literal substring matches for `{query}`.")
                    } else {
                        hits.iter()
                            .map(|(sid, mid, excerpt)| format!("- [{sid}/{mid}] {excerpt}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    ToolDispatchOutcome::ok(text, json!({ "count": hits.len() }), None)
                }
                Err(e) => ToolDispatchOutcome::err(e),
            }
        }
        other => ToolDispatchOutcome::err(format!("unknown host tool `{other}`")),
    }
}

fn parse_probe_done_args(args: &Value) -> (String, Option<ProbeAssessment>) {
    if let Some(raw_assessment) = args.get("assessment").and_then(parse_object_or_stringified) {
        let strands: Vec<ProbeStrand> = raw_assessment
            .get("strands")
            .and_then(parse_array_or_stringified)
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|item| {
                        let strand = item.get("strand")?.as_str()?.trim();
                        let assessment = item.get("assessment")?.as_str()?.trim();
                        if strand.is_empty() || assessment.is_empty() {
                            return None;
                        }
                        Some(ProbeStrand {
                            strand: strand.to_owned(),
                            assessment: assessment.to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let summary = raw_assessment
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let parsed = ProbeAssessment { strands, summary };
        let rendered = parsed.to_summary_text();
        if !rendered.is_empty() {
            return (rendered, Some(parsed));
        }
    }
    let summary = args
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    (summary, None)
}

fn resolve_practice_targets(store: &Store, raw_targets: &[String]) -> Result<Vec<String>, String> {
    let props = store.list_propositions().map_err(|e| e.to_string())?;
    if props.is_empty() {
        return Err(
            "target propositions cannot be verified because the Knowledge Graph has no propositions yet; omit `target` for off-graph material".into(),
        );
    }
    let mut resolved = Vec::with_capacity(raw_targets.len());
    let mut unknown = Vec::new();
    for t in raw_targets {
        if let Some(hit) = props
            .iter()
            .find(|p| p.id == *t || p.name.eq_ignore_ascii_case(t))
        {
            if !resolved.contains(&hit.id) {
                resolved.push(hit.id.clone());
            }
        } else {
            unknown.push(t.clone());
        }
    }
    if !unknown.is_empty() {
        return Err(format!(
            "unknown `target` proposition(s): {:?} — pass known proposition IDs/names from `list_propositions`, or omit `target`",
            unknown
        ));
    }
    Ok(resolved)
}

fn grep_stored_sessions(
    store: &Store,
    needle: &str,
    session_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<(String, String, String)>, String> {
    let needle_lower = needle.to_lowercase();
    let sessions = store.list_sessions().map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    for s in sessions {
        if let Some(filter) = session_filter
            && s.id != filter
        {
            continue;
        }
        let msgs = store.list_messages(&s.id).map_err(|e| e.to_string())?;
        for m in msgs {
            let text = extract_searchable_message_text(&m.payload_json);
            if text.is_empty() {
                continue;
            }
            if text.to_lowercase().contains(&needle_lower) {
                let excerpt = excerpt_around(&text, &needle_lower, 160);
                hits.push((s.id.clone(), m.id, excerpt));
                if hits.len() >= limit {
                    return Ok(hits);
                }
            }
        }
    }
    Ok(hits)
}

fn extract_searchable_message_text(payload_json: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(payload_json) else {
        return payload_json.to_owned();
    };
    for key in ["text", "question", "statement", "verdict", "answer"] {
        if let Some(s) = val.get(key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return s.to_owned();
        }
    }
    payload_json.to_owned()
}

fn excerpt_around(text: &str, needle_lower: &str, max_chars: usize) -> String {
    let lower = text.to_lowercase();
    let match_char_idx = lower
        .find(needle_lower)
        .map(|byte_pos| lower[..byte_pos].chars().count())
        .unwrap_or(0);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.replace('\n', " ");
    }
    let half = max_chars / 2;
    let start = match_char_idx.saturating_sub(half);
    let end = (start + max_chars).min(chars.len());
    let slice: String = chars[start..end].iter().collect();
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if end < chars.len() { "…" } else { "" };
    format!("{prefix}{}{suffix}", slice.replace('\n', " "))
}

fn parse_mc_question(
    call_id: &str,
    tool_name: &str,
    args: &Value,
    current_plan: Option<&PlanTree>,
    require_teach_fields: bool,
) -> ToolDispatchOutcome {
    let (quiz_type, node_id) = if require_teach_fields {
        let type_clean = args
            .get("type")
            .and_then(Value::as_str)
            .map(strip_model_value_debris);
        let qt = match type_clean.as_deref() {
            Some("predict") => QuizType::Predict,
            Some("check") => QuizType::Check,
            _ => {
                return ToolDispatchOutcome::err("`type` must be `predict` or `check`");
            }
        };
        let Some(nid) = args
            .get("nodeId")
            .and_then(Value::as_str)
            .map(strip_model_value_debris)
            .filter(|s| !s.is_empty())
        else {
            return ToolDispatchOutcome::err("missing required string field `nodeId`");
        };
        if let Some(plan) = current_plan {
            if !plan.has_node(&nid) {
                let valid: Vec<&str> = plan.nodes.iter().map(|n| n.id.as_str()).collect();
                return ToolDispatchOutcome::err(format!(
                    "unknown `nodeId` `{nid}` (valid plan nodes: {valid:?})"
                ));
            }
        } else {
            return ToolDispatchOutcome::err("cannot call `quiz` before `plan_init`");
        }
        (Some(qt), Some(nid))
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

    let Some(raw_opts) = args.get("options").and_then(parse_array_or_stringified) else {
        return ToolDispatchOutcome::err("missing required array field `options`");
    };
    if raw_opts.len() < 2 {
        return ToolDispatchOutcome::err("`options` must contain at least 2 items");
    }
    let mut options = Vec::with_capacity(raw_opts.len());
    let mut keys = BTreeSet::new();
    for item in &raw_opts {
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
    let correct_answers = match coerce_correct_answers(args.get("correctAnswer"), &keys) {
        Ok(v) => v,
        Err(msg) => return ToolDispatchOutcome::err(msg),
    };
    if correct_answers.is_empty() || correct_answers.iter().any(|c| !keys.contains(c)) {
        let valid: Vec<&str> = keys.iter().map(String::as_str).collect();
        return ToolDispatchOutcome::err(format!(
            "every `correctAnswer` must match an option value/label (valid: {valid:?})"
        ));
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

/// Preserves exact option keys first before stripping model value debris (quotes/backticks)
/// or parsing JSON-stringified arrays for multi-select.
fn coerce_correct_answers(
    raw: Option<&Value>,
    keys: &BTreeSet<String>,
) -> Result<Vec<String>, &'static str> {
    let clean = |s: &str| -> String {
        let trimmed = s.trim();
        if keys.contains(trimmed) {
            trimmed.to_owned()
        } else {
            strip_model_value_debris(trimmed)
        }
    };
    match raw {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if keys.contains(trimmed) {
                return Ok(vec![trimmed.to_owned()]);
            }
            if trimmed.starts_with('[')
                && trimmed.ends_with(']')
                && let Ok(arr) = serde_json::from_str::<Vec<String>>(trimmed)
            {
                return Ok(arr.into_iter().map(|v| clean(&v)).collect());
            }
            Ok(vec![clean(trimmed)])
        }
        Some(Value::Array(arr)) => Ok(arr
            .iter()
            .filter_map(Value::as_str)
            .map(clean)
            .collect()),
        _ => Err("missing required field `correctAnswer`"),
    }
}

fn parse_open_question(
    call_id: &str,
    tool_name: &str,
    args: &Value,
    current_plan: Option<&PlanTree>,
    require_teach_fields: bool,
) -> ToolDispatchOutcome {
    let (quiz_type, node_id) = if require_teach_fields {
        let type_clean = args
            .get("type")
            .and_then(Value::as_str)
            .map(strip_model_value_debris);
        let qt = match type_clean.as_deref() {
            Some("predict") => QuizType::Predict,
            Some("check") => QuizType::Check,
            _ => return ToolDispatchOutcome::err("`type` must be `predict` or `check`"),
        };
        let Some(nid) = args
            .get("nodeId")
            .and_then(Value::as_str)
            .map(strip_model_value_debris)
            .filter(|s| !s.is_empty())
        else {
            return ToolDispatchOutcome::err("missing required string field `nodeId`");
        };
        if let Some(plan) = current_plan {
            if !plan.has_node(&nid) {
                let valid: Vec<&str> = plan.nodes.iter().map(|n| n.id.as_str()).collect();
                return ToolDispatchOutcome::err(format!(
                    "unknown `nodeId` `{nid}` (valid plan nodes: {valid:?})"
                ));
            }
        } else {
            return ToolDispatchOutcome::err("cannot call `explain` before `plan_init`");
        }
        (Some(qt), Some(nid))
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
        .and_then(parse_array_or_stringified)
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
        "label": "Probe",
        "description": "Ask one graded diagnostic multiple-choice question during probing. \
            Options are shuffled automatically and 'I don't know' is added automatically — NEVER add your own 'I don't know' option. \
            Write `explanation` BEFORE committing `correctAnswer`, and match `correctAnswer` to the exact option `value` (or `label`).",
        "parameters": {
            "type": "object",
            "properties": {
                "question": { "type": "string", "description": "The single diagnostic question to ask." },
                "options": {
                    "type": "array",
                    "minItems": 2,
                    "description": "JSON array of 2+ bare-claim options (no reasoning inside options; no 'I don't know').",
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
                "explanation": { "type": "string", "description": "Reason out why the correct option is right BEFORE committing correctAnswer. Revealed after the learner answers." },
                "correctAnswer": {
                    "oneOf": [{ "type": "string" }, { "type": "array", "items": { "type": "string" } }],
                    "description": "Exact option `value` (or `label`) of the correct choice(s), never a position number."
                },
                "details": { "type": "string" }
            },
            "required": ["question", "options", "explanation", "correctAnswer"]
        },
        "loadMode": "essential"
    })
}

fn quiz_tool_def() -> Value {
    json!({
        "name": "quiz",
        "label": "Quiz",
        "description": "Ask one graded multiple-choice question tied to a current plan node. \
            Set `type` and `nodeId` FIRST: `predict` arrives open BEFORE teaching the step; `check` arrives collapsed AFTER teaching prose. \
            Options are shuffled and 'I don't know' is added automatically — NEVER add your own 'I don't know' option. \
            Write `explanation` BEFORE `correctAnswer` and match exact option `value` (or `label`).",
        "parameters": {
            "type": "object",
            "properties": {
                "type": {
                    "type": "string",
                    "enum": ["predict", "check"],
                    "description": "Bare word: predict (before teaching, arrives open) or check (after teaching, arrives collapsed)."
                },
                "nodeId": {
                    "type": "string",
                    "description": "Exact node slug from the current `plan_init` DAG."
                },
                "question": { "type": "string" },
                "options": {
                    "type": "array",
                    "minItems": 2,
                    "description": "JSON array of 2+ bare-claim options (no reasoning leaks; no 'I don't know').",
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
                "explanation": { "type": "string", "description": "Reasoning revealed after answering; written BEFORE correctAnswer." },
                "correctAnswer": {
                    "oneOf": [{ "type": "string" }, { "type": "array", "items": { "type": "string" } }],
                    "description": "Exact option `value` (or `label`), never a position number."
                },
                "details": { "type": "string" }
            },
            "required": ["type", "nodeId", "question", "options", "explanation", "correctAnswer"]
        },
        "loadMode": "essential"
    })
}

fn recall_tool_def() -> Value {
    json!({
        "name": "recall",
        "label": "Recall",
        "description": "Ask one graded free-recall diagnostic question during probing. \
            Commit the full `correctAnswer` (including reasoning) BEFORE posing — it is immutable, shown to the learner on submit, and you grade strictly against it.",
        "parameters": {
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "correctAnswer": { "type": "string", "description": "Full committed correct answer with reasoning." },
                "details": { "type": "string" }
            },
            "required": ["question", "correctAnswer"]
        },
        "loadMode": "essential"
    })
}

fn explain_tool_def() -> Value {
    json!({
        "name": "explain",
        "label": "Explain",
        "description": "Ask one graded free-recall question tied to a current plan node. \
            Set `type` (`predict` open before teaching; `check` collapsed after teaching) and `nodeId` FIRST. \
            Commit the full `correctAnswer` (reasoning included) BEFORE posing; grade the learner's response strictly against it.",
        "parameters": {
            "type": "object",
            "properties": {
                "type": { "type": "string", "enum": ["predict", "check"] },
                "nodeId": { "type": "string", "description": "Exact node slug from the current `plan_init` DAG." },
                "question": { "type": "string" },
                "correctAnswer": { "type": "string", "description": "Full committed correct answer with reasoning." },
                "details": { "type": "string" }
            },
            "required": ["type", "nodeId", "question", "correctAnswer"]
        },
        "loadMode": "essential"
    })
}

fn ask_user_question_def() -> Value {
    json!({
        "name": "ask_user_question",
        "label": "Ask User",
        "description": "Ask an ungraded clarification or preference question (goals, direction, or off-map questions). Omit `options` for free-text input.",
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
        },
        "loadMode": "essential"
    })
}

fn probe_done_def() -> Value {
    json!({
        "name": "probe_done",
        "label": "Finish Probing",
        "description": "Conclude diagnostic probing and hand off to planning. Call ONCE when the learner's goal and starting floor/ceiling are established with no open question. Calling it ends your turn immediately — do not write a duplicate closing summary.",
        "parameters": {
            "type": "object",
            "properties": {
                "assessment": {
                    "type": "object",
                    "description": "Structured strand-by-strand learner assessment for the Teacher.",
                    "properties": {
                        "strands": {
                            "type": "array",
                            "minItems": 1,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "strand": { "type": "string" },
                                    "assessment": { "type": "string" }
                                },
                                "required": ["strand", "assessment"]
                            }
                        },
                        "summary": { "type": "string" }
                    },
                    "required": ["strands"]
                },
                "summary": { "type": "string", "description": "Overall synthesis of goal and starting point." }
            },
            "required": ["summary"]
        },
        "loadMode": "essential"
    })
}

fn plan_init_def() -> Value {
    json!({
        "name": "plan_init",
        "label": "Initialize Plan",
        "description": "Initialize or replace the live lesson plan DAG using strict Mermaid `graph TD` syntax (lowercase slug node IDs with `-`/`_`, `-->` prerequisite edges, no cycles, no subgraphs). The UI renders this diagram directly — never duplicate the Mermaid block or outline in prose.",
        "parameters": {
            "type": "object",
            "properties": {
                "mermaid": { "type": "string", "description": "Strict Mermaid DAG starting with `graph TD`." }
            },
            "required": ["mermaid"]
        },
        "loadMode": "essential"
    })
}

fn problem_def() -> Value {
    json!({
        "name": "problem",
        "label": "Pose Problem",
        "description": "Pose exactly one practice problem with a hidden committed `modelSolution` (revealed verbatim when you call `conclude`). Only one problem may be active at a time — call `conclude` before posing another.",
        "parameters": {
            "type": "object",
            "properties": {
                "statement": { "type": "string", "description": "Problem statement shown to the learner (never announce target proposition names)." },
                "mode": { "type": "string", "enum": ["recall", "discrimination", "composition"] },
                "modelSolution": { "type": "string", "description": "Complete committed model solution (hidden until conclude)." },
                "target": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional known proposition IDs/names from the Knowledge Graph."
                }
            },
            "required": ["statement", "mode", "modelSolution"]
        },
        "loadMode": "essential"
    })
}

fn conclude_def() -> Value {
    json!({
        "name": "conclude",
        "label": "Conclude Problem",
        "description": "Conclude the active practice problem, record verdict/rung/missClass, and reveal the committed `modelSolution`. Ends your turn — wait for the learner's explicit go-ahead before posing the next problem.",
        "parameters": {
            "type": "object",
            "properties": {
                "outcome": { "type": "string", "enum": ["solved", "solvedWithHints", "movedOn", "surrendered"] },
                "verdict": { "type": "string", "description": "Plain-language verdict: what was credited and where it broke." },
                "rung": {
                    "type": ["string", "null"],
                    "enum": ["R0", "R1", "R2", "R3", "R4", "R5", null],
                    "description": "Highest hint-ladder rung used (R0-R5), or null if no hint was given."
                },
                "missClass": {
                    "type": ["string", "null"],
                    "enum": ["cue", "discrimination", "execution", "careless", "structural", null]
                },
                "retest": { "type": "boolean", "description": "True if this item should be retested in a fresh surface before session end." }
            },
            "required": ["outcome", "verdict", "rung", "missClass", "retest"]
        },
        "loadMode": "essential"
    })
}

fn list_sessions_def() -> Value {
    json!({
        "name": "list_sessions",
        "label": "List Sessions",
        "description": "List birth sessions and imported sources in the Knowledge Graph.",
        "parameters": { "type": "object", "properties": {} },
        "loadMode": "essential"
    })
}

fn list_propositions_def() -> Value {
    json!({
        "name": "list_propositions",
        "label": "List Propositions",
        "description": "List proposition names born in a given source ID (names only; probe before assuming mastery).",
        "parameters": {
            "type": "object",
            "properties": { "session": { "type": "string" } },
            "required": ["session"]
        },
        "loadMode": "essential"
    })
}

fn query_sessions_def() -> Value {
    json!({
        "name": "query_sessions",
        "label": "Query Sessions",
        "description": "Ranked FTS5 full-text keyword search across saved teaching and practice sessions.",
        "parameters": {
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer" }
            },
            "required": ["query"]
        },
        "loadMode": "essential"
    })
}

fn grep_sessions_def() -> Value {
    json!({
        "name": "grep_sessions",
        "label": "Grep Sessions",
        "description": "Case-insensitive literal substring search across stored session messages (matches partial tokens inside words).",
        "parameters": {
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "sessionId": { "type": "string" },
                "limit": { "type": "integer" }
            },
            "required": ["query"]
        },
        "loadMode": "essential"
    })
}
