use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agent::AgentBackend;
use crate::agent::omp_rpc::{OmpEvent, OmpLaunchOptions, OmpRpc};
use crate::config::Config;
use crate::store::{
    ProvenancePoint, SourceKind, SourceRecord, Store, StoreError, now_iso,
    record_extraction_coverage_conn, upsert_chain_conn, upsert_proposition_conn, upsert_source_conn,
};

pub const DEFAULT_EXTRACTION_CHUNK_TOKENS: usize = 4096;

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

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ExtractionReport {
    pub propositions_created: usize,
    pub propositions_linked: usize,
    pub chains_created: usize,
    pub chains_skipped: usize,
    pub messages_covered: usize,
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
            let name = prop.name.trim();
            let statement = prop.statement.trim();
            if name.is_empty() || statement.is_empty() {
                continue;
            }
            let target_id = link_map
                .get(prop.id.as_str())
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
            local_to_global.insert(prop.id.clone(), canonical_id.clone());
            live_ids.insert(canonical_id);
        }

        let chain_prov = vec![ProvenancePoint {
            source_id: session_id.to_owned(),
            message_id: String::new(),
        }];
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
            let chain_id = format!("arg_{}", &Uuid::new_v4().simple().to_string()[..12]);
            let inserted = upsert_chain_conn(tx, &chain_id, &premises, &conclusion, &chain_prov, &now)?;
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

fn submit_findings_tool_def() -> Value {
    json!({
        "name": "submit_findings",
        "description": "Submit extracted true propositions and reasoning chains.",
        "parameters": {
            "type": "object",
            "properties": {
                "propositions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "name": { "type": "string" },
                            "statement": { "type": "string" },
                            "aliases": { "type": "array", "items": { "type": "string" } },
                            "messageId": { "type": "string" }
                        },
                        "required": ["id", "name", "statement"]
                    }
                },
                "chains": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "premises": { "type": "array", "items": { "type": "string" } },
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

fn extraction_system_prompt() -> &'static str {
    "You extract a minimal knowledge graph from tutor prose.
Output only true, self-contained propositions (no mastery scores, opinions, or learner mistakes) and valid reasoning chains connecting premise IDs to conclusion IDs.
Call `submit_findings` once with your result."
}

/// Runs single-flight extraction via `omp --mode rpc --smol --no-session --no-tools`
/// when uncovered tutor prose reaches `min_tokens`.
pub fn extract_with_omp_smol(
    cfg: &Config,
    store: &mut Store,
    session_id: &str,
    min_tokens: usize,
) -> Result<Option<ExtractionReport>, Box<dyn std::error::Error>> {
    let Some(omp_bin) = cfg.omp_bin.clone() else {
        return Ok(None);
    };
    let Some(session) = store.get_session(session_id)? else {
        return Ok(None);
    };
    let uncovered = store.uncovered_assistant_messages(session_id)?;
    let mut covered_meta = Vec::new();
    let mut total_tokens = 0usize;
    let mut digest = String::new();

    for msg in &uncovered {
        let text = extract_text_from_payload(&msg.payload_json);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens = estimate_tokens(trimmed);
        total_tokens += tokens;
        covered_meta.push((msg.id.clone(), fingerprint_text(trimmed), tokens));
        digest.push_str(&format!("TEACHER [{}] {}\n\n", msg.id, trimmed));
    }

    if total_tokens < min_tokens || covered_meta.is_empty() {
        return Ok(None);
    }

    let mut rpc = OmpRpc::spawn(
        &OmpLaunchOptions {
            omp_bin,
            cwd: None,
            system_prompt: extraction_system_prompt().into(),
            session_dir: None,
            model: None,
            thinking: None,
            smol: true,
            continue_session: false,
            no_session: true,
        },
        || {},
    )?;
    rpc.set_host_tools(&[submit_findings_tool_def()]);
    rpc.set_event_filter();
    rpc.send_prompt(&format!(
        "Extract propositions and reasoning chains from the following tutor passages:\n\n{digest}"
    ));

    let mut findings: Option<SessionFindings> = None;
    while let Ok(ev) = rpc.receiver().recv_timeout(Duration::from_secs(60)) {
        match ev {
            OmpEvent::HostToolCall {
                id,
                name,
                arguments,
            } if name == "submit_findings" => {
                match serde_json::from_value::<SessionFindings>(arguments) {
                    Ok(parsed) => {
                        rpc.send_host_tool_result(&id, "Findings recorded.", &json!({"ok": true}), false);
                        findings = Some(parsed);
                    }
                    Err(err) => {
                        rpc.send_host_tool_result(
                            &id,
                            &format!("Invalid findings payload: {err}"),
                            &json!({"ok": false}),
                            true,
                        );
                    }
                }
            }
            OmpEvent::AgentEnd | OmpEvent::Ended(_) => break,
            _ => {}
        }
    }

    let Some(findings) = findings else {
        return Ok(None);
    };

    // Lightweight exact-statement dedup against existing propositions via FTS5.
    let mut audit_links = Vec::new();
    let existing = store.list_propositions()?;
    for prop in &findings.propositions {
        let stmt_norm = prop.statement.trim().to_ascii_lowercase();
        if let Some(hit) = existing.iter().find(|e| {
            e.statement.trim().to_ascii_lowercase() == stmt_norm
                || e.aliases
                    .iter()
                    .any(|a| a.trim().to_ascii_lowercase() == stmt_norm)
        }) {
            audit_links.push(AuditLink {
                id: prop.id.clone(),
                link_to: hit.id.clone(),
            });
        }
    }

    let report = merge_extracted_findings(
        store,
        session_id,
        &session.title,
        &findings,
        &audit_links,
        &covered_meta,
    )?;
    Ok(Some(report))
}
