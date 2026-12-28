# Iteration 4 — Pure-file projects + OpenCode session header

This round replaces the single app-data workspace JSON with real project
folders and fixes live model calls to OpenCode gateways. No database is used.

## Pure-file project storage

- Default root: `<Documents>\3D2Everything` (on this machine
  `C:\Users\sky\Documents\3D2Everything`). The host may override it with
  `D2E_PROJECTS_ROOT` for tests. `AppSnapshot` now reports `projectsRoot`.
- Each project is a normal directory and its folder name is its id:

  ```text
  遥控车底盘/
    project.json                     { formatVersion, name, nextId }
    parts/底盘/part.json
    parts/电池托盘/part.json
    parts/电机包络件/part.json
    parts/舵机包络件/part.json
    parts/驱动轮/part.json
    assemblies/底盘总成.assembly.json
    geometry/  drawings/  exports/  history/
  ```

- Part files contain id/name/description/anchors; assembly files contain
  instances and constraints. The active project id is stored in the app-level
  `session.json` (not project data). Removing/renaming files on disk is picked
  up by `bootstrap` (the explorer's refresh action).
- The explorer now renders the actual disk tree returned in
  `AppSnapshot.files`: nested part folders and `part.json` files, assembly
  files, empty folders, `project.json` and unknown files. Clicking a
  `part.json` or `*.assembly.json` node opens the corresponding existing
  editor tab. The actual root path is shown in the explorer header.
- Writes are atomic per file. Malformed files are skipped with warnings and
  never overwritten; unknown files/directories are preserved. Folder/file
  names created by the app are Windows-safe with deterministic collision
  suffixes.
- Legacy migration: when the new root has no valid projects and the old
  `<app-data>/workspace.json` exists, all projects are written as folders and
  the old file is renamed to `workspace.json.migrated.bak` (never overwriting
  an existing backup). On this machine the real v2 workspace was migrated:
  5 parts, 1 assembly with 4 instances and 0 constraints were preserved, and
  the 10,404-byte legacy file is now
  `workspace.json.migrated.bak`.
- Out of scope for this round: native folder picker/alternate root UI,
  delete/rename/duplicate commands, file watchers and undo/redo.

![Pure-file project explorer](assets/iteration-4-file-tree.png)

## OpenCode gateway fix

- First failure against `https://opencode.ai/zen/go/v1`:
  HTTP 400 `MissingSessionID` ("Request is missing x-opencode-session…").
- `d2e-ai` now sends `x-opencode-session: ses_<32 hex>` only to `https://`
  `opencode.ai` / `*.opencode.ai` hosts. The id is opaque and not derived from
  the API key; connection probes use a fresh id and chat derives a stable id
  from the project id + first user message so follow-up turns keep the same
  routing/prompt-cache session. Other OpenAI-compatible providers receive no
  extra header. (The historical `ai-opencode-header.md` contract was removed
  with the in-app AI client; DSH now owns provider routing.)
- After adding the header, the gateway reported a second issue: the saved
  model was the display name `DeepSeek-V4.1-Flash`, which is not a Go model id.
  The model list (`https://opencode.ai/inference/go/v1/models`) and docs identify
  the id as lowercase `deepseek-v4.1-flash`. The saved AI setting was corrected
  to `deepseek-v4.1-flash` (Base URL and API key left unchanged); no key was
  printed or stored in project files.
- Live verification with the user's configured key: `测试连接` returned
  **连接成功 · 延迟 3290 ms · 模型 deepseek-v4.1-flash**. A real chat request then
  returned a Chinese answer correctly grounded in the current project (it
  counted 5 parts and 1 assembly, and correctly stated that this version has
  no tools and cannot actually perform assembly).
- Tool/function calling is still not implemented; the live reply explicitly
  says so. That remains the next AI step.

## Verification

- `cargo test --workspace`: **89 Rust tests passed** (30 d2e-ai, 33 d2e-core,
  12 host, 5 plugin API, 2 demo plugin, 7 Sculta adapter).
- `cargo fmt --all -- --check` and `pnpm typecheck` passed.
- `pnpm desktop:build` produced `target/release/d2e-desktop.exe` (25,039,975
  bytes) and `target/release/bundle/nsis/3D2Everything_0.1.0_x64-setup.exe`
  (4,842,952 bytes).
- The release exe was launched against the real user data: migration was
  verified on disk, the file-tree explorer opened `part.json` and the assembly
  file into their editors, the assembly panel still loaded four instances, and
  the live OpenCode connection test and chat both succeeded as described above.
