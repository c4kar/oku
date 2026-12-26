use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanNode {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanTree {
    pub nodes: Vec<PlanNode>,
    pub edges: Vec<PlanEdge>,
    pub version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Current,
    Visited,
    Upcoming,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanError {
    pub line: Option<usize>,
    pub message: String,
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl PlanTree {
    pub fn empty() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            version: 0,
        }
    }

    pub fn has_node(&self, id: &str) -> bool {
        self.nodes.iter().any(|n| n.id == id)
    }

    /// Emits canonical `graph TD` Mermaid guaranteed to render cleanly in Tern's `ui::md()`.
    pub fn to_mermaid(&self) -> String {
        let mut out = String::from("graph TD\n");
        for node in &self.nodes {
            let escaped = node.title.replace('"', "'");
            out.push_str(&format!("  {}[\"{}\"]\n", node.id, escaped));
        }
        for edge in &self.edges {
            out.push_str(&format!("  {} --> {}\n", edge.from, edge.to));
        }
        out
    }
}

/// Pure-Rust parser and DAG validator for the strict Mermaid subset used by `plan_init`.
/// Output round-trips cleanly through Tern's native `stencil-diagram` (`merman`) renderer.
pub fn parse_mermaid_plan(src: &str) -> Result<PlanTree, Vec<PlanError>> {
    let mut errors = Vec::new();
    let mut saw_header = false;
    let mut node_order: Vec<String> = Vec::new();
    let mut node_labels: BTreeMap<String, (String, bool)> = BTreeMap::new(); // (label, explicit)
    let mut edges: Vec<PlanEdge> = Vec::new();
    let mut edge_set: BTreeSet<(String, String)> = BTreeSet::new();

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }

        if !saw_header {
            if is_valid_header(line) {
                saw_header = true;
            } else {
                errors.push(PlanError {
                    line: Some(line_no),
                    message: "expected Mermaid header: graph|flowchart TD|TB|LR|RL|BT".into(),
                });
            }
            continue;
        }

        let first_word = line
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(
            first_word.as_str(),
            "subgraph" | "end" | "style" | "class" | "classdef" | "linkstyle"
        ) {
            errors.push(PlanError {
                line: Some(line_no),
                message: format!("disallowed Mermaid directive `{first_word}`"),
            });
            continue;
        }

        let parts = split_edge_chain(line);
        if parts.is_empty() {
            errors.push(PlanError {
                line: Some(line_no),
                message: "could not parse line".into(),
            });
            continue;
        }

        let mut chain_ids = Vec::with_capacity(parts.len());
        let mut line_ok = true;
        for part in parts {
            match parse_node_token(part) {
                Ok((id, label)) => {
                    let explicit = label.is_some();
                    let label_val = label.unwrap_or_else(|| id.clone());
                    match node_labels.get_mut(&id) {
                        None => {
                            node_order.push(id.clone());
                            node_labels.insert(id.clone(), (label_val, explicit));
                        }
                        Some((existing, was_explicit)) => {
                            if !*was_explicit && explicit {
                                *existing = label_val;
                                *was_explicit = true;
                            }
                        }
                    }
                    chain_ids.push(id);
                }
                Err(msg) => {
                    errors.push(PlanError {
                        line: Some(line_no),
                        message: msg,
                    });
                    line_ok = false;
                }
            }
        }

        if line_ok && chain_ids.len() >= 2 {
            for pair in chain_ids.windows(2) {
                let from = &pair[0];
                let to = &pair[1];
                if from == to {
                    errors.push(PlanError {
                        line: Some(line_no),
                        message: format!("self-loop on node `{from}` is not allowed"),
                    });
                    continue;
                }
                if edge_set.insert((from.clone(), to.clone())) {
                    edges.push(PlanEdge {
                        from: from.clone(),
                        to: to.clone(),
                    });
                }
            }
        }
    }

    if !saw_header && errors.is_empty() {
        errors.push(PlanError {
            line: None,
            message: "empty Mermaid plan".into(),
        });
    }

    if node_order.is_empty() && errors.is_empty() {
        errors.push(PlanError {
            line: None,
            message: "plan must define at least one node".into(),
        });
    }

    if has_cycle(&node_order, &edges) {
        errors.push(PlanError {
            line: None,
            message: "plan contains a cycle; must be a DAG".into(),
        });
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let nodes = node_order
        .into_iter()
        .map(|id| {
            let (title, _) = node_labels.remove(&id).unwrap_or_else(|| (id.clone(), false));
            PlanNode {
                id,
                title,
                summary: None,
            }
        })
        .collect();

    Ok(PlanTree {
        nodes,
        edges,
        version: 1,
    })
}

/// Derives `current` / `visited` / `upcoming` statuses strictly from tagged question calls.
pub fn derive_plan_statuses(
    tree: &PlanTree,
    tagged_node_ids: &[&str],
) -> BTreeMap<String, NodeStatus> {
    let valid: BTreeSet<&str> = tree.nodes.iter().map(|n| n.id.as_str()).collect();
    let mut runs: Vec<&str> = Vec::new();
    for &id in tagged_node_ids {
        if !valid.contains(id) {
            continue;
        }
        if runs.last().copied() != Some(id) {
            runs.push(id);
        }
    }

    let current = runs.last().copied();
    let visited: BTreeSet<&str> = if runs.len() > 1 {
        runs[..runs.len() - 1].iter().copied().collect()
    } else {
        BTreeSet::new()
    };

    let mut statuses = BTreeMap::new();
    for node in &tree.nodes {
        let status = if Some(node.id.as_str()) == current {
            NodeStatus::Current
        } else if visited.contains(node.id.as_str()) {
            NodeStatus::Visited
        } else {
            NodeStatus::Upcoming
        };
        statuses.insert(node.id.clone(), status);
    }
    statuses
}

fn is_valid_header(line: &str) -> bool {
    let mut it = line.split_whitespace();
    let Some(kind) = it.next() else { return false };
    let Some(dir) = it.next() else { return false };
    if it.next().is_some() {
        return false;
    }
    matches!(kind.to_ascii_lowercase().as_str(), "graph" | "flowchart")
        && matches!(
            dir.to_ascii_lowercase().as_str(),
            "td" | "tb" | "lr" | "rl" | "bt"
        )
}

fn split_edge_chain(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut in_quotes = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            in_quotes = !in_quotes;
            i += 1;
            continue;
        }
        if !in_quotes {
            match b {
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                _ if bracket_depth == 0 && paren_depth == 0 => {
                    let rest = &line[i..];
                    let arrow_len = if rest.starts_with("-.->") {
                        Some(4)
                    } else if rest.starts_with("-->") || rest.starts_with("==>") {
                        Some(3)
                    } else {
                        None
                    };
                    if let Some(len) = arrow_len {
                        parts.push(line[start..i].trim());
                        i += len;
                        start = i;
                        continue;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_node_token(token: &str) -> Result<(String, Option<String>), String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("empty node token".into());
    }

    let (raw_id, raw_label) = if let Some(pos) = trimmed.find('[') {
        if !trimmed.ends_with(']') {
            return Err(format!("unclosed bracket in `{trimmed}`"));
        }
        let label = &trimmed[pos + 1..trimmed.len() - 1];
        (&trimmed[..pos], Some(label))
    } else if let Some(pos) = trimmed.find('(') {
        if !trimmed.ends_with(')') {
            return Err(format!("unclosed parenthesis in `{trimmed}`"));
        }
        let label = &trimmed[pos + 1..trimmed.len() - 1];
        (&trimmed[..pos], Some(label))
    } else {
        (trimmed, None)
    };

    let id = raw_id.trim();
    if !is_valid_node_id(id) {
        return Err(format!(
            "invalid node id `{id}` (expected lowercase alphanumeric words joined by `-` or `_`)"
        ));
    }

    let label = raw_label.map(|l| strip_outer_quotes(l.trim()).trim().to_owned());
    if let Some(ref l) = label
        && l.is_empty()
    {
        return Err(format!("empty label for node `{id}`"));
    }

    Ok((id.to_owned(), label))
}

fn is_valid_node_id(id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    let mut prev_sep = true;
    for ch in id.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            prev_sep = false;
        } else if ch == '-' || ch == '_' {
            if prev_sep {
                return false;
            }
            prev_sep = true;
        } else {
            return false;
        }
    }
    !prev_sep
}

fn strip_outer_quotes(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn has_cycle(nodes: &[String], edges: &[PlanEdge]) -> bool {
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in edges {
        adj.entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
    }
    // 0 = unvisited, 1 = visiting, 2 = done
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();

    fn dfs<'a>(
        node: &'a str,
        adj: &BTreeMap<&'a str, Vec<&'a str>>,
        state: &mut BTreeMap<&'a str, u8>,
    ) -> bool {
        state.insert(node, 1);
        if let Some(neighbors) = adj.get(node) {
            for &next in neighbors {
                match state.get(next).copied().unwrap_or(0) {
                    1 => return true,
                    0 if dfs(next, adj, state) => return true,
                    _ => {}
                }
            }
        }
        state.insert(node, 2);
        false
    }

    for node in nodes {
        if state.get(node.as_str()).copied().unwrap_or(0) == 0
            && dfs(node.as_str(), &adj, &mut state)
        {
            return true;
        }
    }
    false
}
