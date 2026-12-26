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

[LearnHarness](https://github.com/amosblomqvist/learnharness) pedagojisinden ilham alan Oku, sıfırdan (clean-room) MIT lisanslı Rust olarak yazılmıştır ve tek bir **~7 MB** binary olarak derlenir.

## Neden Oku?

- **Sıfır Electron ağırlığı:** Tek native Rust binary (~7 MB release), anında başlangıç ve Tern üzerinden GPU ile yerel çizim.
- **Mevcut `omp` düzeninle sıfır ek kurulum:** Yerel `omp --mode rpc` sürecini `set_host_tools` ile çalıştırır. `~/.omp` altındaki tüm provider'ların, abonelik/OAuth bağlantıların, modellerin, preset'lerin ve thinking ayarların doğrudan devralınır.
- **Birebir `omp.session` estetiği:** Tern'in `chat(true)` + `omp.session` rolüyle çizilir; tema, tipografi, katlanabilir düşünce blokları ve sohbet stili yerel `omp` oturumlarınla aynıdır.
- **Tek dosyalık yerel depolama:** Bundled SQLite (`rusqlite` + WAL + FTS5) ile `~/.local/share/oku/oku.db` üzerinde hızlı tam metin arama ve atomik kalıcılık.

## Nasıl Çalışır?

1. **Ölçme (`probe`):** Öğretim başlamadan önce çoktan seçmeli (`probe`) veya açık uçlu (`recall`) sorularla sağlam anlayışının bittiği noktayı belirler. Her soruda opsiyonel **düşünce alanı (`thinking`)** ve 6 kademeli **güven seçici** (`0% / 30% / 50% / 70% / 90% / 100%`, *"Bilmiyorum"* seçildiğinde gizlenir) bulunur.
2. **Planlama (`plan_init`):** Ölçme tamamlanınca (`probe_done`), çevrimsiz ve doğrulanmış bir **Mermaid DAG** planı oluşturulur ve sağ panelde (`Ctrl+P`) yerel olarak çizilir. Düğüm durumları (`current`, `visited`, `upcoming`) etiketli sorulardan deterministik türetilir.
3. **Öğretim (`quiz` / `explain`):** Her adımda tek bir akıl yürütme sıçraması; öğretim öncesi açık `predict` ve öğretim sonrası açılır `check` soruları, streaming Markdown ve TeX math ile.
4. **Pratik (`problem` → `conclude`):** `recall`, `discrimination` ve `composition` modlarında tek aktif problem kapısı, önceden kilitlenen `modelSolution` (commit-before-pose) ve yapılandırılmış `missClass` / `retest` geri bildirimi.
5. **Bilgi Grafiği (Knowledge Graph):** Öğretmen açıklamalarından `--smol` ile arka planda çıkarılan önermeler ve akıl yürütme zincirleri (mastery skoru tutulmaz) master-detail gezgininde (`Oku: Graph`) keşfedilebilir.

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
| `OMP_BIN` | Özel `omp` binary yolu | `PATH` üzerindeki `omp` |

## Kullanım

### Tern İçinde (Komut Paleti)

| Komut | İşlev |
| --- | --- |
| **Oku: Learn** | Sağda split olarak yeni öğretim oturumu açar |
| **Oku: Learn (New Tab)** | Yeni sekmede yeni öğretim oturumu açar |
| **Oku: Practice** | Yapılandırılmış pratik oturumu başlatır |
| **Oku: Resume** | En son kaydedilen oturumu kaldığı yerden açar |
| **Oku: Graph** | Master-detail Knowledge Graph gezginini açar |

### CLI Komutları (Tern dışında da çalışır)

```sh
# Etkileşimli oturumlar (Tern içinde çalıştırılır)
oku learn "HTTP/3 ve QUIC akış çoklama"
oku learn --mechanics explain "Rust ownership ve borrowing kuralları"
oku practice "TCP head-of-line blocking ve QUIC farkı"
oku resume [OTURUM_ID]
oku graph

# Yönetim komutları (her terminalde çalışır)
oku config
oku sessions [--json]
oku import learnharness /yol/to/learnharness/data
oku export ./yedek
```

### Klavye Kısayolları

| Kısayol | Bağlam | İşlev |
| --- | --- | --- |
| `Ctrl+P` | Oturum | Plan (Mermaid DAG) / Graph yan panelini aç/kapat |
| `Ctrl+Enter` | Soru / Problem | Cevabı ve düşünce notunu gönder |
| `Tab` / `⇧Tab` | Oturum | Composer, cevap ve düşünce alanı arasında odak geçişi |
| `Esc` | Oturum | Aktif `omp` turunu durdur, paneli kapat veya çık |
| `/` | Graph | Arama filtresine odaklan |
| `j` / `k` veya `↑` / `↓` | Graph | Önermeler arasında gezin |

## Geliştirme

```sh
cargo test
cargo clippy --all-targets
cargo build --release
```

## Dokümantasyon

- [Teknik ve Ürün Spesifikasyonu](docs/spec.md)
- [UI Yerleşimi ve Etkileşim Prototipi](docs/ui-prototype.md)
- [Alan Sözlüğü (`GLOSSARY.md`)](GLOSSARY.md)
- Mimari Karar Kayıtları: [ADR 0001](docs/adr/0001-direct-tern-sdk-pty-over-luau-block.md) · [ADR 0002](docs/adr/0002-sqlite-wal-fts5-storage.md) · [ADR 0003](docs/adr/0003-omp-rpc-host-tools-backend.md)

## Lisans

[MIT](LICENSE) © 2026 c4kar
