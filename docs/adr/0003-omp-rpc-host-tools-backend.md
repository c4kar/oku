---
status: accepted
---

# Agent backend olarak `omp --mode rpc` + süreç içi `set_host_tools`

Oku, kendi ham LLM HTTP istemcisini yazmak veya ayrı bir MCP sunucusu koşmak yerine, Tern'in kendi üretim deseniyle (`tern-ask`, `tern-carly`) yerel `omp --mode rpc` (stdio NDJSON) sürecini yönetir. Tüm pedagojik araçlar (`probe`, `recall`, `quiz`, `explain`, `ask_user_question`, `probe_done`, `plan_init`, `problem`, `conclude`, `list_sessions`, `list_propositions`, `query_sessions`, `grep_sessions`) süreç içi `set_host_tools` ile kaydedilir ve yüzey `omp.session` rolüyle çizilir.

## Considered Options

- **Doğrudan Rust HTTP istemcisi (Anthropic / OpenAI / Gemini):** Kullanıcının mevcut `~/.omp` kimlik bilgilerini, OAuth/abonelik bağlantılarını, preset'lerini ve thinking ayarlarını yeniden yapılandırmasını gerektirir ve "Tern'de `omp` kullanır gibi kullanma" hedefiyle çelişir.
- **`omp acp` + ayrı Oku MCP sunucusu:** Daha genel bir protokoldür; ancak ACP'de standart system prompt alanı yoktur (agent'a özel `_meta` hack gerekir), ayrı bir MCP sunucu süreci ve `agent-client-protocol-schema` bağımlılığı taşır.

## Consequences

- Kullanıcının `~/.omp` kimlik bilgileri, provider'ları, modelleri, preset'leri ve thinking ayarları sıfır ek kurulumla devralınır; extraction için `--smol` rolü kullanılır.
- Temiz öğrenme ortamı için `--no-extensions --no-skills --no-rules --no-lsp --no-context-files --no-tools --tools read,grep,glob` ve izole `--session-dir ~/.local/share/oku/omp-sessions` verilir.
- İleride `claude`/`codex`/`agy` gibi ACP agent'larını desteklemek için ince bir `AgentBackend` trait'i korunur.
