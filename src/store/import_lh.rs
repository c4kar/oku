use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    ProvenancePoint, SourceKind, SourceRecord, Store, StoreError, canonical_chain_key, now_iso,
    upsert_chain_conn, upsert_proposition_conn, upsert_source_conn,
};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    pub propositions_imported: usize,
    pub propositions_merged: usize,
    pub chains_imported: usize,
    pub chains_merged: usize,
    pub chains_dropped_dangling: usize,
    pub chains_dropped_self_or_empty: usize,
    pub malformed_lines: usize,
    pub sources_imported: usize,
}

#[derive(Debug, Deserialize)]
struct LhFormat {
    version: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LhProvenance {
    chat_id: String,
    #[serde(default)]
    message_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LhNode {
    id: String,
    name: String,
    statement: String,
    #[serde(default)]
    aliases: Vec<String>,
    created_at: String,
    #[serde(default)]
    provenance: Vec<LhProvenance>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LhChain {
    id: String,
    premises: Vec<String>,
    conclusion: String,
    created_at: String,
    #[serde(default)]
    provenance: Vec<LhProvenance>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LhNotesSource {
    file_path: String,
    imported_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LhChatMeta {
    id: Option<String>,
    title: Option<String>,
    created_at: Option<String>,
}

struct MergedNode {
    id: String,
    name: String,
    statement: String,
    aliases: Vec<String>,
    alias_set: BTreeSet<String>,
    created_at: String,
    provenance: Vec<ProvenancePoint>,
    prov_set: BTreeSet<(String, String)>,
}

struct MergedChain {
    id: String,
    premises: Vec<String>,
    conclusion: String,
    created_at: String,
    provenance: Vec<ProvenancePoint>,
    prov_set: BTreeSet<(String, String)>,
}

pub fn import_learnharness(store: &mut Store, lh_dir: &Path) -> Result<ImportReport, StoreError> {
    let (graph_dir, data_root) = resolve_dirs(lh_dir);
    let nodes_path = graph_dir.join("nodes.jsonl");
    let chains_path = graph_dir.join("chains.jsonl");

    if !nodes_path.is_file() {
        return Err(StoreError::MissingImportFile(nodes_path.display().to_string()));
    }
    if !chains_path.is_file() {
        return Err(StoreError::MissingImportFile(chains_path.display().to_string()));
    }

    check_format_version(&graph_dir.join("format.json"))?;

    let mut report = ImportReport::default();
    let mut nodes: BTreeMap<String, MergedNode> = BTreeMap::new();

    // First line per id defines canonical name, statement, createdAt; later lines merge aliases/provenance.
    for line in fs::read_to_string(&nodes_path)?.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(raw) = serde_json::from_str::<LhNode>(trimmed) else {
            report.malformed_lines += 1;
            continue;
        };
        if raw.id.trim().is_empty() || raw.name.trim().is_empty() {
            report.malformed_lines += 1;
            continue;
        }
        let entry = nodes.entry(raw.id.clone()).or_insert_with(|| MergedNode {
            id: raw.id.clone(),
            name: raw.name.clone(),
            statement: raw.statement.clone(),
            aliases: Vec::new(),
            alias_set: BTreeSet::new(),
            created_at: raw.created_at.clone(),
            provenance: Vec::new(),
            prov_set: BTreeSet::new(),
        });
        if raw.statement != entry.statement {
            push_unique_alias(&mut entry.aliases, &mut entry.alias_set, &raw.statement);
        }
        for alias in &raw.aliases {
            push_unique_alias(&mut entry.aliases, &mut entry.alias_set, alias);
        }
        for pv in raw.provenance {
            push_unique_prov(&mut entry.provenance, &mut entry.prov_set, pv);
        }
    }

    let mut chains: BTreeMap<String, MergedChain> = BTreeMap::new();
    for line in fs::read_to_string(&chains_path)?.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(raw) = serde_json::from_str::<LhChain>(trimmed) else {
            report.malformed_lines += 1;
            continue;
        };
        let mut prem_set = BTreeSet::new();
        let mut premises = Vec::new();
        for p in raw.premises {
            if p == raw.conclusion {
                continue;
            }
            if prem_set.insert(p.clone()) {
                premises.push(p);
            }
        }
        if premises.is_empty() {
            report.chains_dropped_self_or_empty += 1;
            continue;
        }
        if !nodes.contains_key(&raw.conclusion) || premises.iter().any(|p| !nodes.contains_key(p)) {
            report.chains_dropped_dangling += 1;
            continue;
        }
        let key = canonical_chain_key(&premises, &raw.conclusion);
        let entry = chains.entry(key).or_insert_with(|| MergedChain {
            id: raw.id.clone(),
            premises,
            conclusion: raw.conclusion.clone(),
            created_at: raw.created_at.clone(),
            provenance: Vec::new(),
            prov_set: BTreeSet::new(),
        });
        for pv in raw.provenance {
            push_unique_prov(&mut entry.provenance, &mut entry.prov_set, pv);
        }
    }

    let sources = collect_optional_sources(&graph_dir, data_root.as_deref());

    store.transaction(|tx| {
        for src in &sources {
            upsert_source_conn(tx, src)?;
            report.sources_imported += 1;
        }
        for node in nodes.values() {
            let inserted = upsert_proposition_conn(
                tx,
                &node.id,
                &node.name,
                &node.statement,
                &node.aliases,
                &node.provenance,
                &node.created_at,
            )?;
            if inserted {
                report.propositions_imported += 1;
            } else {
                report.propositions_merged += 1;
            }
        }
        for ch in chains.values() {
            let inserted = upsert_chain_conn(
                tx,
                &ch.id,
                &ch.premises,
                &ch.conclusion,
                &ch.provenance,
                &ch.created_at,
            )?;
            if inserted {
                report.chains_imported += 1;
            } else {
                report.chains_merged += 1;
            }
        }
        Ok(())
    })?;

    Ok(report)
}

fn resolve_dirs(lh_dir: &Path) -> (PathBuf, Option<PathBuf>) {
    let nested = lh_dir.join("graph");
    if nested.join("nodes.jsonl").is_file() {
        (nested, Some(lh_dir.to_path_buf()))
    } else {
        let parent = lh_dir
            .file_name()
            .filter(|n| *n == "graph")
            .and_then(|_| lh_dir.parent().map(Path::to_path_buf));
        (lh_dir.to_path_buf(), parent)
    }
}

fn check_format_version(path: &Path) -> Result<(), StoreError> {
    if !path.is_file() {
        return Ok(());
    }
    let text = fs::read_to_string(path)?;
    if let Ok(fmt) = serde_json::from_str::<LhFormat>(&text)
        && let Some(v) = fmt.version
        && v > 1
    {
        return Err(StoreError::UnsupportedFormatVersion(v));
    }
    Ok(())
}

fn push_unique_alias(out: &mut Vec<String>, seen: &mut BTreeSet<String>, value: &str) {
    let trimmed = value.trim();
    if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
        out.push(trimmed.to_owned());
    }
}

fn push_unique_prov(
    out: &mut Vec<ProvenancePoint>,
    seen: &mut BTreeSet<(String, String)>,
    pv: LhProvenance,
) {
    if pv.chat_id.trim().is_empty() {
        return;
    }
    let key = (pv.chat_id.clone(), pv.message_id.clone());
    if seen.insert(key) {
        out.push(ProvenancePoint {
            source_id: pv.chat_id,
            message_id: pv.message_id,
        });
    }
}

fn collect_optional_sources(graph_dir: &Path, data_root: Option<&Path>) -> Vec<SourceRecord> {
    let mut out = Vec::new();
    let sources_json = graph_dir.join("sources.json");
    if let Ok(text) = fs::read_to_string(sources_json)
        && let Ok(map) = serde_json::from_str::<BTreeMap<String, LhNotesSource>>(&text)
    {
        for (id, src) in map {
            let label = Path::new(&src.file_path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| src.file_path.clone());
            out.push(SourceRecord {
                id,
                kind: SourceKind::File,
                label,
                path: Some(src.file_path),
                created_at: src.imported_at,
            });
        }
    }

    if let Some(root) = data_root {
        let chats_dir = root.join("chats");
        if let Ok(entries) = fs::read_dir(chats_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(text) = fs::read_to_string(&path)
                    && let Ok(meta) = serde_json::from_str::<LhChatMeta>(&text)
                {
                    let Some(id) = meta.id.or_else(|| {
                        path.file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                    }) else {
                        continue;
                    };
                    out.push(SourceRecord {
                        id: id.clone(),
                        kind: SourceKind::LhImport,
                        label: meta.title.unwrap_or(id),
                        path: Some(path.display().to_string()),
                        created_at: meta.created_at.unwrap_or_else(now_iso),
                    });
                }
            }
        }
    }
    out
}
