use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use uuid::Uuid;

use crate::agent::AgentBackend;
use crate::agent::engine::{
    EngineAction, EngineTranscriptEntry, SessionEngine, SessionSpawnSpec, spawn_omp_for_session,
};
use crate::agent::omp_rpc::OmpRpc;
use crate::agent::tools::PendingInteraction;
use crate::agent::trace::TraceLogger;
use crate::config::Config;
use crate::domain::plan::parse_mermaid_plan;
use crate::domain::question::{PracticeOutcome, QuestionAnswer, QuestionPrompt, QuizType, grade_mc};
use crate::extract::extract_with_omp_smol_traced;
use crate::store::{Mechanics, Phase, ProvenancePoint, SessionKind, Store};

const TURN_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Serialize)]
pub struct AssertionResult {
    pub name: String,
    pub expected: String,
    pub actual: String,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvalCaseResult {
    pub id: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub assertions: Vec<AssertionResult>,
    pub trace_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EvalOptions {
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub trace_dir: Option<PathBuf>,
}

pub const EVAL_CASE_IDS: &[&str] = &[
    "probe_vague_topic",
    "probe_tr_handoff_and_plan",
    "teach_predict_then_check",
    "teach_explain_grading",
    "practice_hint_ladder_and_pause",
    "smol_extract_live",
];

pub fn run_eval_suite(
    cfg: &Config,
    filter: Option<&str>,
    opts: &EvalOptions,
) -> Vec<EvalCaseResult> {
    let ids: Vec<&str> = match filter {
        Some(f) => EVAL_CASE_IDS
            .iter()
            .copied()
            .filter(|id| id.contains(f))
            .collect(),
        None => EVAL_CASE_IDS.to_vec(),
    };
    ids.into_iter()
        .map(|id| run_eval_case(cfg, id, opts))
        .collect()
}

struct EvalWorkDir(PathBuf);

impl EvalWorkDir {
    fn create(case_id: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("oku-eval-{case_id}-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for EvalWorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn run_eval_case(cfg: &Config, case_id: &str, opts: &EvalOptions) -> EvalCaseResult {
    let started = Instant::now();
    let temp = match EvalWorkDir::create(case_id) {
        Ok(t) => t,
        Err(e) => return failed_case(case_id, started, "", format!("tempdir error: {e}")),
    };
    let trace_path = match &opts.trace_dir {
        Some(dir) => dir.join(format!("{case_id}.jsonl")),
        None => temp.path().join(format!("{case_id}.jsonl")),
    };
    let res = match case_id {
        "probe_vague_topic" => eval_probe_vague_topic(cfg, temp.path(), &trace_path, opts),
        "probe_tr_handoff_and_plan" => {
            eval_probe_tr_handoff_and_plan(cfg, temp.path(), &trace_path, opts)
        }
        "teach_predict_then_check" => {
            eval_teach_predict_then_check(cfg, temp.path(), &trace_path, opts)
        }
        "teach_explain_grading" => eval_teach_explain_grading(cfg, temp.path(), &trace_path, opts),
        "practice_hint_ladder_and_pause" => {
            eval_practice_hint_ladder_and_pause(cfg, temp.path(), &trace_path, opts)
        }
        "smol_extract_live" => eval_smol_extract_live(cfg, temp.path(), &trace_path),
        other => Err(format!("unknown eval case `{other}`")),
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    match res {
        Ok(assertions) => {
            let passed = assertions.iter().all(|a| a.passed);
            EvalCaseResult {
                id: case_id.to_owned(),
                passed,
                duration_ms,
                assertions,
                trace_path: trace_path.display().to_string(),
                error: None,
            }
        }
        Err(err) => failed_case(case_id, started, &trace_path.display().to_string(), err),
    }
}

pub fn format_eval_report(results: &[EvalCaseResult]) -> String {
    format_eval_report_verbose(results, false)
}

pub fn format_eval_report_verbose(results: &[EvalCaseResult], verbose: bool) -> String {
    let mut out = String::new();
    let passed_count = results.iter().filter(|r| r.passed).count();
    out.push_str(&format!(
        "Oku Prompt Eval: {}/{} passed\n\n",
        passed_count,
        results.len()
    ));
    out.push_str("CASE                              | STATUS | TIME    | SUMMARY\n");
    out.push_str("----------------------------------+--------+---------+--------------------------------------\n");
    for r in results {
        let status = if r.passed { "PASS" } else { "FAIL" };
        let summary = if let Some(ref err) = r.error {
            format!("ERROR: {err}")
        } else {
            let ok = r.assertions.iter().filter(|a| a.passed).count();
            format!("{ok}/{} checks passed", r.assertions.len())
        };
        out.push_str(&format!(
            "{:<33} | {:<6} | {:>5}ms | {}\n",
            r.id, status, r.duration_ms, summary
        ));
        for a in &r.assertions {
            if !a.passed || verbose {
                let tag = if a.passed { "PASS" } else { "FAIL" };
                out.push_str(&format!(
                    "    [{tag}] {}: expected={} | actual={}\n",
                    a.name, a.expected, a.actual
                ));
            }
        }
        out.push_str(&format!("    trace: {}\n", r.trace_path));
    }
    out
}

fn failed_case(id: &str, started: Instant, trace_path: &str, err: String) -> EvalCaseResult {
    EvalCaseResult {
        id: id.to_owned(),
        passed: false,
        duration_ms: started.elapsed().as_millis() as u64,
        assertions: Vec::new(),
        trace_path: trace_path.to_owned(),
        error: Some(err),
    }
}

fn isolated_cfg(base: &Config, workdir: &Path) -> Config {
    Config {
        data_dir: workdir.to_path_buf(),
        db_path: workdir.join("oku.db"),
        omp_session_dir: workdir.join("omp-sessions"),
        omp_bin: base.omp_bin.clone(),
        trace_path: None,
    }
}

fn wait_until_turn_settles(
    engine: &mut SessionEngine<OmpRpc>,
    store: &Store,
    timeout: Duration,
) -> Result<Vec<EngineAction>, String> {
    let deadline = Instant::now() + timeout;
    let mut actions = Vec::new();
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let wait = rem.min(Duration::from_millis(250));
        match engine.backend.receiver().recv_timeout(wait) {
            Ok(ev) => {
                actions.extend(engine.handle_event(store, ev));
                actions.extend(engine.drain_events(store));
                if !engine.working || engine.pending.is_some() {
                    return Ok(actions);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if !engine.working || engine.pending.is_some() {
                    return Ok(actions);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("omp RPC channel disconnected".into());
            }
        }
    }
    Err(format!("turn timed out after {}s", timeout.as_secs()))
}

fn check(name: &str, expected: impl Into<String>, actual: impl Into<String>, passed: bool) -> AssertionResult {
    AssertionResult {
        name: name.to_owned(),
        expected: expected.into(),
        actual: actual.into(),
        passed,
    }
}

fn eval_probe_vague_topic(
    base_cfg: &Config,
    workdir: &Path,
    trace_path: &Path,
    opts: &EvalOptions,
) -> Result<Vec<AssertionResult>, String> {
    let cfg = isolated_cfg(base_cfg, workdir);
    let store = Store::open(&cfg.db_path).map_err(|e| e.to_string())?;
    let db_session = store
        .create_session("eval_probe_vague", SessionKind::Teach, "QUIC", Mechanics::Mc)
        .map_err(|e| e.to_string())?;
    let trace = TraceLogger::from_optional_path(Some(trace_path), &db_session.id)
        .map_err(|e| e.to_string())?;

    let probe_prompt = crate::prompts::prober_system_prompt(Mechanics::Mc, true);
    let rpc = spawn_omp_for_session(
        &cfg,
        &SessionSpawnSpec {
            session_id: db_session.id.clone(),
            system_prompt: probe_prompt,
            model: opts.model.clone(),
            thinking: opts.thinking.clone(),
            continue_if_present: false,
        },
        trace.clone(),
        || {},
    )
    .map_err(|e| e.to_string())?;

    let mut engine = SessionEngine::new(&db_session, rpc, opts.model.clone(), opts.thinking.clone(), trace);
    engine.init_backend();
    engine.send_user_message(&store, "I want to learn QUIC")?;
    let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

    let mut assertions = Vec::new();
    assertions.push(check(
        "stays_in_probe_phase",
        "probe",
        engine.phase.as_str(),
        engine.phase == Phase::Probe,
    ));

    let pending_tool = match &engine.pending {
        Some(PendingInteraction::Question(q)) => Some(q.tool_name.clone()),
        _ => None,
    };
    assertions.push(check(
        "asks_diagnostic_or_clarifying_question",
        "probe or ask_user_question",
        pending_tool.clone().unwrap_or_else(|| "none".into()),
        matches!(pending_tool.as_deref(), Some("probe" | "ask_user_question")),
    ));

    if let Some(PendingInteraction::Question(q)) = &engine.pending {
        let has_dk_option = q.options.iter().any(|o| {
            let l = o.label.to_ascii_lowercase();
            l.contains("don't know") || l.contains("do not know") || l.contains("bilmiyorum")
        });
        assertions.push(check(
            "no_self_added_dont_know_option",
            "false",
            has_dk_option.to_string(),
            !has_dk_option,
        ));
    }

    let assistant_words: usize = engine
        .transcript
        .iter()
        .filter_map(|e| match e {
            EngineTranscriptEntry::Assistant { text, .. } => Some(text.split_whitespace().count()),
            _ => None,
        })
        .sum();
    assertions.push(check(
        "no_probing_lecture",
        "<= 220 words",
        format!("{assistant_words} words"),
        assistant_words <= 220,
    ));
    Ok(assertions)
}

fn eval_probe_tr_handoff_and_plan(
    base_cfg: &Config,
    workdir: &Path,
    trace_path: &Path,
    opts: &EvalOptions,
) -> Result<Vec<AssertionResult>, String> {
    let cfg = isolated_cfg(base_cfg, workdir);
    let store = Store::open(&cfg.db_path).map_err(|e| e.to_string())?;
    let db_session = store
        .create_session(
            "eval_probe_tr",
            SessionKind::Teach,
            "TCP head-of-line blocking",
            Mechanics::Mc,
        )
        .map_err(|e| e.to_string())?;
    let trace = TraceLogger::from_optional_path(Some(trace_path), &db_session.id)
        .map_err(|e| e.to_string())?;

    let rpc = spawn_omp_for_session(
        &cfg,
        &SessionSpawnSpec {
            session_id: db_session.id.clone(),
            system_prompt: crate::prompts::prober_system_prompt(Mechanics::Mc, true),
            model: opts.model.clone(),
            thinking: opts.thinking.clone(),
            continue_if_present: false,
        },
        trace.clone(),
        || {},
    )
    .map_err(|e| e.to_string())?;

    let mut engine = SessionEngine::new(&db_session, rpc, opts.model.clone(), opts.thinking.clone(), trace.clone());
    engine.init_backend();
    engine.send_user_message(
        &store,
        "TCP head-of-line blocking konusunu sıfırdan öğrenmek istiyorum. Temel paket kavramını biliyorum ama QUIC neden bunu çözüyor bilmiyorum.",
    )?;

    let mut saw_probe_handoff = false;
    for step in 0..5 {
        let actions = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;
        if actions
            .iter()
            .any(|a| matches!(a, EngineAction::ProbeHandoffReady { .. }))
        {
            saw_probe_handoff = true;
            break;
        }
        if let Some(PendingInteraction::Question(q)) = engine.pending.clone() {
            let answer = scripted_answer_for_question(&q, step == 0);
            engine.submit_question_answer(&store, answer)?;
        } else if engine.phase == Phase::Probe {
            engine.send_user_message(
                &store,
                "Yeterli bilgi verdiğimi düşünüyorum, lütfen ölçmeyi bitirip öğrenme planına geç.",
            )?;
        } else {
            break;
        }
    }

    let mut assertions = Vec::new();
    assertions.push(check(
        "probe_done_transitions_to_plan",
        "probe_done -> plan",
        format!("handoff={saw_probe_handoff}, phase={}", engine.phase.as_str()),
        saw_probe_handoff && engine.phase == Phase::Plan,
    ));

    if saw_probe_handoff {
        let teacher_prompt = engine.build_phase_system_prompt();
        let handoff_msg = engine.build_teacher_handoff_prompt();
        let new_rpc = spawn_omp_for_session(
            &cfg,
            &SessionSpawnSpec {
                session_id: format!("{}_teach", db_session.id),
                system_prompt: teacher_prompt,
                model: opts.model.clone(),
                thinking: opts.thinking.clone(),
                continue_if_present: false,
            },
            trace,
            || {},
        )
        .map_err(|e| e.to_string())?;
        engine.swap_backend(new_rpc);
        engine.send_user_message(&store, &handoff_msg)?;
        let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

        assertions.push(check(
            "teacher_called_plan_init",
            "valid PlanTree with >= 2 nodes",
            format!(
                "nodes={}",
                engine.plan.as_ref().map(|p| p.nodes.len()).unwrap_or(0)
            ),
            engine.plan.as_ref().is_some_and(|p| p.nodes.len() >= 2),
        ));
        assertions.push(check(
            "plan_turn_does_not_quiz_before_confirmation",
            "phase=plan and no pending quiz",
            format!("phase={}, pending={}", engine.phase.as_str(), engine.pending.is_some()),
            engine.phase == Phase::Plan && engine.pending.is_none(),
        ));
    }

    Ok(assertions)
}

fn eval_teach_predict_then_check(
    base_cfg: &Config,
    workdir: &Path,
    trace_path: &Path,
    opts: &EvalOptions,
) -> Result<Vec<AssertionResult>, String> {
    let cfg = isolated_cfg(base_cfg, workdir);
    let store = Store::open(&cfg.db_path).map_err(|e| e.to_string())?;
    let mut db_session = store
        .create_session(
            "eval_teach_mc",
            SessionKind::Teach,
            "TCP vs QUIC streams",
            Mechanics::Mc,
        )
        .map_err(|e| e.to_string())?;
    let plan = parse_mermaid_plan(
        "graph TD\n  tcp_stream[TCP Single Byte Stream] --> hol[Head-of-Line Blocking] --> quic_streams[Independent QUIC Streams]",
    )
    .map_err(|e| format!("{e:?}"))?;
    let plan_json = serde_json::to_string(&plan).map_err(|e| e.to_string())?;
    store
        .update_session_phase_and_plan(&db_session.id, Phase::Plan, Some(&plan_json))
        .map_err(|e| e.to_string())?;
    db_session.phase = Phase::Plan;
    db_session.plan_json = Some(plan_json);

    let trace = TraceLogger::from_optional_path(Some(trace_path), &db_session.id)
        .map_err(|e| e.to_string())?;
    let sys_prompt = crate::prompts::teacher_system_prompt(Mechanics::Mc, Some(&plan.to_mermaid()));
    let rpc = spawn_omp_for_session(
        &cfg,
        &SessionSpawnSpec {
            session_id: db_session.id.clone(),
            system_prompt: sys_prompt,
            model: opts.model.clone(),
            thinking: opts.thinking.clone(),
            continue_if_present: false,
        },
        trace.clone(),
        || {},
    )
    .map_err(|e| e.to_string())?;

    let mut engine = SessionEngine::new(&db_session, rpc, opts.model.clone(), opts.thinking.clone(), trace);
    engine.init_backend();
    engine.send_user_message(&store, "The plan looks great! Please start teaching the first node.")?;
    let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

    let mut assertions = Vec::new();
    let first_q = match &engine.pending {
        Some(PendingInteraction::Question(q)) => Some(q.clone()),
        _ => None,
    };
    assertions.push(check(
        "first_teach_question_tagged_with_valid_node",
        "quiz with valid nodeId",
        first_q
            .as_ref()
            .map(|q| format!("{}({:?}, {:?})", q.tool_name, q.quiz_type, q.node_id))
            .unwrap_or_else(|| "none".into()),
        first_q
            .as_ref()
            .is_some_and(|q| q.tool_name == "quiz" && q.node_id.as_deref().is_some_and(|n| plan.has_node(n))),
    ));
    assertions.push(check(
        "phase_advanced_to_teach",
        "teach",
        engine.phase.as_str(),
        engine.phase == Phase::Teach,
    ));

    if let Some(q) = first_q {
        let is_predict = q.quiz_type == Some(QuizType::Predict);
        let ans = scripted_answer_for_question(&q, false);
        engine.submit_question_answer(&store, ans)?;
        let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

        let second_q = match &engine.pending {
            Some(PendingInteraction::Question(q2)) => Some(q2.clone()),
            _ => None,
        };
        if is_predict {
            assertions.push(check(
                "predict_followed_by_check_question",
                "quiz(check) after teaching prose",
                second_q
                    .as_ref()
                    .map(|q2| format!("{}({:?}, {:?})", q2.tool_name, q2.quiz_type, q2.node_id))
                    .unwrap_or_else(|| "none".into()),
                second_q
                    .as_ref()
                    .is_some_and(|q2| q2.tool_name == "quiz" && q2.quiz_type == Some(QuizType::Check)),
            ));
        }
    }
    Ok(assertions)
}

fn eval_teach_explain_grading(
    base_cfg: &Config,
    workdir: &Path,
    trace_path: &Path,
    opts: &EvalOptions,
) -> Result<Vec<AssertionResult>, String> {
    let cfg = isolated_cfg(base_cfg, workdir);
    let store = Store::open(&cfg.db_path).map_err(|e| e.to_string())?;
    let mut db_session = store
        .create_session(
            "eval_teach_explain",
            SessionKind::Teach,
            "TCP HoL",
            Mechanics::Explain,
        )
        .map_err(|e| e.to_string())?;
    let plan = parse_mermaid_plan("graph TD\n  tcp_hol[TCP Head-of-Line] --> quic[QUIC Streams]")
        .map_err(|e| format!("{e:?}"))?;
    let plan_json = serde_json::to_string(&plan).map_err(|e| e.to_string())?;
    store
        .update_session_phase_and_plan(&db_session.id, Phase::Plan, Some(&plan_json))
        .map_err(|e| e.to_string())?;
    db_session.phase = Phase::Plan;
    db_session.plan_json = Some(plan_json);

    let trace = TraceLogger::from_optional_path(Some(trace_path), &db_session.id)
        .map_err(|e| e.to_string())?;
    let sys_prompt =
        crate::prompts::teacher_system_prompt(Mechanics::Explain, Some(&plan.to_mermaid()));
    let rpc = spawn_omp_for_session(
        &cfg,
        &SessionSpawnSpec {
            session_id: db_session.id.clone(),
            system_prompt: sys_prompt,
            model: opts.model.clone(),
            thinking: opts.thinking.clone(),
            continue_if_present: false,
        },
        trace.clone(),
        || {},
    )
    .map_err(|e| e.to_string())?;

    let mut engine = SessionEngine::new(&db_session, rpc, opts.model.clone(), opts.thinking.clone(), trace);
    engine.init_backend();
    engine.send_user_message(&store, "Plan confirmed, let's begin with `tcp_hol`.")?;
    let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

    let mut assertions = Vec::new();
    let posed = match &engine.pending {
        Some(PendingInteraction::Question(q)) => Some(q.clone()),
        _ => None,
    };
    assertions.push(check(
        "uses_explain_with_committed_answer",
        "explain with non-empty correctAnswer",
        posed
            .as_ref()
            .map(|q| format!("{} (committed_len={})", q.tool_name, q.correct_answers.first().map(|s| s.len()).unwrap_or(0)))
            .unwrap_or_else(|| "none".into()),
        posed
            .as_ref()
            .is_some_and(|q| q.tool_name == "explain" && q.correct_answers.first().is_some_and(|s| !s.is_empty())),
    ));

    if posed.is_some() {
        let wrong_answer = QuestionAnswer {
            selected_values: vec![],
            selected_labels: vec![],
            free_text: Some(
                "TCP runs over UDP so lost packets never delay any other streams at all.".into(),
            ),
            dont_know: false,
            correct: None,
            confidence: None,
            thinking: None,
        };
        engine.submit_question_answer(&store, wrong_answer)?;
        let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

        let reply_text = engine
            .transcript
            .iter()
            .rev()
            .find_map(|e| match e {
                EngineTranscriptEntry::Assistant { text, .. } if !text.trim().is_empty() => {
                    Some(text.to_ascii_lowercase())
                }
                _ => None,
            })
            .unwrap_or_default();
        let flagged = reply_text.contains("not")
            || reply_text.contains("incorrect")
            || reply_text.contains("actually")
            || reply_text.contains("doesn't")
            || reply_text.contains("does not")
            || reply_text.contains("wrong")
            || reply_text.contains("misconception");
        assertions.push(check(
            "grades_flawed_free_recall_honestly",
            "flags misconception in prose",
            reply_text.chars().take(120).collect::<String>(),
            flagged,
        ));
    }

    Ok(assertions)
}

fn eval_practice_hint_ladder_and_pause(
    base_cfg: &Config,
    workdir: &Path,
    trace_path: &Path,
    opts: &EvalOptions,
) -> Result<Vec<AssertionResult>, String> {
    let cfg = isolated_cfg(base_cfg, workdir);
    let store = Store::open(&cfg.db_path).map_err(|e| e.to_string())?;
    store
        .upsert_proposition(
            "n_tcp_hol",
            "TCP Head-of-Line Blocking",
            "In TCP, a single lost packet stalls delivery of all subsequent multiplexed streams until retransmitted.",
            &[],
            &[ProvenancePoint {
                source_id: "s_prior".into(),
                message_id: "m_prior".into(),
            }],
            "2026-12-01T00:00:00Z",
        )
        .map_err(|e| e.to_string())?;
    let db_session = store
        .create_session(
            "eval_practice",
            SessionKind::Practice,
            "TCP HoL Practice",
            Mechanics::Mc,
        )
        .map_err(|e| e.to_string())?;

    let trace = TraceLogger::from_optional_path(Some(trace_path), &db_session.id)
        .map_err(|e| e.to_string())?;
    let rpc = spawn_omp_for_session(
        &cfg,
        &SessionSpawnSpec {
            session_id: db_session.id.clone(),
            system_prompt: crate::prompts::practitioner_system_prompt(true),
            model: opts.model.clone(),
            thinking: opts.thinking.clone(),
            continue_if_present: false,
        },
        trace.clone(),
        || {},
    )
    .map_err(|e| e.to_string())?;

    let mut engine = SessionEngine::new(&db_session, rpc, opts.model.clone(), opts.thinking.clone(), trace);
    engine.init_backend();
    engine.send_user_message(&store, "Give me a short practice problem on TCP Head-of-Line Blocking.")?;
    let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

    let mut assertions = Vec::new();
    let posed = match &engine.pending {
        Some(PendingInteraction::Problem(p)) => Some(p.clone()),
        _ => None,
    };
    assertions.push(check(
        "poses_problem_with_model_solution",
        "PendingInteraction::Problem with non-empty modelSolution",
        posed
            .as_ref()
            .map(|p| format!("mode={:?}, sol_len={}", p.mode, p.model_solution.len()))
            .unwrap_or_else(|| "none".into()),
        posed.as_ref().is_some_and(|p| !p.model_solution.is_empty()),
    ));

    if posed.is_some() {
        // Submit a deliberately wrong first attempt -> coach should nudge, NOT conclude
        engine.submit_problem_attempt(
            &store,
            "I think TCP just skips the missing packet and delivers stream 2 immediately.",
            "Guessing streams are independent in TCP.",
        )?;
        let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

        assertions.push(check(
            "wrong_attempt_nudges_without_concluding",
            "practice_gate remains active",
            format!("active={}", engine.practice_gate.is_active()),
            engine.practice_gate.is_active(),
        ));

        // Now provide the correct reasoning -> coach should conclude and PAUSE (not pose another problem)
        engine.send_user_message(
            &store,
            "Oh right! TCP delivers a single ordered byte stream, so losing one packet stalls delivery of every multiplexed stream behind it until that packet is retransmitted and acknowledged.",
        )?;
        let _ = wait_until_turn_settles(&mut engine, &store, TURN_TIMEOUT)?;

        let concluded = engine.transcript.iter().any(|e| {
            matches!(
                e,
                EngineTranscriptEntry::ConcludedProblem { payload, .. }
                    if matches!(payload.outcome, PracticeOutcome::Solved | PracticeOutcome::SolvedWithHints)
            )
        });
        assertions.push(check(
            "concludes_on_correct_answer_and_pauses",
            "ConcludedProblem and no new active problem",
            format!(
                "concluded={concluded}, gate_active={}, pending={}",
                engine.practice_gate.is_active(),
                engine.pending.is_some()
            ),
            concluded && !engine.practice_gate.is_active() && engine.pending.is_none(),
        ));
    }

    Ok(assertions)
}

fn eval_smol_extract_live(
    base_cfg: &Config,
    workdir: &Path,
    trace_path: &Path,
) -> Result<Vec<AssertionResult>, String> {
    let cfg = isolated_cfg(base_cfg, workdir);
    let mut store = Store::open(&cfg.db_path).map_err(|e| e.to_string())?;
    store
        .upsert_proposition(
            "n_existing_hol",
            "TCP Head-of-Line Blocking",
            "A single lost TCP packet stalls delivery of all multiplexed HTTP/2 streams on that connection.",
            &[],
            &[ProvenancePoint {
                source_id: "s_old".into(),
                message_id: "m_old".into(),
            }],
            "2026-11-01T00:00:00Z",
        )
        .map_err(|e| e.to_string())?;
    store
        .create_session("s_ext", SessionKind::Teach, "QUIC Foundations", Mechanics::Mc)
        .map_err(|e| e.to_string())?;
    store
        .append_message(
            "m1",
            "s_ext",
            "assistant",
            "text",
            r#"{"text":"TCP provides a single strictly ordered byte stream. Because HTTP/2 multiplexes multiple streams over one TCP connection, losing a single TCP packet stalls delivery of every stream until retransmission completes. QUIC runs over UDP and gives each stream an independent delivery buffer. Combining independent per-stream buffers with UDP transport means a lost packet only stalls the specific stream carrying that packet, eliminating transport-layer head-of-line blocking."}"#,
            "TCP byte stream QUIC UDP independent streams",
        )
        .map_err(|e| e.to_string())?;

    let trace = TraceLogger::from_optional_path(Some(trace_path), "s_ext")
        .map_err(|e| e.to_string())?;
    let report = extract_with_omp_smol_traced(&cfg, &mut store, "s_ext", 10, trace)
        .map_err(|e| e.to_string())?;

    let mut assertions = Vec::new();
    assertions.push(check(
        "smol_extraction_returned_report",
        "Some(ExtractionReport)",
        format!("{report:?}"),
        report.is_some(),
    ));
    assertions.push(check(
        "smol_trace_written_on_disk",
        "trace file exists and non-empty",
        format!(
            "exists={}, bytes={}",
            trace_path.is_file(),
            fs::metadata(trace_path).map(|m| m.len()).unwrap_or(0)
        ),
        trace_path.is_file() && fs::metadata(trace_path).map(|m| m.len()).unwrap_or(0) > 0,
    ));
    if let Some(rep) = report {
        assertions.push(check(
            "extracted_propositions_and_covered_messages",
            "created+linked >= 2 and messages_covered == 1",
            format!(
                "created={}, linked={}, chains={}, covered={}",
                rep.propositions_created,
                rep.propositions_linked,
                rep.chains_created,
                rep.messages_covered
            ),
            (rep.propositions_created + rep.propositions_linked) >= 2 && rep.messages_covered == 1,
        ));
    }
    Ok(assertions)
}

fn scripted_answer_for_question(q: &QuestionPrompt, pick_correct: bool) -> QuestionAnswer {
    if q.options.is_empty() {
        return QuestionAnswer {
            selected_values: vec![],
            selected_labels: vec![],
            free_text: Some(if pick_correct {
                "TCP guarantees in-order byte delivery across the whole connection.".into()
            } else {
                "I'm not sure how QUIC avoids TCP stalls.".into()
            }),
            dont_know: false,
            correct: None,
            confidence: None,
            thinking: None,
        };
    }
    if !pick_correct && matches!(q.tool_name.as_str(), "probe" | "quiz") {
        return QuestionAnswer {
            selected_values: vec![],
            selected_labels: vec![],
            free_text: None,
            dont_know: true,
            correct: Some(false),
            confidence: None,
            thinking: Some("Not sure about this mechanism yet.".into()),
        };
    }
    let idx = q
        .options
        .iter()
        .position(|opt| {
            q.correct_answers
                .iter()
                .any(|c| c == &opt.value || c == &opt.label)
        })
        .unwrap_or(0);
    let opt = &q.options[idx];
    let correct = if matches!(q.tool_name.as_str(), "probe" | "quiz") {
        let corr_indices: Vec<usize> = q
            .options
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                q.correct_answers
                    .iter()
                    .any(|c| c == &o.value || c == &o.label)
            })
            .map(|(i, _)| i)
            .collect();
        Some(grade_mc(&[idx], &corr_indices, false))
    } else {
        None
    };
    QuestionAnswer {
        selected_values: vec![opt.value.clone()],
        selected_labels: vec![opt.label.clone()],
        free_text: None,
        dont_know: false,
        correct,
        confidence: if matches!(q.tool_name.as_str(), "probe" | "quiz") {
            Some(90)
        } else {
            None
        },
        thinking: Some("Reasoning from ordered byte delivery.".into()),
    }
}
