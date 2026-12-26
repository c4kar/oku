use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent::AgentBackend;
use crate::agent::omp_rpc::{OmpEvent, OmpLaunchOptions, OmpRpc};
use crate::agent::trace::TraceLogger;
use crate::config::Config;
use crate::prompts::{auditor_system_prompt, extractor_system_prompt};
use crate::store::{
    Proposition, ProvenancePoint, SourceKind, SourceRecord, Store, StoreError, canonical_chain_key,
    now_iso, record_extraction_coverage_conn, upsert_chain_conn, upsert_proposition_conn,
    upsert_source_conn,
};

pub const DEFAULT_EXTRACTION_CHUNK_TOKENS: usize = 4096;
const DEFAULT_AUDITOR_CANDIDATES_PER_PROP: usize = 5;
const STAGE_TIMEOUT: Duration = Duration::from_secs(60);

pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

pub fn fingerprint_text(text: &str) -> String {
    // Stable FNV-1a 64-bit hex fingerprint for coverage tracking without extra crates.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedProposition {
    pub id: String,
    pub name: String,
    pub statement: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedChain {
    pub premises: Vec<String>,
    pub conclusion: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFindings {
    #[serde(default)]
    pub propositions: Vec<ExtractedProposition>,
    #[serde(default)]
    pub chains: Vec<ExtractedChain>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLink {
    pub id: String,
    pub link_to: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AuditSubmission {
    #[serde(default)]
    links: Vec<AuditLink>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ExtractionReport {
    pub propositions_created: usize,
    pub propositions_linked: usize,
    pub chains_created: usize,
    pub chains_skipped: usize,
    pub messages_covered: usize,
}

/// Host tool definition for the Extractor stage (`omp 19.8.9` schema with `label` and `loadMode`).
pub fn submit_findings_tool_def() -> Value {
    json!({
        "name": "submit_findings",
        "label": "Submit Findings",
        "loadMode": "essential",
        "description": "Submit extracted world-facing true propositions (anchored to TEACHER [messageId] passages) and valid entailment chains.",
        "parameters": {
            "type": "object",
            "properties": {
                "propositions": {
                    "type": "array",
                    "description": "Only NEW core world-facing true propositions from this batch (reference existing n_* IDs from THE GRAPH SO FAR in chains instead of duplicating them).",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Local ID such as p1, p2, ..." },
                            "name": { "type": "string", "description": "Short textbook-style concept label." },
                            "statement": { "type": "string", "description": "One self-contained true domain proposition." },
                            "aliases": { "type": "array", "items": { "type": "string" } },
                            "messageId": { "type": "string", "description": "Exact messageId copied from the passage's TEACHER [messageId] label." }
                        },
                        "required": ["id", "name", "statement", "messageId"]
                    }
                },
                "chains": {
                    "type": "array",
                    "description": "Entailment chains whose premises jointly entail the conclusion. Reference local p* IDs or existing n_* IDs verbatim.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "premises": { "type": "array", "minItems": 1, "items": { "type": "string" } },
                            "conclusion": { "type": "string" }
                        },
                        "required": ["premises", "conclusion"]
                    }
                }
            },
            "required": ["propositions", "chains"]
        }
    })
}

/// Host tool definition for the Auditor stage (`omp 19.8.9` schema with `label` and `loadMode`).
pub fn submit_audit_tool_def() -> Value {
    json!({
        "name": "submit_audit",
        "label": "Submit Audit",
        "loadMode": "essential",
        "description": "Submit equivalence links mapping newly extracted proposition IDs to existing graph proposition IDs.",
        "parameters": {
            "type": "object",
            "properties": {
                "links": {
                    "type": "array",
                    "description": "Equivalence links (`id` -> `linkTo`). Omit findings that should become new nodes; pass [] when none match.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Local proposition ID from this batch (e.g. p1)." },
                            "linkTo": { "type": "string", "description": "Existing graph proposition ID (n_...) representing the same claim." }
                        },
                        "required": ["id", "linkTo"]
                    }
                }
            },
            "required": ["links"]
        }
    })
}

/// Builds a compact `THE GRAPH SO FAR` digest for propositions and chains already extracted from `session_id`.
/// Returns an empty string when `session_id` has not yielded any graph records yet.
pub fn build_graph_so_far_digest(store: &Store, session_id: &str) -> Result<String, StoreError> {
    let all_props = store.list_propositions()?;
    let name_of: BTreeMap<&str, &str> = all_props
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();

    let session_props: Vec<&Proposition> = all_props
        .iter()
        .filter(|p| p.provenance.iter().any(|pv| pv.source_id == session_id))
        .collect();

    let all_chains = store.list_chains()?;
    let session_chains: Vec<_> = all_chains
        .iter()
        .filter(|c| c.provenance.iter().any(|pv| pv.source_id == session_id))
        .collect();

    if session_props.is_empty() && session_chains.is_empty() {
        return Ok(String::new());
    }

    let mut lines = Vec::new();
    lines.push(
        "THE GRAPH SO FAR — already extracted from this session (reference these IDs verbatim instead of duplicating):"
            .to_owned(),
    );
    for p in &session_props {
        let compact_stmt = p
            .statement
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("  {} | {} | {}", p.id, p.name.trim(), compact_stmt));
    }

    if !session_chains.is_empty() {
        lines.push(
            "DERIVATIONS ALREADY RECORDED (build on these; do not re-derive them):".to_owned(),
        );
        for c in &session_chains {
            let premise_names = c
                .premises
                .iter()
                .map(|id| name_of.get(id.as_str()).copied().unwrap_or(id.as_str()))
                .collect::<Vec<_>>()
                .join(" ∧ ");
            let conc_name = name_of
                .get(c.conclusion_id.as_str())
                .copied()
                .unwrap_or(c.conclusion_id.as_str());
            lines.push(format!(
                "  [{} => {}]  {} => {}",
                c.premises.join(" + "),
                c.conclusion_id,
                premise_names,
                conc_name
            ));
        }
    }

    Ok(lines.join("\n"))
}

/// Returns true when a proposition describes learner mastery, quiz scores, learner errors/mistakes,
/// or session meta-commentary rather than a true world-facing domain claim.
pub fn is_disallowed_meta_proposition(name: &str, statement: &str) -> bool {
    let name_l = name.trim().to_lowercase();
    let stmt_l = statement.trim().to_lowercase();
    let combined = format!("{name_l} {stmt_l}");

    const DISALLOWED_NAME_PREFIXES: &[&str] = &[
        "misconception:",
        "learner error",
        "student error",
        "user error",
        "learner mastery",
        "student mastery",
        "mastery:",
        "mastery level",
        "mastery score",
        "quiz score",
        "test score",
        "exam score",
        "confidence score",
        "confidence level",
        "quiz result",
        "learner mistake",
        "student mistake",
        "öğrenci hatası",
        "öğrenen hatası",
        "ustalık seviyesi",
        "ustalık puanı",
        "sınav puanı",
        "test puanı",
        "kavram yanılgısı:",
    ];
    if DISALLOWED_NAME_PREFIXES
        .iter()
        .any(|prefix| name_l.starts_with(prefix))
    {
        return true;
    }

    const DISALLOWED_PHRASES: &[&str] = &[
        "quiz score",
        "test score",
        "exam score",
        "mastery score",
        "mastery level",
        "confidence score",
        "confidence level",
        "learner mastery",
        "student mastery",
        "learner mistake",
        "student mistake",
        "learner misconception",
        "student misconception",
        "wrong answer",
        "incorrect answer",
        "the teacher explained",
        "the tutor explained",
        "in this session",
        "ustalık seviyesi",
        "ustalık puanı",
        "sınav puanı",
        "test puanı",
        "yanlış cevap",
        "doğru cevap",
        "bu oturumda",
    ];
    if DISALLOWED_PHRASES.iter().any(|p| combined.contains(p)) {
        return true;
    }

    const LEARNER_SUBJECTS: &[&str] = &[
        "the learner",
        "learner ",
        "the student",
        "student ",
        "the user",
        "öğrenci",
        "öğrenen",
        "kullanıcı",
    ];
    const META_PREDICATES: &[&str] = &[
        "understands",
        "understood",
        "knows",
        "knew",
        "mastered",
        "confused",
        "mistook",
        "mistakenly",
        "struggles",
        "believes",
        "scored",
        "answered",
        "failed",
        "missed",
        "confidence",
        "anladı",
        "biliyor",
        "karıştırdı",
        "yanıldı",
        "puan",
        "hakim",
    ];

    LEARNER_SUBJECTS.iter().any(|s| stmt_l.contains(s))
        && META_PREDICATES.iter().any(|v| stmt_l.contains(v))
}

/// Validates batch `messageId` anchors and chain endpoints, then filters out mastery/score/error
/// meta-propositions and any chains referencing filtered meta-propositions.
pub fn sanitize_and_validate_findings(
    findings: &SessionFindings,
    batch_message_ids: &BTreeSet<String>,
    existing_ids: &BTreeSet<String>,
) -> Result<SessionFindings, String> {
    let mut submitted_ids = BTreeSet::new();
    for prop in &findings.propositions {
        let id = prop.id.trim();
        if id.is_empty() {
            return Err("propositions: every proposition must have a non-empty `id`".into());
        }
        if !batch_message_ids.is_empty() {
            let msg_id = prop.message_id.trim();
            if msg_id.is_empty() {
                return Err(format!(
                    "propositions: `{id}` is missing `messageId` — copy the exact ID from the passage's `TEACHER [id]` header"
                ));
            }
            if !batch_message_ids.contains(msg_id) {
                let valid_list = batch_message_ids
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "propositions: `{id}` references messageId `{msg_id}` which is not in this batch (valid IDs: {valid_list})"
                ));
            }
        }
        submitted_ids.insert(id.to_owned());
    }

    for chain in &findings.chains {
        if chain.premises.is_empty() {
            return Err(
                "chains: `premises` must contain at least one proposition ID; bare propositions belong in `propositions` alone"
                    .into(),
            );
        }
        for endpoint in chain
            .premises
            .iter()
            .chain(std::iter::once(&chain.conclusion))
        {
            if !submitted_ids.contains(endpoint) && !existing_ids.contains(endpoint) {
                return Err(format!(
                    "chains: `{endpoint}` is neither a submitted proposition ID nor an existing ID from THE GRAPH SO FAR"
                ));
            }
        }
        if chain.premises.iter().any(|p| p == &chain.conclusion) {
            return Err(format!(
                "chains: conclusion `{}` cannot be its own premise",
                chain.conclusion
            ));
        }
    }

    // Deterministically strip mastery/score/learner-error meta-propositions and prune chains pointing to them.
    let mut kept_props = Vec::with_capacity(findings.propositions.len());
    let mut surviving_local_ids = BTreeSet::new();
    for prop in &findings.propositions {
        let id = prop.id.trim();
        let name = prop.name.trim();
        let statement = prop.statement.trim();
        if id.is_empty() || name.is_empty() || statement.is_empty() {
            continue;
        }
        if is_disallowed_meta_proposition(name, statement) {
            continue;
        }
        if surviving_local_ids.insert(id.to_owned()) {
            kept_props.push(ExtractedProposition {
                id: id.to_owned(),
                name: name.to_owned(),
                statement: statement.to_owned(),
                aliases: prop
                    .aliases
                    .iter()
                    .map(|a| a.trim().to_owned())
                    .filter(|a| !a.is_empty())
                    .collect(),
                message_id: prop.message_id.trim().to_owned(),
            });
        }
    }

    let mut kept_chains = Vec::with_capacity(findings.chains.len());
    for chain in &findings.chains {
        let conc_ok =
            surviving_local_ids.contains(&chain.conclusion) || existing_ids.contains(&chain.conclusion);
        if !conc_ok {
            continue;
        }
        let mut seen = BTreeSet::new();
        let mut premises = Vec::with_capacity(chain.premises.len());
        let mut all_ok = true;
        for p in &chain.premises {
            if !surviving_local_ids.contains(p) && !existing_ids.contains(p) {
                all_ok = false;
                break;
            }
            if p != &chain.conclusion && seen.insert(p.clone()) {
                premises.push(p.clone());
            }
        }
        if all_ok && !premises.is_empty() {
            kept_chains.push(ExtractedChain {
                premises,
                conclusion: chain.conclusion.clone(),
            });
        }
    }

    Ok(SessionFindings {
        propositions: kept_props,
        chains: kept_chains,
    })
}

/// Queries SQLite FTS5 (`propositions_fts`) for ranked equivalence candidates for each newly extracted proposition.
/// Returns a map from local proposition ID (`p1`, ...) to up to `limit_per_prop` candidate `Proposition`s.
pub fn find_fts_candidates(
    store: &Store,
    propositions: &[ExtractedProposition],
    limit_per_prop: usize,
) -> Result<BTreeMap<String, Vec<Proposition>>, StoreError> {
    if propositions.is_empty() || limit_per_prop == 0 {
        return Ok(BTreeMap::new());
    }
    let existing = store.list_propositions()?;
    if existing.is_empty() {
        return Ok(BTreeMap::new());
    }
    let by_id: BTreeMap<String, Proposition> = existing
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();

    let mut out = BTreeMap::new();
    let per_token_limit = limit_per_prop.saturating_mul(3).max(10);

    for prop in propositions {
        let mut scores: BTreeMap<String, usize> = BTreeMap::new();

        // Exact normalized statement/alias match always receives highest rank.
        let stmt_norm = prop.statement.trim().to_lowercase();
        if !stmt_norm.is_empty() {
            for (eid, ep) in &by_id {
                if ep.statement.trim().to_lowercase() == stmt_norm
                    || ep
                        .aliases
                        .iter()
                        .any(|a| a.trim().to_lowercase() == stmt_norm)
                {
                    *scores.entry(eid.clone()).or_insert(0) += 100;
                }
            }
        }

        // Single-keyword FTS5 lookups (avoids FTS5 implicit-AND returning 0 hits on paraphrases).
        let keywords = extract_search_keywords(prop);
        for kw in keywords {
            let hits = store.search_propositions_fts(&kw, per_token_limit)?;
            let mut seen_for_kw = BTreeSet::new();
            for hit_id in hits {
                if by_id.contains_key(&hit_id) && seen_for_kw.insert(hit_id.clone()) {
                    *scores.entry(hit_id).or_insert(0) += 1;
                }
            }
        }

        if scores.is_empty() {
            continue;
        }

        let mut ranked: Vec<(String, usize)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(limit_per_prop);

        let cands: Vec<Proposition> = ranked
            .into_iter()
            .filter_map(|(id, _)| by_id.get(&id).cloned())
            .collect();
        if !cands.is_empty() {
            out.insert(prop.id.clone(), cands);
        }
    }

    Ok(out)
}

fn extract_search_keywords(prop: &ExtractedProposition) -> Vec<String> {
    const STOP_WORDS: &[&str] = &[
        "the", "and", "for", "that", "this", "with", "from", "when", "into", "onto", "are", "was",
        "were", "has", "have", "had", "not", "but", "can", "all", "any", "one", "two", "its",
        "each", "every", "more", "than", "then", "also", "only", "does", "will", "about", "which",
        "where", "while", "what", "how", "why", "bir", "ile", "için", "veya", "olan", "gibi",
        "daha", "olarak", "kadar", "üzerinde", "bunun", "şekilde",
    ];
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    let combined = format!(
        "{} {} {}",
        prop.name,
        prop.statement,
        prop.aliases.join(" ")
    );
    for raw in combined.split(|c: char| !c.is_alphanumeric()) {
        let tok = raw.trim().to_lowercase();
        if tok.chars().count() < 3 || STOP_WORDS.contains(&tok.as_str()) {
            continue;
        }
        if seen.insert(tok.clone()) {
            out.push(tok);
            if out.len() >= 16 {
                break;
            }
        }
    }
    out
}

/// Runs the Extractor stage against any `AgentBackend` (mock or `OmpRpc`), validating `messageId`s
/// and chain endpoints via error-back retries and propagating failures instead of silently succeeding.
pub fn run_extractor_stage<B: AgentBackend>(
    backend: &mut B,
    prompt: &str,
    batch_message_ids: &BTreeSet<String>,
    existing_ids: &BTreeSet<String>,
    timeout: Duration,
) -> Result<SessionFindings, String> {
    backend.send_prompt(prompt);

    let mut findings: Option<SessionFindings> = None;
    let mut last_error: Option<String> = None;

    loop {
        match backend.receiver().recv_timeout(timeout) {
            Ok(OmpEvent::HostToolCall {
                id,
                name,
                arguments,
            }) => {
                if name != "submit_findings" {
                    let msg = format!(
                        "unexpected tool `{name}`; call `submit_findings` with `propositions` and `chains`"
                    );
                    backend.send_host_tool_result(&id, &msg, &json!({ "ok": false }), true);
                    continue;
                }
                let healed = heal_findings_arguments(arguments);
                match serde_json::from_value::<SessionFindings>(healed) {
                    Ok(parsed) => {
                        match sanitize_and_validate_findings(
                            &parsed,
                            batch_message_ids,
                            existing_ids,
                        ) {
                            Ok(sanitized) => {
                                backend.send_host_tool_result(
                                    &id,
                                    "Findings recorded.",
                                    &json!({ "ok": true }),
                                    false,
                                );
                                findings = Some(sanitized);
                            }
                            Err(err) => {
                                backend.send_host_tool_result(
                                    &id,
                                    &err,
                                    &json!({ "ok": false, "error": err }),
                                    true,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        let msg = format!("Invalid findings payload: {err}");
                        backend.send_host_tool_result(
                            &id,
                            &msg,
                            &json!({ "ok": false, "error": msg }),
                            true,
                        );
                    }
                }
            }
            Ok(OmpEvent::PromptResult { status, error, .. }) => {
                if status != "completed" || error.is_some() {
                    last_error = Some(
                        error.unwrap_or_else(|| format!("prompt_result status `{status}`")),
                    );
                }
            }
            Ok(OmpEvent::AgentEnd) => break,
            Ok(OmpEvent::Ended(reason)) => {
                if findings.is_none() {
                    return Err(format!(
                        "extractor ended without calling submit_findings: {reason}"
                    ));
                }
                break;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                return Err("extractor timed out waiting for submit_findings".into());
            }
            Err(RecvTimeoutError::Disconnected) => {
                if findings.is_none() {
                    return Err(
                        "extractor channel disconnected before submit_findings".into(),
                    );
                }
                break;
            }
        }
    }

    findings.ok_or_else(|| match last_error {
        Some(err) => format!("extractor did not call submit_findings: {err}"),
        None => "extractor finished turn without calling submit_findings".into(),
    })
}

/// Runs the Auditor stage against any `AgentBackend` (mock or `OmpRpc`) to link newly extracted
/// propositions to equivalent existing graph nodes chosen from FTS5 candidates.
pub fn run_auditor_stage<B: AgentBackend>(
    backend: &mut B,
    propositions: &[ExtractedProposition],
    candidates: &BTreeMap<String, Vec<Proposition>>,
    timeout: Duration,
) -> Result<Vec<AuditLink>, String> {
    if propositions.is_empty() || candidates.is_empty() {
        return Ok(Vec::new());
    }

    let valid_prop_ids: BTreeSet<&str> = propositions.iter().map(|p| p.id.as_str()).collect();
    let valid_candidate_ids: BTreeSet<&str> = candidates
        .values()
        .flat_map(|list| list.iter().map(|c| c.id.as_str()))
        .collect();

    let prompt = format_auditor_prompt(propositions, candidates);
    backend.send_prompt(&prompt);

    let mut links: Option<Vec<AuditLink>> = None;
    let mut last_error: Option<String> = None;

    loop {
        match backend.receiver().recv_timeout(timeout) {
            Ok(OmpEvent::HostToolCall {
                id,
                name,
                arguments,
            }) => {
                if name != "submit_audit" {
                    let msg = format!(
                        "unexpected tool `{name}`; call `submit_audit` with `links`"
                    );
                    backend.send_host_tool_result(&id, &msg, &json!({ "ok": false }), true);
                    continue;
                }
                let healed = heal_audit_arguments(arguments);
                match serde_json::from_value::<AuditSubmission>(healed) {
                    Ok(parsed) => {
                        if let Err(err) =
                            validate_audit_links(&parsed.links, &valid_prop_ids, &valid_candidate_ids)
                        {
                            backend.send_host_tool_result(
                                &id,
                                &err,
                                &json!({ "ok": false, "error": err }),
                                true,
                            );
                        } else {
                            backend.send_host_tool_result(
                                &id,
                                "Audit recorded.",
                                &json!({ "ok": true }),
                                false,
                            );
                            links = Some(parsed.links);
                        }
                    }
                    Err(err) => {
                        let msg = format!("Invalid audit payload: {err}");
                        backend.send_host_tool_result(
                            &id,
                            &msg,
                            &json!({ "ok": false, "error": msg }),
                            true,
                        );
                    }
                }
            }
            Ok(OmpEvent::PromptResult { status, error, .. }) => {
                if status != "completed" || error.is_some() {
                    last_error = Some(
                        error.unwrap_or_else(|| format!("prompt_result status `{status}`")),
                    );
                }
            }
            Ok(OmpEvent::AgentEnd) => break,
            Ok(OmpEvent::Ended(reason)) => {
                if links.is_none() {
                    return Err(format!(
                        "auditor ended without calling submit_audit: {reason}"
                    ));
                }
                break;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                return Err("auditor timed out waiting for submit_audit".into());
            }
            Err(RecvTimeoutError::Disconnected) => {
                if links.is_none() {
                    return Err("auditor channel disconnected before submit_audit".into());
                }
                break;
            }
        }
    }

    links.ok_or_else(|| match last_error {
        Some(err) => format!("auditor did not call submit_audit: {err}"),
        None => "auditor finished turn without calling submit_audit".into(),
    })
}

fn validate_audit_links(
    links: &[AuditLink],
    valid_prop_ids: &BTreeSet<&str>,
    valid_candidate_ids: &BTreeSet<&str>,
) -> Result<(), String> {
    for link in links {
        if !valid_prop_ids.contains(link.id.as_str()) {
            return Err(format!(
                "links: unknown finding id `{}` (must match a newly extracted proposition ID)",
                link.id
            ));
        }
        if !valid_candidate_ids.contains(link.link_to.as_str()) {
            return Err(format!(
                "links: unknown candidate id `{}` for `{}` (must be an existing candidate ID shown in the prompt)",
                link.link_to, link.id
            ));
        }
    }
    Ok(())
}

fn format_auditor_prompt(
    propositions: &[ExtractedProposition],
    candidates: &BTreeMap<String, Vec<Proposition>>,
) -> String {
    let mut out = String::from(
        "Review each newly extracted proposition against its ranked existing graph candidates and call `submit_audit`.\n\nNEW PROPOSITIONS:\n",
    );
    let mut catalog: BTreeMap<&str, &Proposition> = BTreeMap::new();
    for prop in propositions {
        let Some(cands) = candidates.get(&prop.id) else {
            continue;
        };
        let cand_ids: Vec<&str> = cands.iter().map(|c| c.id.as_str()).collect();
        out.push_str(&format!(
            "- {} | {} | {} (candidates: {})\n",
            prop.id,
            prop.name.trim(),
            prop.statement.trim(),
            cand_ids.join(", ")
        ));
        for c in cands {
            catalog.insert(c.id.as_str(), c);
        }
    }

    out.push_str("\nEXISTING GRAPH CANDIDATES:\n");
    for c in catalog.values() {
        let aliases = if c.aliases.is_empty() {
            String::new()
        } else {
            format!(" | aliases: {}", c.aliases.join(" ; "))
        };
        out.push_str(&format!(
            "- {} | {} | {}{}\n",
            c.id,
            c.name.trim(),
            c.statement.trim(),
            aliases
        ));
    }
    out
}

fn heal_stringified_array_field(obj: &mut serde_json::Map<String, Value>, key: &str) {
    if let Some(Value::String(raw)) = obj.get(key)
        && let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw)
    {
        obj.insert(key.to_owned(), Value::Array(arr));
    }
}

fn heal_findings_arguments(mut args: Value) -> Value {
    if let Value::Object(ref mut obj) = args {
        heal_stringified_array_field(obj, "propositions");
        heal_stringified_array_field(obj, "chains");
        if let Some(Value::Array(props)) = obj.get_mut("propositions") {
            for item in props {
                if let Value::Object(p_obj) = item {
                    heal_stringified_array_field(p_obj, "aliases");
                }
            }
        }
        if let Some(Value::Array(chains)) = obj.get_mut("chains") {
            for item in chains {
                if let Value::Object(c_obj) = item {
                    heal_stringified_array_field(c_obj, "premises");
                }
            }
        }
    }
    args
}

fn heal_audit_arguments(mut args: Value) -> Value {
    if let Value::Object(ref mut obj) = args {
        heal_stringified_array_field(obj, "links");
    }
    args
}

#[derive(Debug, Clone)]
struct ResolvedChainCandidate {
    key: String,
    existing_id: Option<String>,
    premises: Vec<String>,
    conclusion: String,
}

/// Drops redundant chains for each conclusion:
/// - superset premises (`[A, B] => C` when `[B] => C` exists), and
/// - transitive shortcuts (`A => C` when `A => B` and `B => C` exist).
fn simplify_resolved_chains(candidates: &[ResolvedChainCandidate]) -> BTreeSet<String> {
    if candidates.len() < 2 {
        return BTreeSet::new();
    }

    // Deduplicate by canonical chain key (prefer existing record metadata when present).
    let mut by_key: BTreeMap<String, ResolvedChainCandidate> = BTreeMap::new();
    for cand in candidates {
        match by_key.get_mut(&cand.key) {
            None => {
                by_key.insert(cand.key.clone(), cand.clone());
            }
            Some(prev) => {
                if prev.existing_id.is_none() && cand.existing_id.is_some() {
                    prev.existing_id = cand.existing_id.clone();
                }
            }
        }
    }

    let unique: Vec<ResolvedChainCandidate> = by_key.into_values().collect();
    let mut by_conclusion: BTreeMap<&str, Vec<&ResolvedChainCandidate>> = BTreeMap::new();
    for c in &unique {
        by_conclusion
            .entry(c.conclusion.as_str())
            .or_default()
            .push(c);
    }

    let mut dropped: BTreeSet<String> = BTreeSet::new();

    // Check conclusions in deterministic order; inspect larger-premise candidates first so
    // supersets are dropped before checking transitive shortcuts.
    for (conclusion, mut group) in by_conclusion {
        if group.len() < 2 {
            continue;
        }
        group.sort_by(|a, b| {
            b.premises
                .len()
                .cmp(&a.premises.len())
                .then_with(|| a.existing_id.is_some().cmp(&b.existing_id.is_some()))
                .then_with(|| b.key.cmp(&a.key))
        });

        for cand in &group {
            if dropped.contains(&cand.key) {
                continue;
            }
            let cand_set: BTreeSet<&str> = cand.premises.iter().map(String::as_str).collect();
            let covered = group.iter().any(|alt| {
                if alt.key == cand.key || dropped.contains(&alt.key) {
                    return false;
                }
                if !can_derive_premises(&cand_set, &alt.premises, conclusion, &unique, &dropped) {
                    return false;
                }
                let alt_set: BTreeSet<&str> = alt.premises.iter().map(String::as_str).collect();
                let mutual =
                    can_derive_premises(&alt_set, &cand.premises, conclusion, &unique, &dropped);
                if !mutual {
                    return true;
                }
                // Deterministic tie-break when mutually derivable: keep fewer premises, then existing, then smaller key.
                if alt.premises.len() != cand.premises.len() {
                    return alt.premises.len() < cand.premises.len();
                }
                match (alt.existing_id.is_some(), cand.existing_id.is_some()) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => alt.key < cand.key,
                }
            });
            if covered {
                dropped.insert(cand.key.clone());
            }
        }
    }

    dropped
}

fn can_derive_premises(
    start: &BTreeSet<&str>,
    wanted: &[String],
    forbidden_conclusion: &str,
    all_chains: &[ResolvedChainCandidate],
    dropped: &BTreeSet<String>,
) -> bool {
    if wanted.iter().all(|w| start.contains(w.as_str())) {
        return true;
    }
    let mut reachable: BTreeSet<&str> = start.clone();
    loop {
        let mut progressed = false;
        for chain in all_chains {
            if dropped.contains(&chain.key)
                || chain.conclusion == forbidden_conclusion
                || reachable.contains(chain.conclusion.as_str())
            {
                continue;
            }
            if chain.premises.iter().all(|p| reachable.contains(p.as_str())) {
                reachable.insert(chain.conclusion.as_str());
                progressed = true;
                if wanted.iter().all(|w| reachable.contains(w.as_str())) {
                    return true;
                }
            }
        }
        if !progressed {
            return false;
        }
    }
}

/// Pure deterministic merger: sole writer for extraction findings and coverage checkpoints.
pub fn merge_extracted_findings(
    store: &mut Store,
    session_id: &str,
    session_title: &str,
    findings: &SessionFindings,
    audit_links: &[AuditLink],
    covered_messages: &[(String, String, usize)],
) -> Result<ExtractionReport, StoreError> {
    let existing_ids = store.existing_proposition_ids()?;
    let existing_chains = store.list_chains()?;
    let link_map: BTreeMap<&str, &str> = audit_links
        .iter()
        .map(|l| (l.id.as_str(), l.link_to.as_str()))
        .collect();

    let mut local_to_global: BTreeMap<String, String> = BTreeMap::new();
    let mut live_ids = existing_ids.clone();
    let mut report = ExtractionReport::default();
    let now = now_iso();

    store.transaction(|tx| {
        upsert_source_conn(
            tx,
            &SourceRecord {
                id: session_id.to_owned(),
                kind: SourceKind::Chat,
                label: session_title.to_owned(),
                path: None,
                created_at: now.clone(),
            },
        )?;

        for prop in &findings.propositions {
            let id = prop.id.trim();
            let name = prop.name.trim();
            let statement = prop.statement.trim();
            if id.is_empty()
                || name.is_empty()
                || statement.is_empty()
                || is_disallowed_meta_proposition(name, statement)
                || local_to_global.contains_key(id)
            {
                continue;
            }
            let target_id = link_map
                .get(id)
                .copied()
                .filter(|existing| existing_ids.contains(*existing));

            let canonical_id = match target_id {
                Some(existing) => {
                    report.propositions_linked += 1;
                    existing.to_owned()
                }
                None => {
                    let minted = format!("n_{}", &Uuid::new_v4().simple().to_string()[..12]);
                    report.propositions_created += 1;
                    minted
                }
            };

            let mut aliases = prop.aliases.clone();
            if target_id.is_some() {
                aliases.push(statement.to_owned());
            }

            let prov = vec![ProvenancePoint {
                source_id: session_id.to_owned(),
                message_id: prop.message_id.clone(),
            }];
            upsert_proposition_conn(tx, &canonical_id, name, statement, &aliases, &prov, &now)?;
            local_to_global.insert(id.to_owned(), canonical_id.clone());
            live_ids.insert(canonical_id);
        }

        // Resolve batch chains and collect alongside existing chains for redundancy simplification.
        let mut all_candidates: Vec<ResolvedChainCandidate> = existing_chains
            .iter()
            .filter(|c| !c.premises.is_empty())
            .map(|c| ResolvedChainCandidate {
                key: c.chain_key.clone(),
                existing_id: Some(c.id.clone()),
                premises: c.premises.clone(),
                conclusion: c.conclusion_id.clone(),
            })
            .collect();

        let mut batch_resolved: Vec<ResolvedChainCandidate> = Vec::new();
        let mut seen_batch_keys: BTreeSet<String> = BTreeSet::new();

        for chain in &findings.chains {
            let Some(conclusion) = resolve_id(&chain.conclusion, &local_to_global, &live_ids)
            else {
                report.chains_skipped += 1;
                continue;
            };
            let mut seen = BTreeSet::new();
            let mut premises = Vec::new();
            for p in &chain.premises {
                if let Some(resolved) = resolve_id(p, &local_to_global, &live_ids)
                    && resolved != conclusion
                    && seen.insert(resolved.clone())
                {
                    premises.push(resolved);
                }
            }
            if premises.is_empty() {
                report.chains_skipped += 1;
                continue;
            }
            let key = canonical_chain_key(&premises, &conclusion);
            if !seen_batch_keys.insert(key.clone()) {
                report.chains_skipped += 1;
                continue;
            }
            let cand = ResolvedChainCandidate {
                key,
                existing_id: None,
                premises,
                conclusion,
            };
            all_candidates.push(cand.clone());
            batch_resolved.push(cand);
        }

        let dropped_keys = simplify_resolved_chains(&all_candidates);

        // Remove any previously stored chain superseded by a closer derivation in this batch.
        for existing in &existing_chains {
            if dropped_keys.contains(&existing.chain_key) {
                tx.execute("DELETE FROM chains WHERE id = ?1", params![existing.id])?;
                tx.execute(
                    "DELETE FROM provenance WHERE entity_kind = 'chain' AND entity_id = ?1",
                    params![existing.id],
                )?;
            }
        }

        let chain_prov = vec![ProvenancePoint {
            source_id: session_id.to_owned(),
            message_id: String::new(),
        }];
        for cand in batch_resolved {
            if dropped_keys.contains(&cand.key) {
                report.chains_skipped += 1;
                continue;
            }
            let chain_id = format!("arg_{}", &Uuid::new_v4().simple().to_string()[..12]);
            let inserted = upsert_chain_conn(
                tx,
                &chain_id,
                &cand.premises,
                &cand.conclusion,
                &chain_prov,
                &now,
            )?;
            if inserted {
                report.chains_created += 1;
            }
        }

        for (msg_id, fp, tokens) in covered_messages {
            record_extraction_coverage_conn(tx, session_id, msg_id, fp, *tokens)?;
            report.messages_covered += 1;
        }
        Ok(())
    })?;

    Ok(report)
}

fn resolve_id(
    raw: &str,
    local_map: &BTreeMap<String, String>,
    live_ids: &BTreeSet<String>,
) -> Option<String> {
    if let Some(mapped) = local_map.get(raw) {
        return Some(mapped.clone());
    }
    if live_ids.contains(raw) {
        return Some(raw.to_owned());
    }
    None
}

fn extract_text_from_payload(payload_json: &str) -> String {
    serde_json::from_str::<Value>(payload_json)
        .ok()
        .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

fn log_extract_run(
    trace: Option<&Arc<TraceLogger>>,
    uncovered_tokens: usize,
    stage: &str,
    report: Option<&ExtractionReport>,
    error: Option<&str>,
) {
    if let Some(tr) = trace {
        tr.log(
            None,
            0,
            "extract_run",
            json!({
                "uncovered_tokens": uncovered_tokens,
                "stage": stage,
                "created_propositions": report.map_or(0, |r| r.propositions_created),
                "linked_propositions": report.map_or(0, |r| r.propositions_linked),
                "created_chains": report.map_or(0, |r| r.chains_created),
                "error": error,
            }),
        );
    }
}

/// Runs single-flight extraction via `omp --mode rpc --model @smol --no-session --no-tools`
/// when uncovered tutor prose reaches `min_tokens`:
/// Extractor (digest-aware) -> Auditor (FTS5 candidates) -> deterministic Rust Merger.
pub fn extract_with_omp_smol(
    cfg: &Config,
    store: &mut Store,
    session_id: &str,
    min_tokens: usize,
) -> Result<Option<ExtractionReport>, Box<dyn std::error::Error>> {
    extract_with_omp_smol_traced(cfg, store, session_id, min_tokens, None)
}

/// Same as [`extract_with_omp_smol`], optionally recording `omp_spawn`/`rpc_*` and `extract_run`
/// records into `trace`.
pub fn extract_with_omp_smol_traced(
    cfg: &Config,
    store: &mut Store,
    session_id: &str,
    min_tokens: usize,
    trace: Option<Arc<TraceLogger>>,
) -> Result<Option<ExtractionReport>, Box<dyn std::error::Error>> {
    let Some(omp_bin) = cfg.omp_bin.clone() else {
        return Ok(None);
    };
    let Some(session) = store.get_session(session_id)? else {
        return Ok(None);
    };
    let uncovered = store.uncovered_assistant_messages(session_id)?;
    let mut covered_meta = Vec::new();
    let mut batch_message_ids = BTreeSet::new();
    let mut total_tokens = 0usize;
    let mut passages = String::new();

    for msg in &uncovered {
        let text = extract_text_from_payload(&msg.payload_json);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens = estimate_tokens(trimmed);
        total_tokens += tokens;
        covered_meta.push((msg.id.clone(), fingerprint_text(trimmed), tokens));
        batch_message_ids.insert(msg.id.clone());
        passages.push_str(&format!("TEACHER [{}] {}\n\n", msg.id, trimmed));
    }

    if total_tokens < min_tokens || covered_meta.is_empty() {
        return Ok(None);
    }

    let existing_ids = store.existing_proposition_ids()?;
    let graph_so_far = build_graph_so_far_digest(store, session_id)?;
    let extractor_prompt = if graph_so_far.is_empty() {
        format!(
            "Extract core true propositions and entailment chains from the following tutor passages:\n\n{passages}"
        )
    } else {
        format!(
            "{graph_so_far}\n\nExtract NEW core true propositions and entailment chains from the following tutor passages:\n\n{passages}"
        )
    };

    // Stage 1: Extractor (`--model @smol`)
    log_extract_run(trace.as_ref(), total_tokens, "extractor_start", None, None);
    let mut extractor_rpc = OmpRpc::spawn_traced(
        &OmpLaunchOptions {
            omp_bin: omp_bin.clone(),
            cwd: None,
            system_prompt: extractor_system_prompt().into(),
            session_dir: None,
            model: None,
            thinking: None,
            smol: true,
            continue_session: false,
            no_session: true,
        },
        || {},
        trace.clone(),
    )?;
    extractor_rpc.set_host_tools(&[submit_findings_tool_def()]);
    extractor_rpc.set_event_filter();
    let findings = match run_extractor_stage(
        &mut extractor_rpc,
        &extractor_prompt,
        &batch_message_ids,
        &existing_ids,
        STAGE_TIMEOUT,
    ) {
        Ok(f) => f,
        Err(err) => {
            log_extract_run(
                trace.as_ref(),
                total_tokens,
                "extractor_error",
                None,
                Some(&err),
            );
            return Err(Box::new(std::io::Error::other(err)));
        }
    };
    drop(extractor_rpc);

    // Stage 2: Auditor (`--model @smol`) over SQLite FTS5 candidates
    let candidates = find_fts_candidates(
        store,
        &findings.propositions,
        DEFAULT_AUDITOR_CANDIDATES_PER_PROP,
    )?;
    let audit_links = if candidates.is_empty() {
        Vec::new()
    } else {
        log_extract_run(trace.as_ref(), total_tokens, "auditor_start", None, None);
        let mut auditor_rpc = OmpRpc::spawn_traced(
            &OmpLaunchOptions {
                omp_bin,
                cwd: None,
                system_prompt: auditor_system_prompt().into(),
                session_dir: None,
                model: None,
                thinking: None,
                smol: true,
                continue_session: false,
                no_session: true,
            },
            || {},
            trace.clone(),
        )?;
        auditor_rpc.set_host_tools(&[submit_audit_tool_def()]);
        auditor_rpc.set_event_filter();
        let links = match run_auditor_stage(
            &mut auditor_rpc,
            &findings.propositions,
            &candidates,
            STAGE_TIMEOUT,
        ) {
            Ok(links) => links,
            Err(err) => {
                log_extract_run(
                    trace.as_ref(),
                    total_tokens,
                    "auditor_error",
                    None,
                    Some(&err),
                );
                return Err(Box::new(std::io::Error::other(err)));
            }
        };
        drop(auditor_rpc);
        links
    };

    // Stage 3: Deterministic Rust Merger (atomic transaction + extraction_coverage)
    let report = match merge_extracted_findings(
        store,
        session_id,
        &session.title,
        &findings,
        &audit_links,
        &covered_meta,
    ) {
        Ok(r) => r,
        Err(err) => {
            let msg = err.to_string();
            log_extract_run(
                trace.as_ref(),
                total_tokens,
                "merge_error",
                None,
                Some(&msg),
            );
            return Err(Box::new(err));
        }
    };
    log_extract_run(trace.as_ref(), total_tokens, "merged", Some(&report), None);
    Ok(Some(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_proposition_filter_blocks_mastery_score_error_and_allows_domain_terms() {
        assert!(is_disallowed_meta_proposition(
            "Learner Mastery",
            "The learner understands TCP congestion control."
        ));
        assert!(is_disallowed_meta_proposition(
            "Quiz Score",
            "Quiz score was 80%."
        ));
        assert!(is_disallowed_meta_proposition(
            "Misconception: Streams",
            "The student confused streams with packets."
        ));
        assert!(is_disallowed_meta_proposition(
            "Öğrenci Hatası",
            "Öğrenci TCP ve UDP'yi karıştırdı."
        ));

        // Real domain propositions containing "error" or "score" must NOT be blocked
        assert!(!is_disallowed_meta_proposition(
            "Standard Error",
            "The standard error of the sample mean equals sigma divided by sqrt(n)."
        ));
        assert!(!is_disallowed_meta_proposition(
            "F1 Score",
            "The F1 score is the harmonic mean of precision and recall."
        ));
        assert!(!is_disallowed_meta_proposition(
            "Type I Error",
            "A Type I error rejects a true null hypothesis."
        ));
    }
}
