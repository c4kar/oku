<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Oku icon">
</p>

<h1 align="center">Oku</h1>

<p align="center">
  <strong>An Electron-free, Tern-native pedagogical learning harness driven by <a href="https://omp.sh">omp</a>.</strong>
</p>

<p align="center">
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-DEA584?style=flat&colorA=222222&logo=rust&logoColor=white" alt="Rust"></a>
  <a href="https://stencil.so/tern"><img src="https://img.shields.io/badge/Tern-Surface_Protocol-34E4C9?style=flat&colorA=222222" alt="Tern Surface Protocol"></a>
  <a href="https://www.sqlite.org"><img src="https://img.shields.io/badge/SQLite-WAL_%2B_FTS5-8F9BFF?style=flat&colorA=222222" alt="SQLite WAL + FTS5"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-58A6FF?style=flat&colorA=222222" alt="MIT License"></a>
</p>

<p align="center">
  <strong>English</strong> · <a href="README.tr.md">Türkçe</a>
</p>

---

**Oku** (from the Turkish *okumak*, "to read / study") brings a structured, mastery-free pedagogical learning loop and persistent Knowledge Graph natively into the [Tern](https://stencil.so/tern) neoterminal — powered by your existing [`omp`](https://omp.sh) agent setup, with zero Electron, Chromium, or Node.js overhead.

Inspired by the pedagogy of [LearnHarness](https://github.com/amosblomqvist/learnharness), Oku is a clean-room MIT-licensed Rust implementation that compiles to a single **~8 MB** binary.

## Why Oku?

- **Zero Electron weight:** Single native Rust binary (~8 MB release build), instant startup, GPU-rendered natively by Tern.
- **Reuses your `omp` setup as-is:** Spawns local `omp --mode rpc` (v19+) with in-process `set_host_tools`. All your existing `~/.omp` providers, OAuth/subscriptions, models, presets, and thinking settings work out of the box.
- **Native `omp.session` aesthetic:** Renders with full `omp.*` Surface roles (`omp.welcome`, `omp.user`, `omp.assistant`, collapsible `omp.thinking.live`/`omp.thinking`, `omp.tool.*`, `omp.working`, `omp.editor` + context meter & effort ring, `omp.overlay.ask`, and right-docked `omp.overlay.plan`), matching your Tern theme and typography.
- **Single-file local storage:** Bundled SQLite (`rusqlite` + WAL + FTS5) at `~/.local/share/oku/oku.db` for atomic durability, full session resume hydration, and instant full-text search.
- **Built-in debug trace & prompt eval harness:** Zero-overhead JSONL wire/engine tracing (`--trace` / `OKU_TRACE` / `oku trace inspect`) plus a 2-tier Expected-vs-Actual eval suite (`tests/eval_mock.rs` + live `oku eval`).

## How It Works

1. **Measure (`probe`):** Before teaching begins, Oku brackets where your solid understanding ends using diagnostic multiple-choice (`probe`, with clickable Markdown/KaTeX options) or free-recall (`recall`) questions with optional sans-serif **thinking fields** and 6-stop **confidence calibration** (`0% / 30% / 50% / 70% / 90% / 100%`, hidden on *"I don't know"*).
2. **Plan (`plan_init`):** Once probing concludes (`probe_done`), Oku hands structured strand assessments to the Teacher and builds a validated, cycle-free **Mermaid DAG** rendered natively in the right-docked overlay drawer (`Ctrl+P`). Node statuses (`current`, `visited`, `upcoming`) are derived deterministically from tagged questions.
3. **Teach (`quiz` / `explain`):** One reasoning step at a time with `predict` questions (open before teaching) and `check` questions (behind a reveal gate after teaching), plus streaming Markdown and TeX math.
4. **Practice (`problem` → `conclude`):** Focused single-slot practice problems across `recall`, `discrimination`, and `composition` modes with hint ladder `R0–R5`, commit-before-pose `modelSolution` (revealed on `conclude`), and structured `missClass` / `rung` / `retest` feedback.
5. **Knowledge Graph:** Background `--model @smol` extraction runs a 3-stage pipeline (**Extractor** with graph-so-far digest → **FTS5 + LLM Auditor** equivalence check → deterministic Rust **Merger**) to fold uncovered tutor prose into propositions and reasoning chains (no mastery scores — only true claims and derivations), browsable in a master-detail explorer (`Oku: Graph`).

## Architecture

```mermaid
flowchart LR
    U[User / Tern Palette] --> W[window.luau Launcher]
    W -->|cx.layout:split / new_tab| PTY[Tern PTY Pane]
    PTY <-->|TSP / APC| OKU[oku Rust Binary]
    OKU <-->|SQLite WAL + FTS5| DB[(~/.local/share/oku/oku.db)]
    OKU <-->|stdio NDJSON: --mode rpc + set_host_tools| OMP[omp v19+]
    OMP <-->|existing auth / model / thinking| PROV[Your Providers]
```

- **Thin Luau launcher (`plugin/`):** Adds Tern palette commands without proxying frames or limiting throughput ([ADR 0001](docs/adr/0001-direct-tern-sdk-pty-over-luau-block.md)).
- **SQLite WAL + FTS5 storage:** Single-file durability with one-way idempotent LearnHarness import and JSONL/JSON export ([ADR 0002](docs/adr/0002-sqlite-wal-fts5-storage.md)).
- **`omp --mode rpc` + `set_host_tools`:** In-process pedagogical tools with zero extra MCP server process ([ADR 0003](docs/adr/0003-omp-rpc-host-tools-backend.md)).

## Installation

### Prerequisites
- [Tern](https://stencil.so/tern)
- [omp](https://omp.sh) (configured with your preferred provider/model)
- [Rust](https://rustup.rs) (to build from source)

### Install binary & Tern plugin

```sh
# 1. Install the Rust binary onto your PATH
cargo install --git https://github.com/c4kar/oku

# Or from a local clone:
cargo install --path .

# 2. Install the thin Tern Luau launcher
tern plugin install github.com/c4kar/oku/plugin

# Or from a local clone:
tern plugin install ./plugin
```

### Environment Variables

| Variable | Description | Default |
| --- | --- | --- |
| `OKU_DATA_DIR` | Override directory for `oku.db` and `omp-sessions/` | `~/.local/share/oku` |
| `OKU_BIN` | Explicit `oku` binary path used by `window.luau` | `oku` on `PATH` |
| `OMP_BIN` | Explicit `omp` binary path | `omp` on `PATH` (also checks `~/.local/bin`, `~/.bun/bin`) |
| `OKU_TRACE` | Write structured JSONL RPC/engine trace logs to a file | Disabled |

## Usage

### Inside Tern (Command Palette)

| Command | Action |
| --- | --- |
| **Oku: Learn** | Open a teaching session in a right split |
| **Oku: Learn (New Tab)** | Open a teaching session in a new tab |
| **Oku: Practice** | Start a structured practice session |
| **Oku: Resume** | Resume the most recent saved session |
| **Oku: Graph** | Open the master-detail Knowledge Graph explorer (new tab) |
| **Oku: Graph (Split)** | Open the Knowledge Graph explorer in a right split |

### CLI Commands (work outside Tern too)

```sh
# Interactive sessions (run inside Tern; add --trace <file.jsonl> to debug)
oku learn "HTTP/3 and QUIC stream multiplexing"
oku learn --mechanics explain "Rust ownership and borrowing"
oku practice "TCP head-of-line blocking vs QUIC"
oku resume [SESSION_ID]
oku graph

# Management, debugging & prompt evaluation (work in any terminal)
oku config
oku sessions [--json]
oku import learnharness /path/to/learnharness/data
oku export ./backup
oku eval [-v] [--case <id>] [--model M] [--thinking T] [--trace-dir <dir>] [--json]
oku trace inspect /tmp/oku-trace.jsonl [--json]
```

### Keyboard Shortcuts & Slash Commands

| Shortcut | Context | Action |
| --- | --- | --- |
| `1`–`9` | Question dialog | Select multiple-choice option (last option is *"I don't know"*) |
| `←` / `→` | Question dialog | Adjust 6-stop confidence (`0%`–`100%`) |
| `Ctrl+Enter` | Question / Problem | Submit answer and thinking note |
| `Tab` / `⇧Tab` | Session | Cycle focus between options, answer, thinking field, and composer |
| `Ctrl+P` | Session | Toggle Plan (Mermaid DAG) / Graph right-docked overlay |
| `Esc` | Session | Abort active `omp` turn, close overlay, or double-`Esc` to exit |
| `Ctrl+A/E/U/K/W/Y`, `Alt+←/→` | Composer / Field | Readline navigation, word kill, yank, undo/redo, prompt history |
| `/` | Graph | Focus search filter (Turkish & ASCII case-insensitive) |
| `j` / `k` or `↑` / `↓` | Graph | Navigate propositions |

Composer slash commands: `/model`, `/thinking`, `/phase`, `/plan`, `/graph`, `/quit`.

## Debugging & Prompt Evals

Oku ships with a deterministic + live debugging workflow:

```sh
# Fast offline suite (unit + store + extraction + mock omp 19.8.9 wire + headless TSP UI tests)
cargo test
cargo clippy --all-targets -- -D warnings

# Live omp prompt-eval suite (Expected vs Actual checks + JSONL trace per scenario)
oku eval -v --trace-dir /tmp/oku-eval

# Inspect a recorded session or eval trace for anomalies
oku trace inspect /tmp/oku-eval/probe_tr_handoff_and_plan.jsonl

# Release build
cargo build --release
```

## Documentation

- [Roadmap](ROADMAP.md)
- [Technical & Product Spec](docs/spec.md)
- [UI Layout & Interaction Prototype](docs/ui-prototype.md)
- [Domain Glossary (`GLOSSARY.md`)](GLOSSARY.md)
- Architecture Decision Records: [ADR 0001](docs/adr/0001-direct-tern-sdk-pty-over-luau-block.md) · [ADR 0002](docs/adr/0002-sqlite-wal-fts5-storage.md) · [ADR 0003](docs/adr/0003-omp-rpc-host-tools-backend.md)

## License

[MIT](LICENSE) © 2026 c4kar
