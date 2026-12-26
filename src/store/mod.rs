pub mod export;
pub mod import_lh;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MIN_CLUSTER_SIZE: usize = 3;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported LearnHarness graph format version: {0} (max supported: 1)")]
    UnsupportedFormatVersion(i64),
    #[error("invalid LearnHarness graph directory: missing {0}")]
    MissingImportFile(String),
    #[error("invalid chain: {0}")]
    InvalidChain(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Teach,
    Practice,
}

impl SessionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Teach => "teach",
            Self::Practice => "practice",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "practice" => Self::Practice,
            _ => Self::Teach,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Probe,
    Plan,
    Teach,
    Practice,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Plan => "plan",
            Self::Teach => "teach",
            Self::Practice => "practice",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "plan" => Self::Plan,
            "teach" => Self::Teach,
            "practice" => Self::Practice,
            _ => Self::Probe,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mechanics {
    Mc,
    Explain,
}

impl Mechanics {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mc => "mc",
            Self::Explain => "explain",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "explain" => Self::Explain,
            _ => Self::Mc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Chat,
    File,
    LhImport,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::File => "file",
            Self::LhImport => "lh_import",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "file" => Self::File,
            "lh_import" => Self::LhImport,
            _ => Self::Chat,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub kind: SessionKind,
    pub title: String,
    pub phase: Phase,
    pub mechanics: Mechanics,
    pub plan_json: Option<String>,
    pub omp_session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageRecord {
    pub id: String,
    pub session_id: String,
    pub seq: i64,
    pub role: String,
    pub kind: String,
    pub payload_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenancePoint {
    pub source_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proposition {
    pub id: String,
    pub name: String,
    pub statement: String,
    pub aliases: Vec<String>,
    pub provenance: Vec<ProvenancePoint>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chain {
    pub id: String,
    pub premises: Vec<String>,
    pub conclusion_id: String,
    pub chain_key: String,
    pub provenance: Vec<ProvenancePoint>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: String,
    pub kind: SourceKind,
    pub label: String,
    pub path: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BirthSourceSummary {
    pub source_id: String,
    pub label: String,
    pub kind: SourceKind,
    pub proposition_count: usize,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedEdge {
    pub from: String,
    pub to: String,
    pub chain_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedImplication {
    pub id: String,
    pub premises: Vec<String>,
    pub conclusion_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cluster {
    pub source_id: String,
    pub proposition_ids: Vec<String>,
    pub implication_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerivedGraphView {
    pub propositions: Vec<Proposition>,
    pub implications: Vec<DerivedImplication>,
    pub edges: Vec<DerivedEdge>,
    pub clusters: Vec<Cluster>,
    pub dropped_dangling_chains: usize,
}

pub fn now_iso() -> String {
    Timestamp::now().to_string()
}

pub fn canonical_chain_key(premises: &[String], conclusion_id: &str) -> String {
    let mut sorted: Vec<&str> = premises.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    format!("{}>{}", sorted.join("+"), conclusion_id)
}

pub fn sanitize_fts_query(raw: &str) -> String {
    raw.split_whitespace()
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    pub fn journal_mode(&self) -> Result<String, StoreError> {
        let mode: String = self
            .conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode)
    }

    fn migrate(&self) -> Result<(), StoreError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL CHECK(kind IN ('teach','practice')),
                title TEXT NOT NULL,
                phase TEXT NOT NULL,
                mechanics TEXT NOT NULL CHECK(mechanics IN ('mc','explain')),
                plan_json TEXT,
                omp_session_id TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq INTEGER NOT NULL,
                role TEXT NOT NULL,
                kind TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                UNIQUE(session_id, seq)
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                content,
                session_id UNINDEXED,
                message_id UNINDEXED
            );

            CREATE TABLE IF NOT EXISTS sources (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL CHECK(kind IN ('chat','file','lh_import')),
                label TEXT NOT NULL,
                path TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS propositions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                statement TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS propositions_fts USING fts5(
                name,
                statement,
                aliases,
                proposition_id UNINDEXED
            );

            CREATE TABLE IF NOT EXISTS proposition_aliases (
                proposition_id TEXT NOT NULL REFERENCES propositions(id) ON DELETE CASCADE,
                alias TEXT NOT NULL,
                PRIMARY KEY(proposition_id, alias)
            );

            CREATE TABLE IF NOT EXISTS chains (
                id TEXT PRIMARY KEY,
                conclusion_id TEXT NOT NULL REFERENCES propositions(id) ON DELETE CASCADE,
                chain_key TEXT UNIQUE NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chain_premises (
                chain_id TEXT NOT NULL REFERENCES chains(id) ON DELETE CASCADE,
                premise_id TEXT NOT NULL REFERENCES propositions(id) ON DELETE CASCADE,
                PRIMARY KEY(chain_id, premise_id)
            );

            CREATE TABLE IF NOT EXISTS provenance (
                entity_kind TEXT NOT NULL CHECK(entity_kind IN ('prop','chain')),
                entity_id TEXT NOT NULL,
                source_id TEXT NOT NULL,
                message_id TEXT NOT NULL,
                ord INTEGER NOT NULL,
                PRIMARY KEY(entity_kind, entity_id, source_id, message_id)
            );

            CREATE INDEX IF NOT EXISTS idx_provenance_entity
                ON provenance(entity_kind, entity_id, ord);
            CREATE INDEX IF NOT EXISTS idx_provenance_source
                ON provenance(entity_kind, source_id);

            CREATE TABLE IF NOT EXISTS extraction_coverage (
                session_id TEXT NOT NULL,
                message_id TEXT NOT NULL,
                fingerprint TEXT NOT NULL,
                tokens INTEGER NOT NULL,
                folded_at TEXT NOT NULL,
                PRIMARY KEY(session_id, message_id)
            );",
        )?;
        Ok(())
    }

    pub fn create_session(
        &self,
        id: &str,
        kind: SessionKind,
        title: &str,
        mechanics: Mechanics,
    ) -> Result<Session, StoreError> {
        let now = now_iso();
        let phase = match kind {
            SessionKind::Teach => Phase::Probe,
            SessionKind::Practice => Phase::Practice,
        };
        self.conn.execute(
            "INSERT INTO sessions (id, kind, title, phase, mechanics, plan_json, omp_session_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, ?6)",
            params![id, kind.as_str(), title, phase.as_str(), mechanics.as_str(), now],
        )?;
        Ok(Session {
            id: id.to_owned(),
            kind,
            title: title.to_owned(),
            phase,
            mechanics,
            plan_json: None,
            omp_session_id: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn get_session(&self, id: &str) -> Result<Option<Session>, StoreError> {
        self.conn
            .query_row(
                "SELECT id, kind, title, phase, mechanics, plan_json, omp_session_id, created_at, updated_at
                 FROM sessions WHERE id = ?1",
                params![id],
                row_to_session,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, phase, mechanics, plan_json, omp_session_id, created_at, updated_at
             FROM sessions ORDER BY updated_at DESC, created_at DESC",
        )?;
        let rows = stmt
            .query_map([], row_to_session)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn update_session_phase_and_plan(
        &self,
        id: &str,
        phase: Phase,
        plan_json: Option<&str>,
    ) -> Result<(), StoreError> {
        let now = now_iso();
        self.conn.execute(
            "UPDATE sessions SET phase = ?1, plan_json = ?2, updated_at = ?3 WHERE id = ?4",
            params![phase.as_str(), plan_json, now, id],
        )?;
        Ok(())
    }

    pub fn append_message(
        &self,
        id: &str,
        session_id: &str,
        role: &str,
        kind: &str,
        payload_json: &str,
        searchable_text: &str,
    ) -> Result<MessageRecord, StoreError> {
        let now = now_iso();
        let next_seq: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO messages (id, session_id, seq, role, kind, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, session_id, next_seq, role, kind, payload_json, now],
        )?;
        if !searchable_text.trim().is_empty() {
            self.conn.execute(
                "INSERT INTO messages_fts (content, session_id, message_id) VALUES (?1, ?2, ?3)",
                params![searchable_text, session_id, id],
            )?;
        }
        self.conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        Ok(MessageRecord {
            id: id.to_owned(),
            session_id: session_id.to_owned(),
            seq: next_seq,
            role: role.to_owned(),
            kind: kind.to_owned(),
            payload_json: payload_json.to_owned(),
            created_at: now,
        })
    }

    pub fn list_messages(&self, session_id: &str) -> Result<Vec<MessageRecord>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, seq, role, kind, payload_json, created_at
             FROM messages WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![session_id], |row| {
                Ok(MessageRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    seq: row.get(2)?,
                    role: row.get(3)?,
                    kind: row.get(4)?,
                    payload_json: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn search_messages_fts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, String)>, StoreError> {
        let safe = sanitize_fts_query(query);
        if safe.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT session_id, message_id, snippet(messages_fts, 0, '[', ']', '…', 12)
             FROM messages_fts WHERE messages_fts MATCH ?1 LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![safe, limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn upsert_source(&self, source: &SourceRecord) -> Result<(), StoreError> {
        upsert_source_conn(&self.conn, source)
    }

    pub fn upsert_proposition(
        &self,
        id: &str,
        name: &str,
        statement: &str,
        aliases: &[String],
        provenance: &[ProvenancePoint],
        created_at: &str,
    ) -> Result<bool, StoreError> {
        upsert_proposition_conn(&self.conn, id, name, statement, aliases, provenance, created_at)
    }

    pub fn upsert_chain(
        &self,
        id: &str,
        premises: &[String],
        conclusion_id: &str,
        provenance: &[ProvenancePoint],
        created_at: &str,
    ) -> Result<bool, StoreError> {
        upsert_chain_conn(&self.conn, id, premises, conclusion_id, provenance, created_at)
    }

    pub fn list_propositions(&self) -> Result<Vec<Proposition>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, statement, created_at FROM propositions ORDER BY created_at ASC, id ASC",
        )?;
        let base_rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let aliases_map = load_aliases_map(&self.conn)?;
        let prov_map = load_provenance_map(&self.conn, "prop")?;

        Ok(base_rows
            .into_iter()
            .map(|(id, name, statement, created_at)| {
                let aliases = aliases_map.get(&id).cloned().unwrap_or_default();
                let provenance = prov_map.get(&id).cloned().unwrap_or_default();
                Proposition {
                    id,
                    name,
                    statement,
                    aliases,
                    provenance,
                    created_at,
                }
            })
            .collect())
    }

    pub fn list_chains(&self) -> Result<Vec<Chain>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, conclusion_id, chain_key, created_at FROM chains ORDER BY created_at ASC, id ASC",
        )?;
        let base_rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut prem_stmt = self.conn.prepare(
            "SELECT chain_id, premise_id FROM chain_premises ORDER BY chain_id ASC, premise_id ASC",
        )?;
        let mut prem_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in prem_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        {
            let (cid, pid) = row?;
            prem_map.entry(cid).or_default().push(pid);
        }

        let prov_map = load_provenance_map(&self.conn, "chain")?;

        Ok(base_rows
            .into_iter()
            .map(|(id, conclusion_id, chain_key, created_at)| {
                let premises = prem_map.remove(&id).unwrap_or_default();
                let provenance = prov_map.get(&id).cloned().unwrap_or_default();
                Chain {
                    id,
                    premises,
                    conclusion_id,
                    chain_key,
                    provenance,
                    created_at,
                }
            })
            .collect())
    }

    pub fn list_sources(&self) -> Result<Vec<SourceRecord>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, kind, label, path, created_at FROM sources ORDER BY created_at DESC")?;
        let rows = stmt
            .query_map([], |row| {
                let kind_s: String = row.get(1)?;
                Ok(SourceRecord {
                    id: row.get(0)?,
                    kind: SourceKind::parse(&kind_s),
                    label: row.get(2)?,
                    path: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_birth_sources(&self) -> Result<Vec<BirthSourceSummary>, StoreError> {
        let props = self.list_propositions()?;
        let sources: BTreeMap<String, SourceRecord> = self
            .list_sources()?
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();

        let mut counts: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for p in props {
            if let Some(first) = p.provenance.first() {
                let entry = counts
                    .entry(first.source_id.clone())
                    .or_insert_with(|| (0, p.created_at.clone()));
                entry.0 += 1;
                if p.created_at > entry.1 {
                    entry.1 = p.created_at;
                }
            }
        }

        let mut out: Vec<BirthSourceSummary> = counts
            .into_iter()
            .map(|(source_id, (count, latest))| {
                if let Some(src) = sources.get(&source_id) {
                    BirthSourceSummary {
                        source_id,
                        label: src.label.clone(),
                        kind: src.kind,
                        proposition_count: count,
                        created_at: src.created_at.clone(),
                    }
                } else {
                    BirthSourceSummary {
                        label: source_id.clone(),
                        source_id,
                        kind: SourceKind::Chat,
                        proposition_count: count,
                        created_at: latest,
                    }
                }
            })
            .collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(out)
    }

    pub fn list_propositions_by_birth_source(
        &self,
        source_id: &str,
    ) -> Result<Vec<Proposition>, StoreError> {
        Ok(self
            .list_propositions()?
            .into_iter()
            .filter(|p| p.provenance.first().map(|pv| pv.source_id.as_str()) == Some(source_id))
            .collect())
    }

    pub fn search_propositions_fts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<String>, StoreError> {
        let safe = sanitize_fts_query(query);
        if safe.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT proposition_id FROM propositions_fts WHERE propositions_fts MATCH ?1 LIMIT ?2",
        )?;
        let ids = stmt
            .query_map(params![safe, limit as i64], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(ids)
    }

    pub fn uncovered_assistant_messages(
        &self,
        session_id: &str,
    ) -> Result<Vec<MessageRecord>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.session_id, m.seq, m.role, m.kind, m.payload_json, m.created_at
             FROM messages m
             LEFT JOIN extraction_coverage c
               ON c.session_id = m.session_id AND c.message_id = m.id
             WHERE m.session_id = ?1
               AND m.role = 'assistant'
               AND m.kind = 'text'
               AND c.message_id IS NULL
             ORDER BY m.seq ASC",
        )?;
        let rows = stmt
            .query_map(params![session_id], |row| {
                Ok(MessageRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    seq: row.get(2)?,
                    role: row.get(3)?,
                    kind: row.get(4)?,
                    payload_json: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn existing_proposition_ids(&self) -> Result<BTreeSet<String>, StoreError> {
        let mut stmt = self.conn.prepare("SELECT id FROM propositions")?;
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        Ok(ids)
    }

    pub fn derive_graph_view(&self) -> Result<DerivedGraphView, StoreError> {
        let propositions = self.list_propositions()?;
        let chains = self.list_chains()?;

        let live_ids: BTreeSet<&str> = propositions.iter().map(|p| p.id.as_str()).collect();
        let birth_of: BTreeMap<&str, &str> = propositions
            .iter()
            .filter_map(|p| {
                p.provenance
                    .first()
                    .map(|pv| (p.id.as_str(), pv.source_id.as_str()))
            })
            .collect();

        let mut edges = Vec::new();
        let mut implications = Vec::new();
        let mut dropped_dangling_chains = 0usize;

        for ch in &chains {
            if !live_ids.contains(ch.conclusion_id.as_str())
                || ch.premises.is_empty()
                || ch.premises.iter().any(|p| !live_ids.contains(p.as_str()))
            {
                dropped_dangling_chains += 1;
                continue;
            }
            if ch.premises.len() == 1 {
                edges.push(DerivedEdge {
                    from: ch.premises[0].clone(),
                    to: ch.conclusion_id.clone(),
                    chain_id: ch.id.clone(),
                });
            } else {
                implications.push(DerivedImplication {
                    id: ch.id.clone(),
                    premises: ch.premises.clone(),
                    conclusion_id: ch.conclusion_id.clone(),
                });
                for p in &ch.premises {
                    edges.push(DerivedEdge {
                        from: p.clone(),
                        to: ch.id.clone(),
                        chain_id: ch.id.clone(),
                    });
                }
                edges.push(DerivedEdge {
                    from: ch.id.clone(),
                    to: ch.conclusion_id.clone(),
                    chain_id: ch.id.clone(),
                });
            }
        }

        // Birth-session clusters: keep only proposition clusters with >= MIN_CLUSTER_SIZE.
        let mut prop_clusters: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for p in &propositions {
            if let Some(src) = birth_of.get(p.id.as_str()) {
                prop_clusters
                    .entry((*src).to_owned())
                    .or_default()
                    .push(p.id.clone());
            }
        }
        let mut active_clusters: BTreeMap<String, Cluster> = prop_clusters
            .into_iter()
            .filter(|(_, members)| members.len() >= MIN_CLUSTER_SIZE)
            .map(|(source_id, proposition_ids)| {
                (
                    source_id.clone(),
                    Cluster {
                        source_id,
                        proposition_ids,
                        implication_ids: Vec::new(),
                    },
                )
            })
            .collect();

        // Attach derived implication nodes after size filtering by majority premise birth session.
        let chain_birth: BTreeMap<&str, Option<&str>> = chains
            .iter()
            .map(|c| {
                (
                    c.id.as_str(),
                    c.provenance.first().map(|pv| pv.source_id.as_str()),
                )
            })
            .collect();
        for imp in &implications {
            let mut votes: BTreeMap<&str, usize> = BTreeMap::new();
            for p in &imp.premises {
                if let Some(src) = birth_of.get(p.as_str()) {
                    *votes.entry(src).or_insert(0) += 1;
                }
            }
            let winner = votes
                .into_iter()
                .max_by(|(ka, va), (kb, vb)| va.cmp(vb).then_with(|| kb.cmp(ka)))
                .map(|(k, _)| k)
                .or_else(|| chain_birth.get(imp.id.as_str()).copied().flatten());
            if let Some(src) = winner
                && let Some(cluster) = active_clusters.get_mut(src)
            {
                cluster.implication_ids.push(imp.id.clone());
            }
        }

        Ok(DerivedGraphView {
            propositions,
            implications,
            edges,
            clusters: active_clusters.into_values().collect(),
            dropped_dangling_chains,
        })
    }

    pub(crate) fn transaction<F, T>(&mut self, f: F) -> Result<T, StoreError>
    where
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, StoreError>,
    {
        let tx = self.conn.transaction()?;
        let val = f(&tx)?;
        tx.commit()?;
        Ok(val)
    }
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    let kind_s: String = row.get(1)?;
    let phase_s: String = row.get(3)?;
    let mech_s: String = row.get(4)?;
    Ok(Session {
        id: row.get(0)?,
        kind: SessionKind::parse(&kind_s),
        title: row.get(2)?,
        phase: Phase::parse(&phase_s),
        mechanics: Mechanics::parse(&mech_s),
        plan_json: row.get(5)?,
        omp_session_id: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

pub(crate) fn record_extraction_coverage_conn(
    conn: &Connection,
    session_id: &str,
    message_id: &str,
    fingerprint: &str,
    tokens: usize,
) -> Result<(), StoreError> {
    let now = now_iso();
    conn.execute(
        "INSERT OR IGNORE INTO extraction_coverage (session_id, message_id, fingerprint, tokens, folded_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![session_id, message_id, fingerprint, tokens as i64, now],
    )?;
    Ok(())
}

pub(crate) fn upsert_source_conn(conn: &Connection, source: &SourceRecord) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO sources (id, kind, label, path, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
             label = excluded.label,
             path = COALESCE(excluded.path, sources.path)",
        params![
            source.id,
            source.kind.as_str(),
            source.label,
            source.path,
            source.created_at
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_proposition_conn(
    conn: &Connection,
    id: &str,
    name: &str,
    statement: &str,
    aliases: &[String],
    provenance: &[ProvenancePoint],
    created_at: &str,
) -> Result<bool, StoreError> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO propositions (id, name, statement, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, name, statement, created_at],
    )? > 0;

    for alias in aliases {
        let trimmed = alias.trim();
        if !trimmed.is_empty() {
            conn.execute(
                "INSERT OR IGNORE INTO proposition_aliases (proposition_id, alias) VALUES (?1, ?2)",
                params![id, trimmed],
            )?;
        }
    }

    append_provenance_conn(conn, "prop", id, provenance)?;
    rebuild_proposition_fts_conn(conn, id)?;
    Ok(inserted)
}

pub(crate) fn upsert_chain_conn(
    conn: &Connection,
    id: &str,
    premises: &[String],
    conclusion_id: &str,
    provenance: &[ProvenancePoint],
    created_at: &str,
) -> Result<bool, StoreError> {
    let mut cleaned: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for p in premises {
        if p == conclusion_id {
            continue;
        }
        if seen.insert(p.clone()) {
            cleaned.push(p.clone());
        }
    }
    if cleaned.is_empty() {
        return Err(StoreError::InvalidChain(format!(
            "chain {id} has no non-self premises for conclusion {conclusion_id}"
        )));
    }
    let key = canonical_chain_key(&cleaned, conclusion_id);

    let existing_id: Option<String> = conn
        .query_row(
            "SELECT id FROM chains WHERE chain_key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()?;

    let (canonical_id, inserted) = match existing_id {
        Some(eid) => (eid, false),
        None => {
            conn.execute(
                "INSERT INTO chains (id, conclusion_id, chain_key, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, conclusion_id, key, created_at],
            )?;
            for p in &cleaned {
                conn.execute(
                    "INSERT OR IGNORE INTO chain_premises (chain_id, premise_id) VALUES (?1, ?2)",
                    params![id, p],
                )?;
            }
            (id.to_owned(), true)
        }
    };

    append_provenance_conn(conn, "chain", &canonical_id, provenance)?;
    Ok(inserted)
}

fn append_provenance_conn(
    conn: &Connection,
    entity_kind: &str,
    entity_id: &str,
    provenance: &[ProvenancePoint],
) -> Result<(), StoreError> {
    let mut next_ord: i64 = conn.query_row(
        "SELECT COALESCE(MAX(ord), -1) + 1 FROM provenance WHERE entity_kind = ?1 AND entity_id = ?2",
        params![entity_kind, entity_id],
        |r| r.get(0),
    )?;
    for pv in provenance {
        let changed = conn.execute(
            "INSERT OR IGNORE INTO provenance (entity_kind, entity_id, source_id, message_id, ord)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![entity_kind, entity_id, pv.source_id, pv.message_id, next_ord],
        )?;
        if changed > 0 {
            next_ord += 1;
        }
    }
    Ok(())
}

fn rebuild_proposition_fts_conn(conn: &Connection, id: &str) -> Result<(), StoreError> {
    conn.execute(
        "DELETE FROM propositions_fts WHERE proposition_id = ?1",
        params![id],
    )?;
    let (name, statement): (String, String) = conn.query_row(
        "SELECT name, statement FROM propositions WHERE id = ?1",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut stmt = conn.prepare(
        "SELECT alias FROM proposition_aliases WHERE proposition_id = ?1 ORDER BY alias ASC",
    )?;
    let aliases = stmt
        .query_map(params![id], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    conn.execute(
        "INSERT INTO propositions_fts (name, statement, aliases, proposition_id)
         VALUES (?1, ?2, ?3, ?4)",
        params![name, statement, aliases.join(" "), id],
    )?;
    Ok(())
}

fn load_aliases_map(conn: &Connection) -> Result<BTreeMap<String, Vec<String>>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT proposition_id, alias FROM proposition_aliases ORDER BY proposition_id ASC, alias ASC",
    )?;
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (pid, alias) = row?;
        map.entry(pid).or_default().push(alias);
    }
    Ok(map)
}

fn load_provenance_map(
    conn: &Connection,
    entity_kind: &str,
) -> Result<BTreeMap<String, Vec<ProvenancePoint>>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT entity_id, source_id, message_id FROM provenance
         WHERE entity_kind = ?1 ORDER BY entity_id ASC, ord ASC",
    )?;
    let mut map: BTreeMap<String, Vec<ProvenancePoint>> = BTreeMap::new();
    for row in stmt.query_map(params![entity_kind], |r| {
        Ok((
            r.get::<_, String>(0)?,
            ProvenancePoint {
                source_id: r.get(1)?,
                message_id: r.get(2)?,
            },
        ))
    })? {
        let (eid, pv) = row?;
        map.entry(eid).or_default().push(pv);
    }
    Ok(map)
}
