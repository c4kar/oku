# Oku Roadmap

Oku evolves in small, verifiable vertical slices while preserving three invariants:
1. **Zero Electron / Chromium / Node.js overhead** — single native Rust binary + thin Luau launcher.
2. **Native `omp.session` parity inside Tern** — every UI change is verified against headless TSP document contracts (`tests/support/tsp_doc.rs`).
3. **Evidence-backed pedagogy** — every agent/prompt/RPC change is locked down by deterministic wire tests (`tests/eval_mock.rs`) and live `omp` Expected-vs-Actual prompt evals (`oku eval`).

---

## Shipped

### v0.1 — Core Pedagogical Loop & Storage
- [x] Bundled SQLite WAL + FTS5 schema (`sessions`, `messages`, `propositions`, `chains`, `provenance`, `extraction_coverage`) + idempotent LearnHarness import/export
- [x] Pure Rust cycle-free Mermaid Plan DAG parser/validator & `probe → plan → teach` / `practice` domain state machine
- [x] Zero-Tokio `omp --mode rpc` + in-process `set_host_tools` backend & thin Tern `plugin/window.luau` launcher
- [x] Initial `tern-sdk` Session & Knowledge Graph Surface UI

### v0.2 — `omp 19.8.9` Parity, Full `omp.session` UI & Debug/Eval Harness
- [x] **Headless `SessionEngine<B: AgentBackend>` + JSONL Trace Logger** (`--trace`, `OKU_TRACE`, `oku trace inspect`)
- [x] **2-Tier Prompt Eval Harness:** deterministic wire/engine suite (`tests/eval_mock.rs`) + 6 live `omp` Expected-vs-Actual scenarios (`oku eval -v --trace-dir`)
- [x] **Live `omp 19.8.9` RPC parity:** `toolName`, `label` + `loadMode: "essential"`, `preserve_order` tool schemas, `response`/`prompt_result` `id`-matched race safety, `message_start`/`message_end` usage HUD, `extension_ui_request` auto-cancel, per-session `omp-sessions/<id>/`, `probe_done` context handoff, full `oku resume` hydration
- [x] **Full Pedagogical Doctrine & `--model @smol` Auditor Extraction:** LearnHarness-grade Prober/Teacher/Practitioner prompts, Mermaid edge-case fixes & version bumping, Extractor (with graph-so-far digest) → FTS5 + LLM Auditor → Merger
- [x] **Full `omp.session` UI Parity:** `omp.*` data-roles, collapsible `omp.thinking.live`/`omp.thinking`, `dock` `omp.working` & `omp.editor` (meter/effort/usage), right-docked `omp.overlay.plan`, `omp.overlay.ask` (`omp.ask.form` + `omp.actions` padding, sans-serif rounded Field inputs, clickable Markdown/KaTeX option rows + inline LaTeX normalization), `1`–`9` / `←`–`→` / double-`Esc` / slash commands, `session.settle`, readline/undo/history `TextBuffer`, and headless TSP contract tests (`56/56` passing)

---

## Next Milestones (Step-by-Step)

### Milestone 1 (v0.3) — Live Session Controls & Ergonomics
Goal: Make switching models, sessions, and inspecting background work effortless without leaving the active Tern pane.
- [ ] **1.1 Live `/model` & `/thinking` RPC switching:** Wire `/model` and `/thinking` (and clickable model/effort HUD controls) directly to `omp --mode rpc` `set_model` / `set_thinking_level` + interactive picker overlay (instead of restart-only).
- [ ] **1.2 Interactive `Oku: Resume` Session Picker:** Show a filterable Tern overlay list of saved sessions (kind, phase, title, last updated, proposition count) with resume, rename, and delete actions.
- [ ] **1.3 Turn Footer Actions & Plan Jump:** Add `omp.user.tools` & `omp.turn.usage` hover actions (Copy markdown, exact input/output tokens & tok/s) and clicking a Plan DAG node in `Ctrl+P` scrolls/highlights its tagged teaching turns.
- [ ] **1.4 Live Background Extraction Status:** Run `--model @smol` extraction asynchronously inside active `teach` sessions once uncovered prose crosses `4096` tokens, showing a subtle non-blocking HUD indicator and auto-refreshing the Graph drawer.

### Milestone 2 (v0.4) — Study Sources, Visual Subgraphs & Interleaved Practice
Goal: Ground learning sessions in your own files and make the Knowledge Graph genuinely visual and actionable.
- [ ] **2.1 Local Source Ingestion (`oku learn --file <path>`):** Attach Markdown, source code, or plain-text notes as `sources` in `oku.db` so Prober/Teacher can cite sections directly and provenance links extracted propositions back to source files.
- [ ] **2.2 Visual Mermaid Subgraph in `Oku: Graph`:** Render a 1-hop/2-hop native Mermaid neighborhood diagram inside the selected proposition's detail card alongside clickable premise/conclusion pills.
- [ ] **2.3 Mastery-Free Practice Queue (`oku practice --due`):** Recommend practice targets using provenance recency, unpracticed chains, and recorded `retest` flags from `conclude` — without introducing mastery scores or error nodes.
- [ ] **2.4 Expanded Eval Coverage:** Add live eval cases for multi-turn compaction recovery, code-reading pedagogy, Turkish & English math-heavy derivations, and automated headless `surface-play` golden snapshot checks.

### Milestone 3 (v0.5) — Multi-Agent Backend (ACP) & Distribution
Goal: Decouple from a single agent binary and streamline installation and sharing.
- [ ] **3.1 ACP `AgentBackend` Adapter:** Implement `AgentBackend` over Agent Client Protocol (`claude`, `codex`, `agy`, etc.) per [ADR 0003](docs/adr/0003-omp-rpc-host-tools-backend.md) so Oku runs seamlessly on any ACP-compatible coding agent.
- [ ] **3.2 Obsidian / Markdown Vault Export:** `oku export --format obsidian <dir>` emitting linked proposition notes (`[[wikilinks]]` from reasoning chains) and session summaries.
- [ ] **3.3 CI & Prebuilt Release Binaries:** GitHub Actions workflow (`cargo test`, `cargo clippy --all-targets -- -D warnings`, headless TSP checks) and tagged Linux/macOS release tarballs.
