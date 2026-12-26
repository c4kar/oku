#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tern_sdk::{Options, Session, Waker, term::Terminal};

const DA1: &[u8] = b"\x1b[?62;52;c";

#[derive(Default)]
struct Pipes {
    input: VecDeque<Vec<u8>>,
    output: Vec<u8>,
    restored: bool,
    auto_ack: bool,
    modes: (bool, bool),
}

struct ScriptTerminal {
    pipes: Rc<RefCell<Pipes>>,
    hello_reply: Option<Vec<Vec<u8>>>,
    waker: Option<Waker>,
}

impl Terminal for ScriptTerminal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut pipes = self.pipes.borrow_mut();
        pipes.output.extend_from_slice(bytes);

        if bytes.windows(7).any(|w| w == b"tsp;q;{")
            && let Some(replies) = self.hello_reply.take()
        {
            pipes.input.extend(replies);
        }

        if pipes.auto_ack {
            // Auto-ack any frames written so flow control credits refill immediately.
            let text = String::from_utf8_lossy(bytes);
            for chunk in text.split("\x1b_tsp;").skip(1) {
                if let Some(end) = chunk.find("\x1b\\")
                    && let Some((verb, body)) = chunk[..end].split_once(';')
                    && verb == "f"
                    && let Ok(val) = serde_json::from_str::<Value>(body)
                    && let (Some(sf), Some(s)) = (val["sf"].as_str(), val["s"].as_u64())
                {
                    let ack = json!({"ev": "ack", "sf": sf, "s": s});
                    pipes
                        .input
                        .push_back(format!("\x1b_tsp;e;{ack}\x1b\\").into_bytes());
                }
            }
        }
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> io::Result<Option<usize>> {
        let next = self.pipes.borrow_mut().input.pop_front();
        let Some(chunk) = next else {
            if let Some(t) = timeout {
                if !t.is_zero() {
                    std::thread::sleep(t.min(Duration::from_millis(1)));
                }
                return Ok(None);
            }
            // No more scripted input while blocking: report EOF cleanly so loops exit instead of hanging.
            return Ok(Some(0));
        };
        if chunk.is_empty() {
            return Ok(Some(0));
        }
        let n = chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        if n < chunk.len() {
            self.pipes
                .borrow_mut()
                .input
                .push_front(chunk[n..].to_vec());
        }
        Ok(Some(n))
    }

    fn modes(&mut self, paste: bool, kitty: bool) {
        self.pipes.borrow_mut().modes = (paste, kitty);
    }

    fn restore(&mut self) -> io::Result<()> {
        self.pipes.borrow_mut().restored = true;
        Ok(())
    }

    fn waker(&self) -> Option<Waker> {
        self.waker.clone()
    }
}

/// Handle to the terminal side of a headless `Session::with_terminal` test.
#[derive(Clone)]
pub struct ScriptHarness {
    pipes: Rc<RefCell<Pipes>>,
}

impl ScriptHarness {
    pub fn connect<M>(options: Options) -> (Session<M>, Self) {
        let hello = json!({
            "r": "hello",
            "v": 1,
            "term": "tern",
            "ver": "1.0.4",
            "kinds": [
                "col", "row", "card", "section", "rule", "spacer", "text", "md", "code",
                "diff", "ansi", "rows", "math", "kv", "stats", "table", "tree", "json",
                "badge", "kbd", "icon", "spinner", "shimmer", "elapsed", "rate", "effort",
                "meter", "image", "list", "item", "tabs", "input", "editor", "status",
                "seg", "toast", "overlay", "tool", "agent", "checklist", "button",
                "buttons", "select", "switch", "slider", "split", "scroll", "questions"
            ],
            "features": ["flow", "styles", "font", "settle", "dock", "scroll", "pace", "inline", "tray"],
            "apc": 65536,
            "credits": 8,
            "cols": 120,
            "dark": true,
            "reduceMotion": false
        });
        let pipes = Rc::new(RefCell::new(Pipes {
            auto_ack: true,
            ..Pipes::default()
        }));
        let term = ScriptTerminal {
            pipes: Rc::clone(&pipes),
            hello_reply: Some(vec![
                format!("\x1b_tsp;r;{hello}\x1b\\").into_bytes(),
                DA1.to_vec(),
            ]),
            waker: Waker::new().ok(),
        };
        let session = Session::with_terminal(term, options.timeout(Duration::from_secs(5)))
            .expect("handshake should succeed")
            .expect("scripted terminal speaks TSP");
        (session, Self { pipes })
    }

    pub fn push_raw(&self, bytes: impl Into<Vec<u8>>) {
        self.pipes.borrow_mut().input.push_back(bytes.into());
    }

    pub fn push_key_text(&self, s: &str) {
        self.push_raw(s.as_bytes().to_vec());
    }

    pub fn push_paste(&self, s: &str) {
        let mut bytes = Vec::with_capacity(s.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(s.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        self.push_raw(bytes);
    }

    pub fn push_event(&self, body: &Value) {
        self.push_raw(format!("\x1b_tsp;e;{body}\x1b\\").into_bytes());
    }

    pub fn push_select(&self, sf: &str, list_id: &str, item_id: &str) {
        self.push_event(&json!({
            "ev": "select",
            "sf": sf,
            "id": list_id,
            "item": item_id
        }));
    }

    pub fn push_action(&self, sf: &str, id: &str, act: &str) {
        self.push_event(&json!({
            "ev": "action",
            "sf": sf,
            "id": id,
            "act": act
        }));
    }

    pub fn push_focus(&self, sf: &str, id: &str) {
        self.push_event(&json!({
            "ev": "focus",
            "sf": sf,
            "id": id
        }));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_edit(
        &self,
        sf: &str,
        id: &str,
        from: usize,
        to: usize,
        text: &str,
        cursor: usize,
        len: usize,
    ) {
        self.push_event(&json!({
            "ev": "edit",
            "sf": sf,
            "id": id,
            "from": from,
            "to": to,
            "text": text,
            "cursor": cursor,
            "len": len
        }));
    }

    pub fn push_undo(&self, sf: &str, id: &str) {
        self.push_event(&json!({
            "ev": "undo",
            "sf": sf,
            "id": id
        }));
    }

    pub fn push_toggle(&self, sf: &str, id: &str, collapsed: bool) {
        self.push_event(&json!({
            "ev": "toggle",
            "sf": sf,
            "id": id,
            "collapsed": collapsed
        }));
    }

    pub fn push_send(&self, sf: &str, id: &str, text: &str) {
        self.push_event(&json!({
            "ev": "send",
            "sf": sf,
            "id": id,
            "text": text
        }));
    }

    pub fn push_eof(&self) {
        self.push_raw(Vec::new());
    }

    pub fn restored(&self) -> bool {
        self.pipes.borrow().restored
    }

    /// Parses every TSP APC message written since the last drain.
    pub fn drain_messages(&self) -> Vec<(String, Value)> {
        let bytes = std::mem::take(&mut self.pipes.borrow_mut().output);
        parse_tsp_stream(&bytes)
    }

    /// Peeks all TSP APC messages written so far without clearing.
    pub fn all_messages(&self) -> Vec<(String, Value)> {
        let bytes = self.pipes.borrow().output.clone();
        parse_tsp_stream(&bytes)
    }
}

pub fn parse_tsp_stream(bytes: &[u8]) -> Vec<(String, Value)> {
    let out = String::from_utf8_lossy(bytes);
    out.split("\x1b_tsp;")
        .skip(1)
        .filter_map(|chunk| {
            let end = chunk.find("\x1b\\")?;
            let (verb, body) = chunk[..end].split_once(';')?;
            let json = serde_json::from_str::<Value>(body).ok()?;
            Some((verb.to_owned(), json))
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct TspNode {
    pub id: String,
    pub kind: String,
    pub props: Map<String, Value>,
    pub parent: Option<String>,
    pub children: Vec<String>,
}

impl TspNode {
    pub fn prop_str(&self, key: &str) -> Option<&str> {
        self.props.get(key).and_then(Value::as_str)
    }

    pub fn prop_bool(&self, key: &str) -> Option<bool> {
        self.props.get(key).and_then(Value::as_bool)
    }

    pub fn prop_f64(&self, key: &str) -> Option<f64> {
        self.props.get(key).and_then(Value::as_f64)
    }

    pub fn role(&self) -> Option<&str> {
        self.prop_str("role")
    }
}

#[derive(Clone, Debug)]
pub struct SurfaceDoc {
    pub id: String,
    pub open: Value,
    pub closed: bool,
    pub nodes: BTreeMap<String, TspNode>,
    pub stylesheets: BTreeMap<String, String>,
    pub focus: Option<String>,
    pub settled: BTreeSet<String>,
    pub violations: Vec<String>,
}

impl SurfaceDoc {
    fn new(id: String, open: Value) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            id.clone(),
            TspNode {
                id: id.clone(),
                kind: "col".into(),
                props: Map::new(),
                parent: None,
                children: Vec::new(),
            },
        );
        Self {
            id,
            open,
            closed: false,
            nodes,
            stylesheets: BTreeMap::new(),
            focus: None,
            settled: BTreeSet::new(),
            violations: Vec::new(),
        }
    }

    pub fn node(&self, id: &str) -> Option<&TspNode> {
        self.nodes.get(id)
    }

    pub fn find_by_role(&self, role: &str) -> Vec<&TspNode> {
        self.nodes
            .values()
            .filter(|n| n.role() == Some(role))
            .collect()
    }

    pub fn find_by_kind(&self, kind: &str) -> Vec<&TspNode> {
        self.nodes.values().filter(|n| n.kind == kind).collect()
    }

    pub fn is_descendant_of(&self, id: &str, ancestor: &str) -> bool {
        let mut cur = self.nodes.get(id).and_then(|n| n.parent.as_deref());
        while let Some(p) = cur {
            if p == ancestor {
                return true;
            }
            cur = self.nodes.get(p).and_then(|n| n.parent.as_deref());
        }
        false
    }

    pub fn subtree_text(&self, id: &str) -> String {
        let mut out = String::new();
        self.collect_text(id, &mut out);
        out
    }

    fn collect_text(&self, id: &str, out: &mut String) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        for key in ["head", "label", "text", "detail", "placeholder"] {
            if let Some(s) = node.prop_str(key)
                && !s.is_empty()
            {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(s);
            }
        }
        if let Some(spans) = node.props.get("spans").and_then(Value::as_array) {
            let mut line = String::new();
            for sp in spans {
                if let Some(t) = sp.get("t").and_then(Value::as_str) {
                    line.push_str(t);
                }
            }
            if !line.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&line);
            }
        }
        for child in &node.children {
            self.collect_text(child, out);
        }
    }

    /// Compact deterministic snapshot of the surface tree, focus, and settled nodes.
    pub fn snapshot(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "surface={} mode={} role={} closable={} focus={:?} settled={:?}",
            self.id,
            self.open["mode"].as_str().unwrap_or("inline"),
            self.open["role"].as_str().unwrap_or("-"),
            self.open["closable"].as_bool().unwrap_or(false),
            self.focus,
            self.settled
        );
        self.fmt_node(&self.id, 0, &mut out);
        out
    }

    fn fmt_node(&self, id: &str, depth: usize, out: &mut String) {
        let Some(node) = self.nodes.get(id) else {
            return;
        };
        let indent = "  ".repeat(depth);
        let _ = write!(out, "{indent}{} <{}>", node.id, node.kind);
        if let Some(role) = node.role() {
            let _ = write!(out, " role={role}");
        }
        for key in ["chatPart", "composerPart", "selected", "filter", "grow", "tone"] {
            if let Some(v) = node.props.get(key) {
                let _ = write!(out, " {key}={v}");
            }
        }
        if let Some(t) = node.prop_str("text").filter(|s| !s.is_empty()) {
            let preview: String = t.chars().take(48).collect();
            let _ = write!(out, " text={preview:?}");
        }
        out.push('\n');
        for child in &node.children {
            self.fmt_node(child, depth + 1, out);
        }
    }

    /// Validates `omp.session` visual & behavioral parity invariants (Wave 2 contract).
    pub fn validate_omp_session(&self) -> Vec<String> {
        let mut errs = self.violations.clone();
        let is_chat = self.open["role"].as_str() == Some("omp.session")
            || self.open["chat"].as_bool() == Some(true);
        if !is_chat {
            errs.push("surface must declare role=\"omp.session\" or chat=true".into());
        }

        if let Some(main) = self.node("main") {
            if main.kind != "col" {
                errs.push(format!("main region root kind must be col, got {}", main.kind));
            }
            for k in main.props.keys() {
                if k != "role" {
                    errs.push(format!("main region root has discarded prop {k:?}"));
                }
            }
        } else {
            errs.push("missing `main` region".into());
        }

        for node in self.nodes.values() {
            let cp = node.prop_str("chatPart");
            let role = node.role();

            if cp == Some("working") || role == Some("omp.working") {
                if self.is_descendant_of(&node.id, "main") {
                    errs.push(format!(
                        "{}: working indicator must live in `dock`, not `main`",
                        node.id
                    ));
                }
                if role != Some("omp.working") {
                    errs.push(format!("{}: working row missing role=\"omp.working\"", node.id));
                }
            }

            if cp == Some("prompt") && role != Some("omp.user") {
                errs.push(format!("{}: prompt node missing role=\"omp.user\"", node.id));
            }

            if cp == Some("reply") {
                if node.kind != "col" {
                    errs.push(format!(
                        "{}: reply node should be `col`, got `{}`",
                        node.id, node.kind
                    ));
                }
                if role != Some("omp.assistant") {
                    errs.push(format!("{}: reply node missing role=\"omp.assistant\"", node.id));
                }
            }

            if cp == Some("thought") {
                if node.kind != "section" {
                    errs.push(format!(
                        "{}: thought node must be `section`, got `{}`",
                        node.id, node.kind
                    ));
                }
                if !matches!(role, Some("omp.thinking" | "omp.thinking.live")) {
                    errs.push(format!(
                        "{}: thought node missing role=\"omp.thinking\" or \"omp.thinking.live\"",
                        node.id
                    ));
                }
                let in_reply = node
                    .parent
                    .as_deref()
                    .and_then(|p| self.node(p))
                    .is_some_and(|p| {
                        p.role() == Some("omp.assistant") || p.prop_str("chatPart") == Some("reply")
                    });
                if !in_reply {
                    errs.push(format!(
                        "{}: thought section must be nested inside an `omp.assistant` reply",
                        node.id
                    ));
                }
            }
        }

        // Composer contract in `dock`.
        let has_omp_editor = self.nodes.values().any(|n| {
            self.is_descendant_of(&n.id, "dock")
                && n.role().is_some_and(|r| r.starts_with("omp.editor"))
        });
        if !has_omp_editor {
            errs.push("dock missing composer container with role=\"omp.editor\"".into());
        }
        let has_composer_line = self.nodes.values().any(|n| {
            self.is_descendant_of(&n.id, "dock") && n.role() == Some("omp.composer.line")
        });
        if !has_composer_line {
            errs.push("dock missing composer line with role=\"omp.composer.line\"".into());
        }
        let has_composer_bar = self.nodes.values().any(|n| {
            self.is_descendant_of(&n.id, "dock") && n.role() == Some("omp.composer.bar")
        });
        if !has_composer_bar {
            errs.push("dock missing composer bar with role=\"omp.composer.bar\"".into());
        }

        // Docked `omp.overlay.ask` contract (omp-panels.css:2383-2439):
        // direct child `col` holds padded/scrollable body (`omp.ask.form`) and
        // `:last-child` is `row` with `role="omp.actions"`.
        for node in self.nodes.values() {
            if node.role() == Some("omp.overlay.ask")
                && self.is_descendant_of(&node.id, "dock")
            {
                let has_body_col = node.children.iter().any(|cid| {
                    self.node(cid).is_some_and(|c| {
                        c.kind == "col" && c.role() == Some("omp.ask.form")
                    })
                });
                if !has_body_col {
                    errs.push(format!(
                        "{}: omp.overlay.ask missing padded body col with role=\"omp.ask.form\"",
                        node.id
                    ));
                }
                let last_is_actions = node.children.last().is_some_and(|cid| {
                    self.node(cid)
                        .is_some_and(|c| c.kind == "row" && c.role() == Some("omp.actions"))
                });
                if !last_is_actions {
                    errs.push(format!(
                        "{}: omp.overlay.ask last child must be row with role=\"omp.actions\"",
                        node.id
                    ));
                }
            }
        }

        if let Some(ref fid) = self.focus {
            match self.node(fid) {
                None => errs.push(format!("focus targets unknown node id {fid:?}")),
                Some(n) if !matches!(n.kind.as_str(), "editor" | "input") => {
                    errs.push(format!("focus targets non-field node {fid:?} (kind={})", n.kind));
                }
                _ => {}
            }
        }

        errs
    }

    fn apply_frame(&mut self, ops: &[Value]) {
        for op in ops {
            let Some(arr) = op.as_array() else {
                self.violations.push(format!("malformed op: {op}"));
                continue;
            };
            let Some(name) = arr.first().and_then(Value::as_str) else {
                continue;
            };
            match name {
                "add" => {
                    let (Some(id), Some(parent), Some(node_val)) = (
                        arr.get(1).and_then(Value::as_str),
                        arr.get(2).and_then(Value::as_str),
                        arr.get(4),
                    ) else {
                        self.violations.push(format!("malformed add op: {op}"));
                        continue;
                    };
                    let before = arr.get(3).and_then(Value::as_str);
                    if !self.nodes.contains_key(parent) {
                        self.violations
                            .push(format!("add {id:?}: unknown parent {parent:?}"));
                        continue;
                    }
                    if self.nodes.contains_key(id) {
                        self.violations
                            .push(format!("add {id:?}: duplicate node id"));
                        continue;
                    }
                    // Region root check (`main`, `dock`, `layer` under surface root).
                    if parent == self.id && matches!(id, "main" | "dock" | "layer") {
                        let k = node_val["k"].as_str().unwrap_or("");
                        if k != "col" {
                            self.violations.push(format!(
                                "region root {id:?} has kind {k:?} (Tern ignores region root kind; use `col`)"
                            ));
                        }
                        if let Some(props) = node_val.get("p").and_then(Value::as_object) {
                            for pk in props.keys() {
                                if pk != "role" {
                                    self.violations.push(format!(
                                        "region root {id:?} has prop {pk:?} (Tern discards non-`role` region root props)"
                                    ));
                                }
                            }
                        }
                    }
                    self.insert_subtree(parent, before, node_val);
                }
                "set" => {
                    let (Some(id), Some(props)) = (
                        arr.get(1).and_then(Value::as_str),
                        arr.get(2).and_then(Value::as_object),
                    ) else {
                        continue;
                    };
                    let Some(node) = self.nodes.get_mut(id) else {
                        self.violations.push(format!("set: unknown id {id:?}"));
                        continue;
                    };
                    for (k, v) in props {
                        if v.is_null() {
                            node.props.remove(k);
                        } else {
                            node.props.insert(k.clone(), v.clone());
                        }
                    }
                }
                "text" => {
                    let (Some(id), Some(mode), Some(s)) = (
                        arr.get(1).and_then(Value::as_str),
                        arr.get(2).and_then(Value::as_str),
                        arr.get(3).and_then(Value::as_str),
                    ) else {
                        continue;
                    };
                    let Some(node) = self.nodes.get_mut(id) else {
                        self.violations.push(format!("text: unknown id {id:?}"));
                        continue;
                    };
                    match mode {
                        "append" => {
                            let mut cur = node
                                .props
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            cur.push_str(s);
                            node.props.insert("text".into(), Value::String(cur));
                        }
                        "replace" => {
                            node.props.insert("text".into(), Value::String(s.to_owned()));
                        }
                        _ => {}
                    }
                }
                "splice" => {
                    let (Some(id), Some(at), Some(del), Some(s)) = (
                        arr.get(1).and_then(Value::as_str),
                        arr.get(2).and_then(Value::as_u64),
                        arr.get(3).and_then(Value::as_u64),
                        arr.get(4).and_then(Value::as_str),
                    ) else {
                        continue;
                    };
                    let Some(node) = self.nodes.get_mut(id) else {
                        self.violations.push(format!("splice: unknown id {id:?}"));
                        continue;
                    };
                    let cur = node
                        .props
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let mut utf16: Vec<u16> = cur.encode_utf16().collect();
                    let start = (at as usize).min(utf16.len());
                    let end = (start + del as usize).min(utf16.len());
                    utf16.splice(start..end, s.encode_utf16());
                    if let Ok(updated) = String::from_utf16(&utf16) {
                        node.props.insert("text".into(), Value::String(updated));
                    }
                }
                "move" => {
                    let (Some(id), Some(new_parent)) = (
                        arr.get(1).and_then(Value::as_str),
                        arr.get(2).and_then(Value::as_str),
                    ) else {
                        continue;
                    };
                    let before = arr.get(3).and_then(Value::as_str);
                    if !self.nodes.contains_key(id) || !self.nodes.contains_key(new_parent) {
                        self.violations
                            .push(format!("move: unknown id {id:?} or parent {new_parent:?}"));
                        continue;
                    }
                    if let Some(old_parent) = self.nodes.get(id).and_then(|n| n.parent.clone())
                        && let Some(p) = self.nodes.get_mut(&old_parent)
                    {
                        p.children.retain(|c| c != id);
                    }
                    if let Some(n) = self.nodes.get_mut(id) {
                        n.parent = Some(new_parent.to_owned());
                    }
                    if let Some(p) = self.nodes.get_mut(new_parent) {
                        if let Some(b) = before
                            && let Some(pos) = p.children.iter().position(|c| c == b)
                        {
                            p.children.insert(pos, id.to_owned());
                        } else {
                            p.children.push(id.to_owned());
                        }
                    }
                }
                "del" => {
                    let Some(id) = arr.get(1).and_then(Value::as_str) else {
                        continue;
                    };
                    if !self.nodes.contains_key(id) {
                        self.violations.push(format!("del: unknown id {id:?}"));
                        continue;
                    }
                    self.remove_subtree(id);
                }
                "focus" => match arr.get(1).and_then(Value::as_str) {
                    None => self.focus = None,
                    Some(id) => {
                        match self.nodes.get(id) {
                            None => self
                                .violations
                                .push(format!("focus: unknown node id {id:?}")),
                            Some(n) if !matches!(n.kind.as_str(), "editor" | "input") => {
                                self.violations.push(format!(
                                    "focus: node {id:?} has non-field kind {:?}",
                                    n.kind
                                ));
                            }
                            _ => {}
                        }
                        self.focus = Some(id.to_owned());
                    }
                },
                "settle" => {
                    if let Some(id) = arr.get(1).and_then(Value::as_str) {
                        if !self.nodes.contains_key(id) {
                            self.violations
                                .push(format!("settle: unknown node id {id:?}"));
                        } else {
                            self.settled.insert(id.to_owned());
                        }
                    }
                }
                "reveal" => {
                    if let Some(id) = arr.get(1).and_then(Value::as_str)
                        && !self.nodes.contains_key(id)
                    {
                        self.violations
                            .push(format!("reveal: unknown node id {id:?}"));
                    }
                }
                _ => {}
            }
        }
    }

    fn insert_subtree(&mut self, parent: &str, before: Option<&str>, val: &Value) {
        let Some(id) = val["id"].as_str() else {
            return;
        };
        let kind = val["k"].as_str().unwrap_or("").to_owned();
        let props = val
            .get("p")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        self.nodes.insert(
            id.to_owned(),
            TspNode {
                id: id.to_owned(),
                kind,
                props,
                parent: Some(parent.to_owned()),
                children: Vec::new(),
            },
        );
        if let Some(p) = self.nodes.get_mut(parent) {
            if let Some(b) = before
                && let Some(pos) = p.children.iter().position(|c| c == b)
            {
                p.children.insert(pos, id.to_owned());
            } else {
                p.children.push(id.to_owned());
            }
        }
        if let Some(children) = val.get("c").and_then(Value::as_array) {
            for child in children {
                self.insert_subtree(id, None, child);
            }
        }
    }

    fn remove_subtree(&mut self, id: &str) {
        if let Some(node) = self.nodes.remove(id) {
            if let Some(parent) = node.parent
                && let Some(p) = self.nodes.get_mut(&parent)
            {
                p.children.retain(|c| c != id);
            }
            for child in node.children {
                self.remove_subtree(&child);
            }
            if self.focus.as_deref() == Some(id) {
                self.focus = None;
            }
            self.settled.remove(id);
        }
    }
}

/// Headless TSP wire document tracker across all surfaces opened in a session.
#[derive(Default, Debug)]
pub struct TspDoc {
    pub hello: Option<Value>,
    pub surfaces: BTreeMap<String, SurfaceDoc>,
}

impl TspDoc {
    pub fn apply(&mut self, messages: &[(String, Value)]) {
        for (verb, body) in messages {
            match verb.as_str() {
                "q" if body["q"].as_str() == Some("hello") => {
                    self.hello = Some(body.clone());
                }
                "o" => {
                    if let Some(id) = body["id"].as_str() {
                        self.surfaces
                            .insert(id.to_owned(), SurfaceDoc::new(id.to_owned(), body.clone()));
                    }
                }
                "f" => {
                    if let (Some(sf), Some(ops)) = (body["sf"].as_str(), body["ops"].as_array())
                        && let Some(surface) = self.surfaces.get_mut(sf)
                    {
                        surface.apply_frame(ops);
                    }
                }
                "s" => {
                    if let (Some(sf), Some(name)) =
                        (body["sf"].as_str(), body["name"].as_str())
                        && let Some(surface) = self.surfaces.get_mut(sf)
                    {
                        match body["css"].as_str() {
                            Some(css) if !css.is_empty() => {
                                surface.stylesheets.insert(name.to_owned(), css.to_owned());
                            }
                            _ => {
                                surface.stylesheets.remove(name);
                            }
                        }
                    }
                }
                "x" => {
                    if let Some(id) = body["id"].as_str()
                        && let Some(surface) = self.surfaces.get_mut(id)
                    {
                        surface.closed = true;
                        surface.focus = None;
                    }
                }
                _ => {}
            }
        }
    }

    pub fn surface(&self, id: &str) -> &SurfaceDoc {
        self.surfaces
            .get(id)
            .unwrap_or_else(|| panic!("surface {id:?} not opened"))
    }
}
