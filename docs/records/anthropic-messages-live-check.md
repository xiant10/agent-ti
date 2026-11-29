---
title: "Anthropic Messages live check"
audience: contributor
kind: record
status: record
summary: "api: anthropic-messages checked against a local ai-gateway and a real Claude model on 2026-11-28."
---

# Anthropic Messages live check

2026-11-28, the `feat/anthropic-messages-api` branch. `tests/messages_live.rs` starts agent-ti in process with a Ti agent file whose model entries use `"api": "anthropic-messages"` and `modelId: claude-haiku-5-5`, pointed at a local `ai-gateway-llm` in front of a real Claude model, with one MCP tool, `weather`, and about 12,000 tokens of instructions. It reads what reached the model from the gateway's audit file. Run it with:

```sh
LIVE_GATEWAY_URL=http://127.0.0.1:18397/v1 LIVE_GATEWAY_KEY=… LIVE_GATEWAY_AUDIT=…/audit.jsonl \
  cargo test --test messages_live -- --ignored --nocapture
```

| Check | Result |
| --- | --- |
| A turn with a tool at thinking `off` | pass: 2 calls to `/v1/messages`, no `thinking` field, answered "The weather in Paris is sunny with a temperature of 21°C." |
| An acknowledgement | pass: the progress call went to `/v1/messages` too and answered 200 |
| The second round reads the cache | pass: 11,820 and 11,884 tokens read from the cache |
| Thinking `medium` across a tool round | pass: `output_config.effort: medium`, and the reply's signed thinking block sent back in the next round, which answered 200 |
| Compaction | pass: with an 11,000-token window, six long answers led to 2 compaction calls through `/v1/messages`, all answered 200 |

The restart case is covered by `tests/sessions.rs` (`a_replys_thinking_survives_a_restart`): the journal returns the reply with its signed thinking after recovery, and the Messages body sends it back for the current tool loop (`tests/messages_wire.rs`).
