---
status: accepted
---

# Tek dosya SQLite (bundled `rusqlite` + WAL + FTS5) lokal depolama

Oku, tüm oturum kayıtlarını, Plan DAG'larını ve Knowledge Graph önermelerini/zincirlerini tek bir yerel SQLite veritabanında (`~/.local/share/oku/oku.db`, bundled `rusqlite`, WAL modu ve FTS5 tam metin indeksi) saklar. İnsan okunabilir taşınabilirlik ve LearnHarness uyumluluğu `oku import learnharness <path>` ve `oku export` CLI komutlarıyla sağlanır.

## Considered Options

- **Append-only JSONL + JSON dosyaları (LearnHarness tarzı):** Editörle okunabilir ve `git` dostudur; ancak tam metin arama, atomik silme, link-append birleştirme ve tutarlılık kontrolleri gereksiz karmaşıklık ve ek G/Ç maliyeti getirir.

## Consequences

- Milisaniye soğuk başlangıç, dahili FTS5 arama (`query_sessions` / `grep_sessions` ve graph araması için), atomik transaction'lar ve tek dosyalık yedeklenebilirlik kazanılır.
- Knowledge Graph şeması (`propositions`, `proposition_aliases`, `chains`, `chain_premises`, `provenance`) mastery skoru olmadan sade tutulur; `edges` ve çok-öncüllü `⟹` düğümleri sorgu/görünüm anında türetilir.
