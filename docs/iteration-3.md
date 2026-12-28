# Iteration 3 — Model integration (chat + project context)

This iteration connects a real OpenAI-compatible chat model to the AI tool
window and makes the AI settings editable. The model can explain and advise on
the active project. It cannot mutate the project or generate real geometry
yet; those are tool-calling and geometry steps still on the roadmap.

## Delivered

- **Rust AI crate (`crates/d2e-ai`)** — a pure-Rust, typed OpenAI-compatible
  `POST {baseUrl}/chat/completions` client, server-side prompt/context builder,
  and a versioned local settings store.
  - Defaults: `https://api.deepseek.com/v1`, `deepseek-chat`; editable for
    DeepSeek, OpenAI, OpenRouter or local OpenAI-compatible servers.
  - Request settings: chat `max_tokens` 1200 at temperature 0.2, connect timeout
    10 s and total timeout 90 s; connection test uses a tiny prompt with a
    short cap. Errors map to stable typed codes (`ai_not_configured`,
    `ai_unauthorized`, `ai_rate_limited`, `ai_timeout`, `ai_network_error`,
    `ai_upstream_error`, `ai_invalid_response`, …) with Chinese messages.
- **Server-side key handling** — `ai-settings.json` lives in the app data
  directory, separate from `workspace.json`. The API key is never returned to
  the frontend, never written to the workspace, never put into localStorage and
  never logged. Saving a non-empty key replaces it; leaving it blank keeps it;
  `清除密钥` removes it. A corrupt config is preserved and treated as
  unconfigured.
- **Backend context** — each chat request prepends a backend-owned Chinese
  system prompt plus fresh active-project context: project, focus item, parts
  and anchors, assembly instances/fixed flags and constraints. Context is
  bounded (~12k characters), and conversation history is validated (only
  user/assistant, at most 30 messages, 8,000 characters each, 60,000 total).
  The network call runs on Tauri's blocking pool without holding the workspace
  lock. Chat never mutates the workspace.
- **Five Tauri commands** — `get_ai_settings`, `save_ai_settings`,
  `clear_ai_api_key`, `test_ai_connection`, `send_ai_chat`. Existing commands
  are unchanged.
- **Frontend chat** — the `AI 助手` tool window now shows real conversation
  messages, a context line (active project / focused part or assembly), model
  and base URL metadata, a composer (Enter sends, Shift+Enter newline, IME
  guard), busy/error/empty states, a setup prompt when no key is configured,
  and clear-chat. Text is rendered as plain text, not HTML/Markdown.
- **AI settings form** — Settings → `AI` now edits Base URL, model and a
  write-only API key, with `保存模型设置`, `测试连接`, `清除密钥` and inline
  status. AI settings apply immediately and independently of the dialog's
  OK/Cancel/Apply for local display preferences.
- **Conversation scope** — messages are kept in the frontend for the current
  project/session only and reset when the project changes. They are not
  persisted; streaming and image input are not implemented.

## Verification

- `cargo test --workspace` passed **76 Rust tests** (25 AI crate + 26 core +
  11 host + 14 plugin/Sculta adapter tests), including mock-server HTTP
  success/error mapping, config roundtrips/key non-disclosure and context
  prompt limits.
- `pnpm typecheck`, `cargo fmt --all -- --check` and `pnpm desktop:build`
  passed. Release artifacts: `target/release/d2e-desktop.exe` (24,703,577
  bytes) and `target/release/bundle/nsis/3D2Everything_0.1.0_x64-setup.exe`
  (4,759,458 bytes).
- A local OpenAI-compatible mock server on `127.0.0.1` was used for an
  end-to-end check of the release window: the temporary settings were saved
  through Settings → AI, `测试连接` returned success, a chat message was sent
  from the AI tool window, and the mock saw `POST /v1/chat/completions` with
  `system` + `user` messages and returned a reply that referenced the
  `遥控车底盘` project. The fake AI config and mock server/log were removed
  afterwards. The user's real API key was not requested or stored.

## Limits / next

- A real provider (e.g. DeepSeek or OpenAI) has **not** been called yet because
  no real key is present in this environment. Enter a key in Settings → AI to
  use it; chat and connection test both go through the configured endpoint.
- No tool calling/function calling, no project mutations from the model, no
  real geometry generation, no conversation persistence, no streaming and no
  image input.
- `reqwest` uses `native-tls` (SChannel on Windows) to avoid the CMake/NASM
  requirement of rustls/aws-lc on this GNU setup; Linux builds would need
  OpenSSL dev headers. No system-proxy/http2/gzip support is enabled.
- Until the AI key is saved, the chat input stays disabled with a link to
  Settings → AI.
