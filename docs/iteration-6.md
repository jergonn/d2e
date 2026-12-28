# Iteration 6 — executable AI agent

The model is no longer a chat-only assistant. It now receives native
OpenAI-compatible `tools` definitions and can execute validated project
commands in a bounded tool loop. The same `AI 设计台` remains the primary
surface; each turn returns the final answer, an execution trace, and a full
snapshot whenever something changed.

## Implemented tool loop

- New `crates/d2e-ai/src/agent.rs` owns the tool transport: 10 function
  definitions, `tool_choice: "auto"`, agent messages (`assistant` tool calls
  and `role:"tool"` results), response parsing with null content/tool calls,
  id synthesis only when a provider omits one, and a stable OpenCode session
  id across all rounds of one turn. Agent output cap is 20,000 tokens (raised
  from the initial 2,400 after a reasoning model exhausted that budget and
  returned empty content); the model call timeout remains 90 s per round.
- New `apps/desktop/src-tauri/src/agent.rs` owns the loop and executor. Every
  round gets fresh project context (including instance translations and
  rotations in the system context), fixed argument validation, and real tool
  outcomes. Limits: **8 model rounds, 8 executed calls per round, 24 executed
  calls per turn**. Tool errors (unknown tool, invalid arguments, solver
  conflict, Sculta compile error, missing part, …) are returned to the model
  to correct; they do not abort the turn. If a model error occurs after a
  mutation, the command still returns a non-empty notice, the trace and the
  fresh snapshot.
- Tool calls execute sequentially and only on the active project that the turn
  started in. If the user switches project mid-turn, the host stops with
  `ai_project_changed` and does not apply remaining tools to the new project.
  No workspace lock is held across model HTTP calls or Sculta runs.
- The wire `send_ai_chat` result is now
  `{content, model, usage, toolTrace:[{callId,name,arguments,ok,result,durationMs}], snapshot:AppSnapshot|null}`.
  Results are capped at 8,000 chars in a valid JSON envelope when necessary.

## Tools exposed to the model

All operate on the active project only:

`create_part`, `create_assembly`, `generate_part_geometry`,
`add_assembly_instance`, `remove_assembly_instance`,
`set_instance_transform`, `set_instance_fixed`, `add_assembly_constraint`,
`remove_assembly_constraint`, `export_part_geometry`.

`set_instance_transform` takes millimetre translation and optional XYZ Euler
degrees (preserving the current rotation when omitted) and is converted to the
same quaternion convention as the manual panel. `add_assembly_constraint`
supports `faceCoincident` and `coaxial` with offset in millimetres. The new
IDs for parts/assemblies/instances/constraints are returned from real
  before/after project state. (The historical `ai-agent-tools.md` contract was
  removed with the in-app agent; the current bridge is documented in
  [dsh-integration.md](dsh-integration.md).)

## Frontend

- `AiChatReply` now carries `toolTrace` and `snapshot`. `App.tsx` installs a
  returned snapshot wholesale after the epoch check and stores trace metadata
  only on the assistant message; history sent to Rust remains
  `{role,content}` only.
- New `AiToolTrace.tsx` renders a collapsed per-turn trace (success/failure
  counts, total duration), expandable per-call rows with Chinese action labels
  and duration, and plain-text JSON arguments/results in `<pre>` blocks.
  Failures use both an icon and a text label. No HTML/Markdown injection.
- All stale read-only AI copy was replaced: the context chip is now
  `可执行工具 · 自动保存`, the status bar says `AI 可执行工具`, and the
  welcome/suggestion/footer/settings text explains the 10 validated tools,
  automatic save-mode execution, trace display, and the fact that no arbitrary
  shell/filesystem access exists.
- Styles use the existing light/dark tokens and keep the 1000 px minimum /
  1280×852 layout.

## Verification

On Windows x64, 2026-12-25:

- `cargo fmt --all -- --check` and `cargo test --workspace` passed: **121
  tests** (38 AI + 38 core + 31 host + 5 plugin API + 2 demo plugin + 6 Sculta
  unit + 1 Sculta integration). New tests cover request `tools`/`tool_choice`,
  tool-call parsing with null content, multi-round tool result messages,
  every executor and validation path, solver conflicts, the round/call limits,
  project switching mid-turn, post-mutation model failure notices, and real
  Sculta generate + STL/3MF export through tool calls.
- `pnpm --filter @d2e/desktop typecheck` and frontend build passed.
- `pnpm desktop:build` passed: release exe 25,658,312 bytes; NSIS installer
  7,520,040 bytes (about 7.2 MiB), with bundled `resources/sculta.exe`.
- **Live OpenCode probe** (`deepseek-v4.1-flash`, 15.7 s, temp copy
  `G:\Temp\d2e-live-projects\遥控车底盘`; the user's real project was not
  touched): the prompt asked to add `底盘` to `底盘总成`, fix it, and
  face-fit `电池托盘` to the chassis top with offset 0. The model made three
  native tool calls:
  1. `add_assembly_instance` → `instance-0020` (success, fixed initially false)
  2. `set_instance_fixed` → fixed true (success)
  3. `add_assembly_constraint` → `constraint-0021`, `faceCoincident`,
     chassis `top` → tray `bottom`, offset 0 (success)

  The returned temp snapshot was a 5-instance / 1-constraint assembly with the
  solver's computed transforms; the final answer summarized the real results.
  The saved key was used only inside Rust and was never printed.
- The rebuilt desktop app was launched and displayed the updated agent
  capability copy. The Windows desktop session then locked before the GUI
  trace could be visually exercised; headless live verification covers the
  backend turn. GUI trace rendering has not yet been visually checked.

## Still missing / limitations

- No shell, arbitrary filesystem or external-network tools. Tool calls execute
  automatically without a per-action confirmation dialog; the trace is shown
  after the turn. No image input, streaming, persisted conversation or
  tool-result history across app restarts yet.
- No drawing/BOM/STEP/assembly-export tools; export is per-part STL/3MF.
  Undo is not implemented, so AI edits should be backed up before large
  changes. Solver constraints limit direct manipulation as before.
- Models/providers must support OpenAI-compatible tool calling. If a provider
  does not, the upstream error is surfaced.
