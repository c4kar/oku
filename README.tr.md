<p align="center">
  <img src="assets/icon.png" width="128" height="128" alt="Oku ikonu">
</p>

<h1 align="center">Oku</h1>

<p align="center">
  <strong><a href="https://omp.sh">omp</a> destekli, Electron'suz ve Tern-yerel pedagojik öğrenme ortamı.</strong>
</p>

<p align="center">
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-DEA584?style=flat&colorA=222222&logo=rust&logoColor=white" alt="Rust"></a>
  <a href="https://stencil.so/tern"><img src="https://img.shields.io/badge/Tern-Surface_Protocol-34E4C9?style=flat&colorA=222222" alt="Tern Surface Protocol"></a>
  <a href="https://www.sqlite.org"><img src="https://img.shields.io/badge/SQLite-WAL_%2B_FTS5-8F9BFF?style=flat&colorA=222222" alt="SQLite WAL + FTS5"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/Lisans-MIT-58A6FF?style=flat&colorA=222222" alt="MIT Lisansı"></a>
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>Türkçe</strong>
</p>

---

**Oku** (Türkçedeki *okumak* fiilinden), yapılandırılmış bir öğrenme döngüsünü ve kalıcı Bilgi Grafiğini (Knowledge Graph) doğrudan [Tern](https://stencil.so/tern) neoterminaline taşıyan hafif bir öğrenme aracıdır. Electron, Chromium veya Node.js ağırlığı olmadan mevcut [`omp`](https://omp.sh) kurulumunu kullanarak çalışır.

[LearnHarness](https://github.com/amosblomqvist/learnharness) pedagojisinden ilham alan Oku, sıfırdan (clean-room) MIT lisanslı Rust olarak yazılmıştır ve tek bir **~8 MB** binary olarak derlenir.

## Neden Oku?

- **Sıfır Electron ağırlığı:** Tek native Rust binary (~8 MB release), anında başlangıç ve Tern üzerinden GPU ile yerel çizim.
- **Mevcut `omp` düzeninle sıfır ek kurulum:** Yerel `omp --mode rpc` (v19+) sürecini `set_host_tools` ile çalıştırır. `~/.omp` altındaki tüm provider'ların, abonelik/OAuth bağlantıların, modellerin, preset'lerin ve thinking ayarların doğrudan devralınır.
- **Birebir `omp.session` estetiği:** Tam `omp.*` Surface rolleriyle (`omp.welcome`, `omp.user`, `omp.assistant`, katlanabilir `omp.thinking.live`/`omp.thinking`, `omp.tool.*`, `omp.working`, context meter & effort halkalı `omp.editor`, `omp.overlay.ask` ve sağa sabitli `omp.overlay.plan`) çizilir; yerel `omp` oturumlarınla birebir aynı görünür.
- **Tek dosyalık yerel depolama:** Bundled SQLite (`rusqlite` + WAL + FTS5) ile `~/.local/share/oku/oku.db` üzerinde hızlı tam metin arama, tam oturum devam ettirme (`oku resume`) ve atomik kalıcılık.
- **Yerleşik debug trace ve prompt eval sistemi:** Sıfır yüklü JSONL RPC/motor izleme (`--trace` / `OKU_TRACE` / `oku trace inspect`) ve 2 katmanlı Beklenen vs Gerçek karşılaştırma paketi (`tests/eval_mock.rs` + canlı `oku eval`).

## Nasıl Çalışır?

1. **Ölçme (`probe`):** Öğretim başlamadan önce çoktan seçmeli (`probe`, tıklanabilir Markdown/KaTeX seçenekli) veya açık uçlu (`recall`) sorularla sağlam anlayışının bittiği noktayı belirler. Her soruda opsiyonel sans-serif **düşünce alanı (`thinking`)** ve 6 kademeli **güven seçici** (`0% / 30% / 50% / 70% / 90% / 100%`, *"Bilmiyorum"* seçildiğinde gizlenir) bulunur.
2. **Planlama (`plan_init`):** Ölçme tamamlanınca (`probe_done`), yapılandırılmış değerlendirme Teacher'a devredilir ve çevrimsiz, doğrulanmış bir **Mermaid DAG** planı sağa sabitli overlay panelinde (`Ctrl+P`) yerel olarak çizilir. Düğüm durumları (`current`, `visited`, `upcoming`) etiketli sorulardan deterministik türetilir.
3. **Öğretim (`quiz` / `explain`):** Her adımda tek bir akıl yürütme sıçraması; öğretim öncesi açık `predict` ve öğretim sonrası açılır `check` soruları, streaming Markdown ve TeX math ile.
4. **Pratik (`problem` → `conclude`):** `recall`, `discrimination` ve `composition` modlarında tek aktif problem kapısı, `R0–R5` ipucu merdiveni, önceden kilitlenip `conclude` anında açılan `modelSolution` (commit-before-pose) ve yapılandırılmış `missClass` / `rung` / `retest` geri bildirimi.
5. **Bilgi Grafiği (Knowledge Graph):** Öğretmen açıklamalarından `--model @smol` ile 3 aşamalı arka plan hattında (**Extractor** + mevcut grafik özeti → **FTS5 + LLM Auditor** eşdeğerlik denetimi → deterministik Rust **Merger**) çıkarılan önermeler ve akıl yürütme zincirleri (mastery skoru tutulmaz) master-detail gezgininde (`Oku: Graph`) keşfedilebilir.

## Mimari

```mermaid
flowchart LR
    U[Kullanıcı / Tern Komut Paleti] --> W[window.luau Başlatıcı]
    W -->|cx.layout:split / new_tab| PTY[Tern PTY Pane]
    PTY <-->|TSP / APC| OKU[oku Rust Binary]
    OKU <-->|SQLite WAL + FTS5| DB[(~/.local/share/oku/oku.db)]
    OKU <-->|stdio NDJSON: --mode rpc + set_host_tools| OMP[omp v19+]
    OMP <-->|mevcut auth / model / thinking| PROV[Provider'ların]
```

- **İnce Luau başlatıcı (`plugin/`):** Frame proxy'lemeden veya hız darboğazı yaratmadan Tern komut paletine giriş ekler ([ADR 0001](docs/adr/0001-direct-tern-sdk-pty-over-luau-block.md)).
- **SQLite WAL + FTS5 depolama:** Tek dosya kalıcılık, tek yönlü idempotent LearnHarness import ve JSONL/JSON export ([ADR 0002](docs/adr/0002-sqlite-wal-fts5-storage.md)).
- **`omp --mode rpc` + `set_host_tools`:** Ek MCP sunucu süreci olmadan süreç içi pedagojik araçlar ([ADR 0003](docs/adr/0003-omp-rpc-host-tools-backend.md)).

## Kurulum

### Gereksinimler
- [Tern](https://stencil.so/tern)
- [omp](https://omp.sh) (tercih ettiğin provider/model ile yapılandırılmış)
- [Rust](https://rustup.rs) (kaynaktan derlemek için)

### Binary ve Tern eklentisi kurulumu

```sh
# 1. Rust binary'sini PATH'e kur
cargo install --git https://github.com/c4kar/oku

# Veya yerel klondan:
cargo install --path .

# 2. İnce Tern Luau başlatıcı eklentisini kur
tern plugin install github.com/c4kar/oku/plugin

# Veya yerel klondan:
tern plugin install ./plugin
```

### Ortam Değişkenleri

| Değişken | Açıklama | Varsayılan |
| --- | --- | --- |
| `OKU_DATA_DIR` | `oku.db` ve `omp-sessions/` veri dizini | `~/.local/share/oku` |
| `OKU_BIN` | `window.luau` tarafından kullanılacak özel `oku` binary yolu | `PATH` üzerindeki `oku` |
| `OMP_BIN` | Özel `omp` binary yolu | `PATH` (ayrıca `~/.local/bin`, `~/.bun/bin`) |
| `OKU_TRACE` | Yapılandırılmış JSONL RPC/motor trace kayıt dosyası | Kapalı |

## Kullanım

### Tern İçinde (Komut Paleti)

| Komut | İşlev |
| --- | --- |
| **Oku: Learn** | Sağda split olarak yeni öğretim oturumu açar |
| **Oku: Learn (New Tab)** | Yeni sekmede yeni öğretim oturumu açar |
| **Oku: Practice** | Yapılandırılmış pratik oturumu başlatır |
| **Oku: Resume** | En son kaydedilen oturumu kaldığı yerden açar |
| **Oku: Graph** | Master-detail Knowledge Graph gezginini yeni sekmede açar |
| **Oku: Graph (Split)** | Knowledge Graph gezginini sağda split olarak açar |

### CLI Komutları (Tern dışında da çalışır)

```sh
# Etkileşimli oturumlar (Tern içinde çalıştırılır; debug için --trace <dosya.jsonl> eklenebilir)
oku learn "HTTP/3 ve QUIC akış çoklama"
oku learn --mechanics explain "Rust ownership ve borrowing kuralları"
oku practice "TCP head-of-line blocking ve QUIC farkı"
oku resume [OTURUM_ID]
oku graph

# Yönetim, debug ve prompt değerlendirme (her terminalde çalışır)
oku config
oku sessions [--json]
oku import learnharness /yol/to/learnharness/data
oku export ./yedek
oku eval [-v] [--case <id>] [--model M] [--thinking T] [--trace-dir <dir>] [--json]
oku trace inspect /tmp/oku-trace.jsonl [--json]
```

### Klavye Kısayolları ve Slash Komutları

| Kısayol | Bağlam | İşlev |
| --- | --- | --- |
| `1`–`9` | Soru diyaloğu | Çoktan seçmeli seçeneği seç (son seçenek *"Bilmiyorum"*) |
| `←` / `→` | Soru diyaloğu | 6 kademeli güven (`0%`–`100%`) değiştir |
| `Ctrl+Enter` | Soru / Problem | Cevabı ve düşünce notunu gönder |
| `Tab` / `⇧Tab` | Oturum | Seçenekler, cevap, düşünce alanı ve composer arasında odak geçişi |
| `Ctrl+P` | Oturum | Plan (Mermaid DAG) / Graph sağ overlay panelini aç/kapat |
| `Esc` | Oturum | Aktif `omp` turunu durdur, paneli kapat veya çift-`Esc` ile çık |
| `Ctrl+A/E/U/K/W/Y`, `Alt+←/→` | Composer / Alan | Readline hareketi, kelime silme, yank, geri al/yinele, geçmiş |
| `/` | Graph | Arama filtresine odaklan (Türkçe/ASCII büyük-küçük harf duyarsız) |
| `j` / `k` veya `↑` / `↓` | Graph | Önermeler arasında gezin |

Composer slash komutları: `/model`, `/thinking`, `/phase`, `/plan`, `/graph`, `/quit`.

## Debug ve Prompt Değerlendirme (Eval)

Oku yerleşik deterministik + canlı değerlendirme hattıyla gelir:

```sh
# Hızlı çevrimdışı test paketi (unit + store + extraction + mock omp 19.8.9 + headless TSP UI)
cargo test
cargo clippy --all-targets -- -D warnings

# Canlı omp prompt eval koşusu (Beklenen vs Gerçek kontroller + senaryo başına JSONL trace)
oku eval -v --trace-dir /tmp/oku-eval

# Kayıtlı oturum veya eval trace'ini anomali taramasıyla incele
oku trace inspect /tmp/oku-eval/probe_tr_handoff_and_plan.jsonl

# Release derlemesi
cargo build --release
```

## Dokümantasyon

- [Yol Haritası (`ROADMAP.md`)](ROADMAP.md)
- [Teknik ve Ürün Spesifikasyonu](docs/spec.md)
- [UI Yerleşimi ve Etkileşim Prototipi](docs/ui-prototype.md)
- [Alan Sözlüğü (`GLOSSARY.md`)](GLOSSARY.md)
- Mimari Karar Kayıtları: [ADR 0001](docs/adr/0001-direct-tern-sdk-pty-over-luau-block.md) · [ADR 0002](docs/adr/0002-sqlite-wal-fts5-storage.md) · [ADR 0003](docs/adr/0003-omp-rpc-host-tools-backend.md)

## Lisans

[MIT](LICENSE) © 2026 c4kar
