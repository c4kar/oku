# Oku — Teknik ve Ürün Spesifikasyonu (v1)

> Electron ağırlığı olmayan, Tern native hızında ve `omp` (oh-my-pi) estetiğinde çalışan pedagojik öğrenme ortamı.

## 1. Ürün Özeti ve Hedefler

- **Amaç:** Kodlama agent'ı `omp`'yi kod yazmak yerine **etkili öğrenme** için (Measure → Plan → Teach → Practice + kalıcı Knowledge Graph) kullanmak.
- **Tasarım ilkeleri:**
  1. Sıfır Electron / Chromium / Node.js çalışma zamanı.
  2. Mevcut `~/.omp` provider, OAuth/abonelik, model, preset ve thinking ayarlarını doğrudan kullanma.
  3. Tern içinde yerel `omp` sohbetleriyle birebir aynı görünüm (`omp.session` rolü).
  4. Clean-room MIT/Apache-2.0 uyumlu Rust implementasyonu.

## 2. Sistem Mimarisi

Bkz. [ADR 0001](adr/0001-direct-tern-sdk-pty-over-luau-block.md), [ADR 0002](adr/0002-sqlite-wal-fts5-storage.md), [ADR 0003](adr/0003-omp-rpc-host-tools-backend.md).

```mermaid
flowchart LR
    U[Kullanıcı / Tern Komut Paleti] --> W[window.luau Wrapper]
    W -->|cx.layout:split / new_tab| PTY[Tern PTY Pane]
    PTY <-->|TSP / APC| OKU[oku Rust Binary]
    OKU <-->|SQLite WAL + FTS5| DB[(~/.local/share/oku/oku.db)]
    OKU <-->|stdio NDJSON: --mode rpc + set_host_tools| OMP[omp v19+]
    OMP <-->|mevcut auth / model / thinking| PROV[Kullanıcının Provider'ları]
```

- **Luau Wrapper (`plugin/`):** İnce `window.luau`; 4 komut (`Oku: Learn`, `Oku: Practice`, `Oku: Resume`, `Oku: Graph`), varsayılan sağa `split`, binary keşfi `OKU_BIN` → `PATH`.
- **Rust Binary (`oku`):** Hem etkileşimli Tern Surface App (`oku learn`, `oku practice`, `oku resume`, `oku graph`), hem de Tern dışında çalışan yönetim CLI'ı (`oku import learnharness <dir>`, `oku export <out>`, `oku sessions`, `oku config`).

## 3. Depo ve Klasör Düzeni

```text
oku/
├── Cargo.toml
├── src/
│   ├── main.rs            # CLI (clap) + mod yönlendirme
│   ├── domain/            # Faz makinesi, Plan DAG/Mermaid parser, soru & pratik tipleri
│   ├── store/             # rusqlite (WAL + FTS5), migrations, LearnHarness importer/exporter
│   ├── agent/             # AgentBackend trait + omp --mode rpc client + host_tools handler
│   ├── extract/           # Arka plan --smol extraction pipeline (extractor → auditor → merger)
│   ├── prompts/           # Clean-room prober, teacher, practitioner, extractor, auditor prompt'ları
│   └── ui/                # tern-sdk Surface App, omp.session bileşenleri, klavye yöneticisi
└── plugin/
    ├── plugin.toml
    └── window.luau        # İnce Tern launcher
```

## 4. Veri Modeli ve SQLite Şeması

Konum: `${OKU_DATA_DIR:-~/.local/share/oku}/oku.db` (bundled `rusqlite`, `PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;`).

- **`sessions`**: `id TEXT PK`, `kind TEXT CHECK(kind IN ('teach','practice'))`, `title TEXT`, `phase TEXT`, `mechanics TEXT CHECK(mechanics IN ('mc','explain'))`, `plan_json TEXT`, `omp_session_id TEXT`, `created_at TEXT`, `updated_at TEXT`
- **`messages`**: `id TEXT PK`, `session_id TEXT FK`, `seq INTEGER`, `role TEXT`, `kind TEXT`, `payload_json TEXT`, `created_at TEXT`
- **`messages_fts`**: `VIRTUAL TABLE ... USING fts5(content, session_id UNINDEXED, message_id UNINDEXED)`
- **`propositions`**: `id TEXT PK`, `name TEXT NOT NULL`, `statement TEXT NOT NULL`, `created_at TEXT NOT NULL`
- **`proposition_aliases`**: `proposition_id TEXT FK`, `alias TEXT NOT NULL`, `PRIMARY KEY(proposition_id, alias)`
- **`chains`**: `id TEXT PK`, `conclusion_id TEXT FK`, `chain_key TEXT UNIQUE NOT NULL`, `created_at TEXT NOT NULL`
- **`chain_premises`**: `chain_id TEXT FK`, `premise_id TEXT FK`, `PRIMARY KEY(chain_id, premise_id)`
- **`provenance`**: `entity_kind TEXT CHECK(entity_kind IN ('prop','chain'))`, `entity_id TEXT`, `source_id TEXT`, `message_id TEXT`, `ord INTEGER`, `PRIMARY KEY(entity_kind, entity_id, source_id, message_id)`
- **`sources`**: `id TEXT PK`, `kind TEXT CHECK(kind IN ('chat','file','lh_import'))`, `label TEXT`, `path TEXT`, `created_at TEXT`
- **`extraction_coverage`**: `session_id TEXT`, `message_id TEXT`, `fingerprint TEXT`, `tokens INTEGER`, `folded_at TEXT`, `PRIMARY KEY(session_id, message_id)`
- **İnvariantlar:** Mastery/puan/hata düğümü tutulmaz. Kenarlar ve çok-öncüllü `⟹` düğümleri sorgu anında `chains` + `chain_premises`'ten türetilir. Doğum oturumu `provenance` tablosundaki en düşük `ord` değeridir.
- **Tek yönlü LearnHarness import (`oku import learnharness <dir>`):** `format.json` (`version <= 1` doğrulaması), `nodes.jsonl` + `chains.jsonl` (zorunlu), `sources.json`, `chats/*.json`, `source-organization.json` (opsiyonel). Tekrar çalıştırıldığında idempotenttir; asılı zincirleri atlar ve raporlar.

## 5. Pedagojik Durum Makinesi ve Host Tool'lar

### Faz Geçişleri
- **`teach`:** `probe ──(temiz probe_done)──► plan ──(ilk nodeId etiketli quiz/explain)──► teach`.
- **`practice`:** Tek aktif problem kapısı (`idle ↔ active`), `conclude` sonrası `idle`.
- **Plan DAG:** `plan_init` sıkı Mermaid alt kümesi (`graph`/`flowchart`, `^[a-z0-9]+([_-][a-z0-9]+)*$`, `-->`/`==>`/`-.->`, çevrimsiz ve self-loop yasak) alır, toptan günceller. Düğüm durumları (`current`, `visited`, `upcoming`) transkriptteki etiketli soru çağrılarından türetilir.

### `set_host_tools` Araç Seti

| Faz | Araçlar | Davranış |
| --- | --- | --- |
| **Prober** | `probe` (veya `recall`), `ask_user_question`, `probe_done`, `list_sessions`, `list_propositions`, `query_sessions`, `grep_sessions` | Soru aracı öğrenen cevabını bekler (`host_tool_result` kullanıcı gönderince döner). `probe_done` fazı `plan`'a geçirir. |
| **Teacher** | `plan_init`, `quiz` (veya `explain`), `ask_user_question`, `query_sessions`, `grep_sessions` | `quiz`/`explain` başında `type` (`predict`\|`check`) ve `nodeId` zorunlu. `predict` açık, `check` öğretim sonrası açılır. |
| **Practitioner** | `problem`, `conclude`, `list_sessions`, `list_propositions`, `query_sessions`, `grep_sessions` | `problem` (`statement`, `mode`: `recall`\|`discrimination`\|`composition`, gizli `modelSolution`, opsiyonel `target[]`). `conclude` (`outcome`, `verdict`, `missClass`, `retest`). |

- **Soru ve thinking kanalları:** Çoktan seçmelide (`probe`/`quiz`) deterministik shuffle (`toolCallId` seed), otomatik "Bilmiyorum", istemci tarafı exact-set değerlendirme ve 6 kademeli güven (`0/30/50/70/90/100`, "Bilmiyorum"da gizli). Açık uçluda (`recall`/`explain`/`problem`) commit-before-pose. Her soru kartında tek opsiyonel `thinking` alanı.

## 6. Agent Entegrasyonu (`omp --mode rpc`)

- **Spawn bayrakları:**
  `omp --mode rpc --no-extensions --no-skills --no-rules --no-lsp --no-context-files --no-tools --tools read,grep,glob --system-prompt <phase_prompt> --session-dir ~/.local/share/oku/omp-sessions [--model M] [--thinking T] [--continue]`
- **Başlatma:** `set_host_tools` (fazın araç tanımları) + `set_event_filter` (`["agent_start","agent_end","message_update","message_end","tool_execution_start","tool_execution_end"]`, `messageUpdates: "delta"`).
- **Faz değişiminde (`probe → plan/teach`):** `probe_done` sonrası sistem prompt'u ve `set_host_tools` seti güncellenerek Teacher fazına geçilir (temiz bir `omp` süreci/tur el sıkışmasıyla).
- **Context & compaction:** Ana oturum compaction yönetimi `omp`'nin yerleşik compaction mekanizmasına bırakılır; tam kalıcı transkript ise her zaman SQLite `oku.db`'dedir.
- **Arka plan Knowledge Graph çıkarımı (`--smol`):** Yalnızca `teach` oturumlarında, çıkarılmamış öğretmen metni `>= 4096` tahmini tokene ulaştığında tek-uçuşlu (single-flight) arka plan `omp --mode rpc --smol --no-session --no-tools` görevi çalışır: **Extractor** (önerme + zincir çıkarımı) → **Auditor** (FTS5 adayları üzerinden eşdeğerlik birleştirme) → deterministik Rust **Merger** (`oku.db` transaction + `extraction_coverage` kaydı).

## 7. Surface UI ve Klavye Sözleşmesi

Detaylı wireframe, klavye haritası ve `Session::waker()` render döngüsü: [ui-prototype.md](ui-prototype.md).

## 8. Hata Kurtarma, Performans ve Doğrulama

- **Performans bütçeleri:** Soğuk başlangıçtan ilk çizime `< 100 ms` (Electron/Node yok); `oku.db` açılışı `< 10 ms`; streaming kare birleştirme `tern-sdk` `CREDITS = 2` ile.
- **Akış kesintisi / daemon restart:** Her kabul edilen kullanıcı girişi, soru cevabı ve tamamlanan asistan mesajı anında SQLite'a yazılır. Yarım kalan stream `abort` sonrası kısmi içerik korunur; daemon crash sonrası `Oku: Resume` / `oku resume` oturumu `oku.db` + `omp` session ID'sinden geri yükler.
- **Doğrulama stratejisi:**
  1. `cargo test`: Mermaid DAG parser/validator, faz makinesi, SQLite migrations, FTS5 arama, LearnHarness idempotent import, mock `omp --mode rpc` NDJSON protokol testleri.
  2. `tern-sdk` headless view/reconcile testleri.
  3. Canlı Tern smoke testi (`omp.session` çizimi + gerçek `omp` oturumu + `window.luau` launcher).

## 9. Uygulama Fazları (Build Roadmap)

1. **Faz 1 — İskelet & Depolama:** `oku` Cargo projesi, bundled `rusqlite` WAL/FTS5 şeması, CLI (`import learnharness`, `export`, `sessions`, `config`), birim testler.
2. **Faz 2 — Pedagojik Motor & `omp` RPC:** `domain/` (faz makinesi, Mermaid DAG validator, soru/pratik kontratları), `agent/` (`AgentBackend` trait + `omp --mode rpc` + `set_host_tools`), `prompts/`, mock RPC testleri.
3. **Faz 3 — Tern Surface UI:** `tern-sdk` entegrasyonu, `omp.session` rolü + `chatPart`/`composerPart`, soru/güven/thinking kartı, Plan & Graph paneli, klavye yönetimi.
4. **Faz 4 — Extraction & Tern Plugin:** `--smol` arka plan extraction pipeline (extractor → auditor → merger), `plugin/plugin.toml` + `plugin/window.luau`, uçtan uca canlı Tern doğrulaması.
