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

    pub fn with_version(mut self, version: u32) -> Self {
        self.version = version;
        self
    }

    pub fn next_version(mut self, previous: Option<&PlanTree>) -> Self {
        self.version = previous.map_or(1, |p| p.version.saturating_add(1));
        self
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

/// Parses a Mermaid plan and sets `version` to `previous.version + 1` (or `1` if `previous` is `None`).
pub fn parse_mermaid_plan_next(
    src: &str,
    previous: Option<&PlanTree>,
) -> Result<PlanTree, Vec<PlanError>> {
    parse_mermaid_plan(src).map(|tree| tree.next_version(previous))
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

        for stmt in split_statements(line) {
            let stmt = stmt.trim();
            if stmt.is_empty() || stmt.starts_with("%%") {
                continue;
            }

            if !saw_header {
                if is_valid_header(stmt) {
                    saw_header = true;
                } else {
                    errors.push(PlanError {
                        line: Some(line_no),
                        message: "expected Mermaid header: graph|flowchart TD|TB|LR|RL|BT".into(),
                    });
                }
                continue;
            }

            let first_word = stmt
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

            let parts = split_edge_chain(stmt);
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

fn split_statements(line: &str) -> Vec<&str> {
    let mut stmts = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if is_label_quote_start(bytes, i, bracket_depth, paren_depth) {
            quote = Some(b);
            i += 1;
            continue;
        }
        match b {
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b';' if bracket_depth == 0 && paren_depth == 0 => {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    stmts.push(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        stmts.push(tail);
    }
    stmts
}

/// Returns true when `bytes[i]` opens a quoted label (`"..."` or `'...'`).
/// Single quotes only open quote mode immediately after `[` or `(` (skipping whitespace)
/// so apostrophes inside unquoted labels like `a[Newton's Law]` are never misread as quotes.
fn is_label_quote_start(bytes: &[u8], i: usize, bracket_depth: usize, paren_depth: usize) -> bool {
    let b = bytes[i];
    if b == b'"' {
        return true;
    }
    if b == b'\'' && (bracket_depth > 0 || paren_depth > 0) {
        let mut j = i;
        while j > 0 {
            j -= 1;
            let prev = bytes[j];
            if prev.is_ascii_whitespace() {
                continue;
            }
            return prev == b'[' || prev == b'(';
        }
    }
    false
}

fn split_edge_chain(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if is_label_quote_start(bytes, i, bracket_depth, paren_depth) {
            quote = Some(b);
            i += 1;
            continue;
        }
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

    // Match whichever opening label delimiter (`[` or `(`) appears first after the node id,
    // so `id("foo [bar]")` does not mistake the inner `[` for the node's outer delimiter.
    let first_delim = trimmed
        .char_indices()
        .find(|&(_, ch)| ch == '[' || ch == '(');

    let (raw_id, raw_label) = match first_delim {
        Some((pos, '[')) => {
            if !trimmed.ends_with(']') {
                return Err(format!("unclosed bracket in `{trimmed}`"));
            }
            let label = &trimmed[pos + 1..trimmed.len() - 1];
            (&trimmed[..pos], Some(label))
        }
        Some((pos, '(')) => {
            if !trimmed.ends_with(')') {
                return Err(format!("unclosed parenthesis in `{trimmed}`"));
            }
            let label = &trimmed[pos + 1..trimmed.len() - 1];
            (&trimmed[..pos], Some(label))
        }
        _ => (trimmed, None),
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
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trailing_semicolons_on_edges_nodes_and_header() {
        let src = r#"
            graph TD;
              a["Alpha"] --> b["Beta"];
              b --> c;
              d["Delta"];
        "#;
        let tree = parse_mermaid_plan(src).expect("trailing semicolons should parse");
        assert_eq!(tree.nodes.len(), 4);
        assert_eq!(tree.edges.len(), 2);
        assert_eq!(tree.nodes[0].id, "a");
        assert_eq!(tree.nodes[0].title, "Alpha");
        assert_eq!(tree.nodes[2].id, "c");
        assert_eq!(tree.nodes[3].id, "d");
        assert_eq!(tree.nodes[3].title, "Delta");
    }

    #[test]
    fn parses_brackets_inside_parenthesized_quoted_label() {
        let src = r#"
            graph TD
              arr("foo [bar]") --> idx["index (i)"]
        "#;
        let tree = parse_mermaid_plan(src).expect("brackets inside quoted paren label should parse");
        assert_eq!(tree.nodes.len(), 2);
        assert_eq!(tree.nodes[0].id, "arr");
        assert_eq!(tree.nodes[0].title, "foo [bar]");
        assert_eq!(tree.nodes[1].id, "idx");
        assert_eq!(tree.nodes[1].title, "index (i)");
        assert_eq!(tree.edges.len(), 1);
    }

    #[test]
    fn parses_single_quoted_labels_and_preserves_apostrophes() {
        let src = r#"
            graph TD
              a['Single Quoted'] --> b('Also [Single]')
              b --> c[Newton's Law]
        "#;
        let tree = parse_mermaid_plan(src).expect("single-quoted labels should parse");
        assert_eq!(tree.nodes[0].title, "Single Quoted");
        assert_eq!(tree.nodes[1].title, "Also [Single]");
        assert_eq!(tree.nodes[2].title, "Newton's Law");
    }

    #[test]
    fn increments_version_on_plan_rewrites() {
        let v1 = parse_mermaid_plan_next("graph TD\n  a --> b", None).expect("v1");
        assert_eq!(v1.version, 1);

        let v2 = parse_mermaid_plan_next("graph TD\n  a --> b --> c", Some(&v1)).expect("v2");
        assert_eq!(v2.version, 2);

        let v3 = parse_mermaid_plan("graph TD\n  a --> d")
            .expect("v3")
            .next_version(Some(&v2));
        assert_eq!(v3.version, 3);

        let custom = v3.with_version(10);
        assert_eq!(custom.version, 10);

        let from_empty = PlanTree::empty();
        let first = parse_mermaid_plan_next("graph TD\n  a", Some(&from_empty)).expect("first");
        assert_eq!(first.version, 1);
    }

    #[test]
    fn preserves_semicolons_and_arrows_inside_quoted_labels() {
        let src = r#"
            graph TD
              a["x; y --> z"] --> b('p ==> q; r'); b --> c["done"];
        "#;
        let tree = parse_mermaid_plan(src).expect("quoted semicolons and arrows should parse");
        assert_eq!(tree.nodes.len(), 3);
        assert_eq!(tree.edges.len(), 2);
        assert_eq!(tree.nodes[0].title, "x; y --> z");
        assert_eq!(tree.nodes[1].title, "p ==> q; r");
        assert_eq!(tree.nodes[2].title, "done");
    }
}
