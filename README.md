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

Inspired by the pedagogy of [LearnHarness](https://github.com/amosblomqvist/learnharness), Oku is a clean-room MIT-licensed Rust implementation that compiles to a single **~7 MB** binary.

## Why Oku?

- **Zero Electron weight:** Single native Rust binary (~7 MB release build), instant startup, GPU-rendered natively by Tern.
- **Reuses your `omp` setup as-is:** Spawns local `omp --mode rpc` with in-process `set_host_tools`. All your existing `~/.omp` providers, OAuth/subscriptions, models, presets, and thinking settings work out of the box.
- **Native `omp.session` aesthetic:** Renders with Tern's `chat(true)` + `omp.session` role, matching your Tern theme, typography, folding thought blocks, and chat style.
- **Single-file local storage:** Bundled SQLite (`rusqlite` + WAL + FTS5) at `~/.local/share/oku/oku.db` for atomic durability and instant full-text search.

## How It Works

1. **Measure (`probe`):** Before teaching begins, Oku brackets where your solid understanding ends using diagnostic multiple-choice (`probe`) or free-recall (`recall`) questions with optional **thinking fields** and 6-stop **confidence calibration** (`0% / 30% / 50% / 70% / 90% / 100%`, hidden on *"I don't know"*).
2. **Plan (`plan_init`):** Once probing concludes (`probe_done`), Oku builds a validated, cycle-free **Mermaid DAG** rendered natively in the collapsible side drawer (`Ctrl+P`). Node statuses (`current`, `visited`, `upcoming`) are derived deterministically from tagged questions.
3. **Teach (`quiz` / `explain`):** One reasoning step at a time with `predict` questions (open before teaching) and `check` questions (behind a reveal gate after teaching), plus streaming Markdown and TeX math.
4. **Practice (`problem` → `conclude`):** Focused single-slot practice problems across `recall`, `discrimination`, and `composition` modes with commit-before-pose `modelSolution` and structured `missClass` / `retest` feedback.
5. **Knowledge Graph:** Background `--smol` extraction folds uncovered tutor prose into propositions and reasoning chains (no mastery scores — only true claims and derivations), browsable in a master-detail explorer (`Oku: Graph`).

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
| `OMP_BIN` | Explicit `omp` binary path | `omp` on `PATH` |

## Usage

### Inside Tern (Command Palette)

| Command | Action |
| --- | --- |
| **Oku: Learn** | Open a teaching session in a right split |
| **Oku: Learn (New Tab)** | Open a teaching session in a new tab |
| **Oku: Practice** | Start a structured practice session |
| **Oku: Resume** | Resume the most recent saved session |
| **Oku: Graph** | Open the master-detail Knowledge Graph explorer |

### CLI Commands (work outside Tern too)

```sh
# Interactive sessions (run inside Tern)
oku learn "HTTP/3 and QUIC stream multiplexing"
oku learn --mechanics explain "Rust ownership and borrowing"
oku practice "TCP head-of-line blocking vs QUIC"
oku resume [SESSION_ID]
oku graph

# Management commands (work in any terminal)
oku config
oku sessions [--json]
oku import learnharness /path/to/learnharness/data
oku export ./backup
```

### Keyboard Shortcuts

| Shortcut | Context | Action |
| --- | --- | --- |
| `Ctrl+P` | Session | Toggle Plan (Mermaid DAG) / Graph side drawer |
| `Ctrl+Enter` | Question / Problem | Submit answer and thinking note |
| `Tab` / `⇧Tab` | Session | Cycle focus between composer, answer, and thinking field |
| `Esc` | Session | Abort active `omp` turn, close drawer, or exit |
| `/` | Graph | Focus search filter |
| `j` / `k` or `↑` / `↓` | Graph | Navigate propositions |

## Development

```sh
cargo test
cargo clippy --all-targets
cargo build --release
```

## Documentation

- [Technical & Product Spec](docs/spec.md)
- [UI Layout & Interaction Prototype](docs/ui-prototype.md)
- [Domain Glossary (`GLOSSARY.md`)](GLOSSARY.md)
- Architecture Decision Records: [ADR 0001](docs/adr/0001-direct-tern-sdk-pty-over-luau-block.md) · [ADR 0002](docs/adr/0002-sqlite-wal-fts5-storage.md) · [ADR 0003](docs/adr/0003-omp-rpc-host-tools-backend.md)

## License

[MIT](LICENSE) © 2026 c4kar
