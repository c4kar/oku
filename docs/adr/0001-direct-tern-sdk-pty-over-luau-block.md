---
status: accepted
---

# PTY içinde doğrudan Rust `tern-sdk` Surface App (Luau block wrapper yerine)

Tern'de `tern.block.define`, alt süreçlere PTY sağlayamaz ve raw APC/TSP byte'larını proxy'leyemez (`tern.process.spawn` `Stdio::piped()` kullanır). Oku'da sıfır Electron/ara katman yükü ve Tern native hızını korumak için **Desen A**'yı seçtik: ince bir `window.luau` launcher eklentisi (`cx.layout:split` / `new_tab`, `Launch.command`) Rust `oku` binary'sini gerçek bir PTY pane'inde başlatır ve binary doğrudan `tern-sdk` (`Session::connect`) ile arayüzü çizer.

## Considered Options

- **Desen B (`tern.block.define` Luau wrapper + `--jsonl` headless Rust worker):** Daemon crash/restart sonrası `save()` ile otomatik geri gelir ve remote/web istemcilere uyum sağlar; ancak Rust tarafı `tern-sdk` kullanamaz, her stream token'ı JSONL → Luau → reconcile hattından geçer, 2 s host budget / 16 MiB pipe backpressure sınırlarına takılır ve `unmount`/`unload`/in-place upgrade sırasında süreç temizliği karmaşıktır.

## Consequences

- Sıfır Luau proxy yükü, tam `tern-sdk` erişimi ve in-place daemon upgrade sırasında kesintisiz çalışma kazanılır.
- `oku import`, `oku sessions`, `oku config` gibi yönetim alt komutları Tern dışında da standalone CLI olarak çalışır.
- Daemon crash/reboot sonrasında Tern özel binary'yi otomatik yeniden başlatmaz; bu ödünleşim diskte kalıcı oturum kayıtları ve `Oku: Resume` / `oku resume` akışıyla karşılanır.
