use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::Phase;

pub const CONFIDENCE_STOPS: [u8; 6] = [0, 30, 50, 70, 90, 100];
pub const DEFAULT_CONFIDENCE_INDEX: usize = 2; // 50%

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuizType {
    Predict,
    Check,
}

/// Predictions are posed open before teaching; checks (and teach-phase
/// `ask_user_question`) are revealed after reading.
pub fn question_needs_reveal(tool: &str, quiz_type: Option<QuizType>, phase: Phase) -> bool {
    if phase != Phase::Teach {
        return false;
    }
    match tool {
        "quiz" | "explain" => !matches!(quiz_type, Some(QuizType::Predict)),
        "ask_user_question" => true,
        _ => false,
    }
}

/// Deterministic option shuffle seeded by `tool_call_id` (FNV-1a -> mulberry32).
pub fn shuffle_indices(len: usize, seed_str: &str) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..len).collect();
    if len <= 1 {
        return indices;
    }
    let mut state = fnv1a_32(seed_str);
    for i in (1..len).rev() {
        let j = (mulberry32(&mut state) as usize) % (i + 1);
        indices.swap(i, j);
    }
    indices
}

fn fnv1a_32(s: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in s.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn mulberry32(state: &mut u32) -> u32 {
    *state = state.wrapping_add(0x6d2b_79f5);
    let mut t = *state;
    t = (t ^ (t >> 15)).wrapping_mul(t | 1);
    t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
    t ^ (t >> 14)
}

/// Exact-set deterministic grading for multiple-choice questions (`probe`/`quiz`).
pub fn grade_mc(selected_indices: &[usize], correct_indices: &[usize], dont_know: bool) -> bool {
    if dont_know {
        return false;
    }
    let sel: BTreeSet<usize> = selected_indices.iter().copied().collect();
    let cor: BTreeSet<usize> = correct_indices.iter().copied().collect();
    !sel.is_empty() && sel == cor
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionPrompt {
    pub tool_call_id: String,
    pub tool_name: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiz_type: Option<QuizType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
    /// Authored correct option keys (hidden from UI until submitted).
    #[serde(default)]
    pub correct_answers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub selected_values: Vec<String>,
    pub selected_labels: Vec<String>,
    pub free_text: Option<String>,
    pub dont_know: bool,
    pub correct: Option<bool>,
    /// Confidence in 0..=100; omitted when `dont_know` is true.
    pub confidence: Option<u8>,
    pub thinking: Option<String>,
}

/// Compact model-facing payload: omits `confidence` when `dont_know` is true.
pub fn compact_answer_for_model(kind: &str, answer: &QuestionAnswer) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("kind".into(), json!(kind));
    if answer.dont_know {
        obj.insert("dontKnow".into(), json!(true));
    } else {
        if !answer.selected_values.is_empty() {
            obj.insert("answers".into(), json!(answer.selected_labels));
        }
        if let Some(ref txt) = answer.free_text
            && !txt.trim().is_empty()
        {
            obj.insert("text".into(), json!(txt));
        }
        if let Some(correct) = answer.correct {
            obj.insert("correct".into(), json!(correct));
        }
        if let Some(conf) = answer.confidence {
            obj.insert("confidence".into(), json!(conf.min(100)));
        }
    }
    if let Some(ref thinking) = answer.thinking
        && !thinking.trim().is_empty()
    {
        obj.insert("thinking".into(), json!(thinking));
    }
    Value::Object(obj)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemMode {
    Recall,
    Discrimination,
    Composition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemPrompt {
    pub tool_call_id: String,
    pub statement: String,
    pub mode: ProblemMode,
    /// Committed before posing; hidden until `conclude` reveals it.
    pub model_solution: String,
    #[serde(default)]
    pub targets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PracticeOutcome {
    Solved,
    SolvedWithHints,
    MovedOn,
    Surrendered,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissClass {
    Cue,
    Discrimination,
    Execution,
    Careless,
    Structural,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeStrand {
    pub strand: String,
    pub assessment: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeAssessment {
    #[serde(default)]
    pub strands: Vec<ProbeStrand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl ProbeAssessment {
    pub fn to_summary_text(&self) -> String {
        let mut parts = Vec::new();
        for s in &self.strands {
            parts.push(format!("- {}: {}", s.strand.trim(), s.assessment.trim()));
        }
        if let Some(ref summary) = self.summary
            && !summary.trim().is_empty()
        {
            parts.push(summary.trim().to_owned());
        }
        parts.join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcludePayload {
    pub outcome: PracticeOutcome,
    pub verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rung: Option<String>,
    pub miss_class: Option<MissClass>,
    pub retest: bool,
}
