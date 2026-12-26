# Oku Surface UI Yerleşimi ve Etkileşim Prototipi

Bu prototip, **Oku**'nun Tern Surface Protocol (`tern-sdk`) üzerinde native **`omp.session`** estetiğiyle nasıl görüneceğini ve klavye odaklı etkileşimini tanımlar.

## 1. Yüzey Modu ve `omp` Estetik Paritesi

- **Mod:** Ana öğrenme/pratik oturumu `SurfaceOptions::inline().chat(true).font(Font::Sans)` (sağ panel açıkken tam genişlik `ui::split`); bağımsız `Oku: Graph` görünümü `SurfaceOptions::screen().font(Font::Sans)`.
- **Stil rolü:** `.prop("role", "omp.session")` + `chatPart` (`prompt`, `reply`, `thought`, `working`, `hud`, `notice`) ve `composerPart` (`composer`, `bar`, `model`, `effort`, `usage`, `actions`). Böylece Tern, Oku'yu yerel `omp` sohbetlerinle **aynı tema, tipografi, Reader/Spine/Console stili, katlanabilir Thought/Worked satırları ve bildirimlerle** çizer.
- **Not:** `chatPart`/`composerPart` ve `live`/`interrupted`/`folded` prop'ları `tern-sdk`'da `.prop(...)` ile geçirilir.

## 2. Ekran Taslakları (Wireframes)

### A. Ana Öğretim Görünümü (`oku learn`)

```
┌─ Oku · Teach · HTTP/3 & QUIC ──────────────────────── [Plan] [Graph] [×] ┐
│ ╭──────────────────────────────────────────────────╮ │  ● Plan (Mermaid) │
│ │ Öğrenen: HTTP/3 neden TCP yerine QUIC kullanır?  │ │  ┌─────────────┐  │
│ ╰──────────────────────────────────────────────────╯ │  │ tcp_hol     │  │
│ ▸ Thought for 4s                                     │  └──────┬──────┘  │
│                                                      │         ▼         │
│ QUIC, taşıma katmanındaki head-of-line blocking      │  ┌─────────────┐  │
│ sorununu her akışı bağımsız hale getirerek çözer…    │  │ quic_mux    │  │
│ $$T_{\text{rtt}} = T_{\text{handshake}} + \dots$$    │  └─────────────┘  │
│                                                      │ ───────────────── │
│ ┌─ Check · quic_mux ───────────────────────────────┐ │ ✓ tcp_hol         │
│ │ Bir paket kaybolduğunda diğer akışlar ne olur?   │ │ ● quic_mux        │
│ │  [1] Tüm bağlantı bekler                         │ │ ○ udp_nat         │
│ │  [2] Yalnızca ilgili akış bekler                 │ │ ○ zero_rtt        │
│ │  [3] Bilmiyorum                                  │ │                   │
│ │                                                  │ │ (↑↓ seç, Enter    │
│ │ Güven: [0%] [30%] [●50%] [70%] [90%] [100%]      │ │  özete atla)      │
│ │ Düşüncen (opsiyonel):                            │ │                   │
│ │ ┌──────────────────────────────────────────────┐ │ │                   │
│ │ │ TCP'de tek sıra tamponu olduğu için...       │ │ │                   │
│ │ └──────────────────────────────────────────────┘ │ │                   │
│ │                          [Gönder ⌃Enter]         │ │                   │
│ └──────────────────────────────────────────────────┘ │                   │
│ ──────────────────────────────────────────────────── │                   │
│ ┌─ composer ───────────────────────────────────────┐ │                   │
│ │ Soru sor veya yanıt yaz…                         │ │                   │
│ │ model: … · thinking: medium · ctx 12% · $0.04    │ │                   │
│ └──────────────────────────────────────────────────┘ │                   │
└──────────────────────────────────────────────────────┘───────────────────┘
```

- **Sol alan (`ui::scroll().stick(Stick::End)`):** `omp.session` transkripti + streaming `ui::md().stream(true)` + etkileşimli soru kartı (`ui::card` içinde `ui::questions()` / `ui::button`, `ui::tabs(Segmented)` güven seçici — "Bilmiyorum"da gizlenir — ve opsiyonel `ui::editor()` thinking alanı).
- **Sağ panel (açılır/kapanır, `ui::tabs`):**
  - **Plan sekmesi:** Salt okunur native ```` ```mermaid ```` DAG (`ui::md()`) + altında durum rozetli seçilebilir düğüm listesi (`ui::list()` — `● current`, `✓ visited`, `○ upcoming`).
  - **Graph sekmesi:** Mevcut oturumla ilgili önermelerin hızlı listesi; tam görünüm için `Oku: Graph`.

### B. Knowledge Graph Gezgini (`oku graph` / `Oku: Graph`)

```
┌─ Oku · Knowledge Graph ─────────────── [Filtre: / ara…] [Import] [Yenile] ┐
│  142 önerme · 96 zincir · 11 oturum                                       │
├──────────────────────────────────────────┬────────────────────────────────┤
│ Önerme                     │ Oturum      │ ┌─ QUIC Akış İzolasyonu ─────┐ │
│ ▸ TCP HoL Blocking         │ http3-01    │ │ Önerme:                      │ │
│ ● QUIC Akış İzolasyonu     │ http3-01    │ │ QUIC, paket kaybının etkisini│ │
│   0-RTT El Sıkışma         │ http3-01    │ │ yalnızca o paketi taşıyan    │ │
│   UDP NAT Geçişi           │ net-02      │ │ akışla sınırlar.             │ │
│   Bölünmez Önerme Kuralı   │ lh-import   │ │                              │ │
│                                          │ │ Öncüller (gelen):            │ │
│                                          │ │ [← TCP HoL Blocking]         │ │
│                                          │ │ Sonuçlar (giden):            │ │
│                                          │ │ [→ 0-RTT El Sıkışma]         │ │
│                                          │ │                              │ │
│                                          │ │ Kaynak: http3-01 · 2026-12   │ │
│                                          │ └──────────────────────────────┘ │
└──────────────────────────────────────────┴────────────────────────────────┘
```

- TSP'de tıklanabilir node-graph canvas olmadığı için master-detail (`ui::split` + `ui::table` + detay `ui::card` + tıklanabilir komşu `ui::button`'ları).

### C. Pratik Görünümü (`oku practice`)

- Aktif problem kartı: `mode` rozeti (`recall` / `discrimination` / `composition`), opsiyonel `target` önerme chip'i, çözüm + düşünme için `ui::editor()`.
- `conclude` çağrıldığında gizli `modelSolution` (commit-before-pose) açılır; `outcome`, `verdict`, `missClass` ve `retest` rozeti gösterilir.

## 3. Klavye Öncelikli Etkileşim Haritası

Tüm kısayollar Rust state döngüsünde `Input::Key` olarak işlenir (`editor`/`input` dışı kontroller pointer-only olduğu için):

| Kısayol | Bağlam | Eylem |
| --- | --- | --- |
| `1`–`9` | Soru kartı | Seçeneği seç (son seçenek "Bilmiyorum") |
| `←` / `→` | Güven seçici odaklı | 6 kademeli güven (`0/30/50/70/90/100`) değiştir |
| `Tab` / `⇧Tab` | Aktif oturum | Seçenekler → Thinking alanı → Güven → Composer → Sağ panel |
| `Ctrl+Enter` | Soru kartı / Problem | Yanıtı gönder (composer'da `Enter` gönderir, `Shift+Enter` yeni satır) |
| `Ctrl+P` | Her zaman | Sağ Plan / Graph panelini aç / kapat |
| `/` | Graph görünümü | Arama filtresine odaklan |
| `Esc` | Akış çalışırken / Panel açık | Aktif `omp` turunu durdur (`abort`) veya yan paneli kapat |
| `/model`, `/thinking`, `/phase`, `/graph` | Composer | `omp` model/thinking değişimi veya Oku görünüm geçişi |

## 4. `tern-sdk` Threading ve Render Döngüsü

- **UI Thread:** `Session<Msg>` + UTF-16 metin tamponları (`editor`/`input`) + `Op::Focus` sahipliği. `Options::feature(EDIT | UNDO | SEND | PACE)` etkinleştirilir.
- **Arka Plan Thread (`tokio`):** `omp --mode rpc` stdio NDJSON reader/writer; gelen `text_delta`, `thought`, `host_tool_call`, `agent_end` olaylarını bounded kanala yazar ve `Session::waker().wake()` çağırır.
- **Akış birleştirme:** `tern-sdk` `CREDITS = 2` ile kredi doluyken `render()` çağrılarını otomatik birleştirir; tamamlanan `main` mesajları `session.settle(sf, id)` ile sabitlenir.
