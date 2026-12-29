# Architecture

3D2Everything is split into two applications with one narrow connection:

- **DeepSeek Harness (DSH)** owns the conversation, model choice, credentials, permissions, plugins and agent loop.
- **3D2Everything (d2e)** is a Tauri desktop workbench that owns projects, parts, assemblies, the constraint solver, Sculta geometry and file exports.

The current integration replaces the former in-app chat and Rust agent loop. There is no `d2e-ai` crate, provider client, API-key store, chat transcript or model settings UI in d2e. See [dsh-integration.md](dsh-integration.md) for the bridge contract and [README.md](../README.md) for build/run commands.

## Repository layout

```text
apps/desktop/
  src/                         React + TypeScript workbench
    App.tsx                    snapshot state, tabs, project/geometry/assembly actions
    components/                Viewport, EditorArea, ModelingPanel, AssemblyPanel, DetailDock,
                               Explorer, NewProjectDialog, SettingsDialog, TopChrome, VerificationPane
    lib/backend.ts             typed Tauri IPC wrappers; domain calls only
    lib/types.ts               TypeScript mirrors of domain/IPC structs
    lib/settings.ts            localStorage appearance/viewport preferences
    lib/workspace.ts/assembly.ts/workbench.ts  shared UI-domain helpers and types
  src-tauri/src/
    main.rs / lib.rs           Tauri bootstrap and command registration
    commands.rs                thin Tauri command wrappers returning snapshots/domain values
    state.rs                   AppState, workspace lock, project/Sculta operations, snapshot assembly
    automation.rs              authenticated 127.0.0.1 HTTP API, discovery file, projectId preselection
    sculta_bin.rs              pinned Sculta executable resolution
    error.rs                   serializable ApiError
crates/
  d2e-core/                    domain types, project templates, pure-file store, solver, geometry pipeline
  d2e-sculta/                  Sculta CLI adapter/parsing
  d2e-plugin-api/              compiled-in display descriptor registry
plugins/
  d2e-plugin-demo/             compiled-in demo descriptor
docs/                          contracts, architecture and historical iteration notes
```

The executable DSH bridge — Host plugin, composer control, locales, tests and metadata — is maintained in the separate [jergonn/dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) repository.

## Process and ownership

The packaged desktop app is one Rust process with an embedded WebView frontend. d2e starts two things on the Tauri runtime:

1. The normal Tauri IPC surface consumed by its React workbench.
2. A loopback HTTP automation server started by `automation.rs`.

Both surfaces act on the same `AppState` and the same active projects root. The root can be changed from the **新建项目** dialog or the **更改** control next to the explorer root; the choice is persisted and both surfaces observe the swapped workspace. Neither surface contains model calls or conversation state. DSH runs in its own process and loads the Host entry from the separate [dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) repository; its tools call the loopback API and return JSON to the DSH agent loop. The DSH web Client loads that plugin's `client.js`, which renders the compact composer control and reaches the Host-owned binding routes. Automation calls are serialized by an `AppState` operation mutex except health and presence; synchronous project-scoped calls additionally hold the workspace mutex from target selection through the write and state read-back.

```text
DSH conversation + model
   │  d2e_* tools (DSH Host plugin, dsh-d2e-plugin)
   ▼
127.0.0.1 ephemeral port + per-launch token
   │
   ▼
d2e Tauri process ── AppState ── Workspace (Mutex) ── pure-file projects
   │                   │             │
   │                   │             ├─ assembly solver
   │                   │             ├─ Sculta adapter / geometry artifacts
   │                   │             └─ STL / 3MF export
   │                   └─ Tauri IPC ── React workbench
   └─ discovery file in app-data directory
```

## Core and workspace (`crates/d2e-core`)

- Domain types are serializable with camelCase wire names: `Project`, `Part`, `Anchor`, `Assembly`, `AssemblyInstance`, `Transform`, `AssemblyConstraint`, `ConstraintKind`.
- `Workspace` is the single owner of the in-memory projects and their on-disk representation. Project ids are folder names. Writes are atomic.
- The explorer's context menu is backed by core operations: unmanaged project entries can be created, renamed and deleted, while parts and assemblies use semantic rename/delete commands that keep in-memory state, managed folders/files and undo checkpoints in sync. Protected paths (`project.json`, core folders, generated geometry and managed entities) are rejected by generic file operations. Geometry/profile exports accept an optional absolute destination folder; without it they keep writing under the project's `exports/` folder.
- The store seeds a sample project on an empty root opened at startup and can import the old `workspace.json` layout when no valid project exists. Project creation accepts `ProjectTemplate::Empty` (default skeleton) or `ProjectTemplate::SampleAssembly`, which copies the built-in `遥控车底盘` seed's 5 parts, 1 assembly, 1 constraint and next id 13 into a new ordinary project. Choosing another absolute folder as the location for a new project opens that root without seeding or migrating, creates the project there, swaps it into `AppState` and persists `projects-root.json`; files at the old root stay untouched. Switching back to an existing root uses `set_projects_root`, which requires at least one valid project in the target. Undo/redo history is scoped per projects root.
- Tauri state holds the workspace behind a mutex. Mutations return success only after persistence. A failed solver/validation path leaves files unchanged.
- `AppState` in the desktop host adds Sculta executable resolution, geometry generation/export, and the plugin registry. It no longer owns AI settings.

## Assembly solver

Instances carry a rigid transform: translation in millimetres and a normalized quaternion `[x, y, z, w]`. Fixed instances are solver roots. Constraints reference anchor ids on two instances:

- `faceCoincident`: mates face anchors with an offset along the parent anchor direction.
- `coaxial`: aligns axis anchors with the same offset semantics.
- `pointCoincident`: places the child point anchor at the parent point anchor with the same offset input and leaves the child's rotation unchanged.

The solver positions the child relative to the parent. Cycles, contradictory constraints, missing or wrong-kind anchors and invalid transforms are rejected before persistence. Solver-driven instances are read-only in the manual UI until unfixed or unconstrained. The same operations are exposed to DSH; there is no second implementation of the assembly logic. The manual assembly toolbar offers face, coaxial and point constraints; the DSH `d2e_add_assembly_constraint` tool schema currently accepts only `faceCoincident` and `coaxial`.

## Sculta geometry and exports

- A part's recipe is `parts/<folder>/model.sculta`; Sculta is bundled and resolved by `sculta_bin.rs` (`D2E_SCULTA_BIN`, bundled resources, development fallback).
- `generate_part_geometry` validates and saves the recipe, then invokes Sculta on a blocking worker. The workspace lock is not held across the external process. A successful single watertight solid is committed atomically under `geometry/<folder>/`.
- `export_part_geometry` exports the saved recipe to STEP, GLB, STL or 3MF (via `Sculta::export`) or to a four-view PDF/SVG/DXF engineering drawing (via `Sculta::draw`) under `exports/` and reports `{ format, path, relativePath, bytes }`.
- `export_project_bundle` validates the active project, produces every selected per-part format through `Sculta::export`, builds one placed STEP/GLB scene per assembly from the generated part GLBs and rigid instance transforms (via Sculta's restricted `--allow-import-dir` mode), renders each selected PDF/SVG/DXF four-view drawing from that scene, adds a generated README and packages everything into one ZIP under `exports/`. The blocking work runs off-lock from an owned plan.
- Engineering drawings contain front, right, top and isometric wireframes with overall dimensions and a title block. They are reference-level drawings: no full dimensional tolerances, GD&T, surface finish, BOM or production approval data are invented.
- The only offered export formats are glTF/GLB, STL, 3MF and AP214 STEP. STEP is a tessellated polyhedral B-Rep: it is useful for viewing, measuring, placement and boundary reference in SolidWorks/UG, but it is not a native parametric feature model. The dialog states this limitation; genuinely editable CAD features must be rebuilt in the target CAD system.
- Geometry failures leave the previous artifacts in place while the newly saved recipe may remain. Callers must read current state before retrying.
- The frontend viewport loads the generated GLB via the Tauri `read_part_glb` command and renders real assembly instances at their solved transforms. Parts without geometry show a clear placeholder.

## Tauri host (`apps/desktop/src-tauri`)

`lib.rs` resolves application paths, opens `AppState`, starts the Sculta resolver and the automation server, and registers the IPC commands. The commands are thin wrappers over `AppState`:

- project lifecycle: `bootstrap`, `refresh_workspace`, `create_project`, `create_project_from_template`, `switch_project`;
- part/assembly edits: `create_part`, `create_assembly`, `add_assembly_instance`, `remove_assembly_instance`, `set_instance_transform`, `set_instance_fixed`, `add_assembly_constraint`, `remove_assembly_constraint`;
- geometry/export: `load_part_script`, `generate_part_geometry`, `read_part_glb`, `export_part_geometry`, `export_project_bundle`.

`bootstrap` returns the snapshot loaded during Tauri setup without rescanning; `refresh_workspace` rescans the projects root from disk. Each mutating command returns a full snapshot for the React client. Errors are serializable `{ code, message }` values. The UI is single-source-of-truth: it replaces its snapshot with the host result rather than applying optimistic transforms.

The automation server uses the same operations and exposes a bounded camelCase JSON contract. It binds only `127.0.0.1`, generates a random per-launch token, writes it with the chosen port to a discovery file, and rejects unauthorized requests. It has no shell, arbitrary file or network capability. Every POST route except `/v1/presence` accepts an optional top-level `projectId`. The automation dispatcher uses `AppState`'s scoped `with_project` / `with_project_snapshot` helpers: under one workspace lock they select the target, parse the route fields, perform the action and build any returned snapshot, so a workbench project switch cannot land between selection and write. `ensure_project` remains a standalone selection helper (tested) but is no longer used by the dispatcher. Async generation saves the recipe under one lock, runs Sculta without the lock, then commits and snapshots under another; a UI switch during the run makes the commit fail rather than redirect the write. Scoped export plans under one lock with pinned absolute paths. Health and presence bypass the automation operation mutex so they stay responsive during a long Sculta call; generation/export hold it across the Sculta run. `POST /v1/projects/state` and `GET /v1/state` return the same automation state; `/v1/health` also reports `projectsRoot`. An in-memory presence timestamp is refreshed by the plugin's heartbeat; the read-only Tauri command `get_dsh_status` feeds the desktop's **DSH 在线 / DSH 离线** indicator. See [dsh-integration.md](dsh-integration.md).

## Frontend (`apps/desktop/src`)

- The main surface is the modeling workspace: an in-flow project Explorer sidebar (open by default) beside a full-width `VerificationPane` containing the toolbar, tabs, 3D viewport and detail dock. There is no chat column or composer.
- `NewProjectDialog` is an IDE-style modal: a searchable template list (空白项目 and 示例装配), a name field, a read-only projects-root location, a live create-path preview, template summary, and a sample-only "创建后打开示例装配" option. It is opened from the File menu, toolbar and Explorer. Creation calls `create_project_from_template`; the sample option opens the new project's `底盘总成` tab. The App retains a defensive zero-project auto-open, but core seeds an empty root, so normally it does not trigger. Part and assembly creation keep their existing inline forms.
- `VerificationPane` is now the primary model workbench. The DetailDock tabs are properties, modeling, assembly and plugins. The former AI tab and AI tool contribution label are gone.
- Settings contain appearance, editor, viewport, plugins and about categories. There is no AI category, provider form, connection test or key field.
- `lib/backend.ts` wraps only domain/geometry Tauri commands; `lib/types.ts` mirrors only domain structures. The deleted files `AiChatPanel.tsx`, `AiSettingsPane.tsx`, `AiToolTrace.tsx` and `lib/ai.ts` have no replacements, because DSH provides conversation UI and model configuration.
- Theme, density, grid, axes and auto-rotate remain local preferences. Assembly and Sculta operations stay serialized through the existing busy flags and return fresh snapshots.

## DSH plugin (`dsh-d2e-plugin`)

The executable plugin is maintained in the separate [jergonn/dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) repository; this repository owns the loopback API it calls. `@local/d2e-dsh` is a dependency-free ESM bundle with two entries. The Host entry `index.js` is inserted by `cordis.patch.yml` under row `d2e-dsh` and exports `name`, `inject = ['tools']`, and `apply(ctx, config)`. Each of its 16 gated tools is registered through an effect, so unload/profile changes dispose registrations. Other effects own the presence heartbeat and closing the binding storage domain. The Client entry `client.js` is exported as `./client`; `package.json` declares `dsh.client` (`platform: web`, `immediately: true`, injecting `@deepseek-ai/dsh-client-ui-conversation`) so DSH loads it into the web GUI.

Bindings are opt-in per DSH Session id. The Host opens the DSH storage domain `d2e_dsh_bindings`, table `sessions`, and stores `{ projectId, projectName }` records; a missing record means disabled. If the storage service is unavailable, it falls back to an in-memory map. The composer control's bind/disable routes are the only way a user changes a binding. The Host resolves the nearest record along the Session's `parentSession` chain, so subagents and forks inherit their parent conversation's binding. All 16 tools are wrapped with a `requireBinding` gate and fail with `d2e_not_enabled` before any HTTP request when disabled. There is no active-project fallback and no model-facing tool that can switch or forge a binding.

Each call:

1. Resolves the discovery file from `config.controlFile`, `D2E_CONTROL_FILE` or the default `%APPDATA%\com.threed2everything.desktop\d2e-automation.json`.
2. Validates that it names the `3D2Everything` product on `127.0.0.1` with a port and token.
3. Resolves the nearest binding record along the Session's `parentSession` chain. A missing record fails the tool with `d2e_not_enabled`; there is no active-project fallback.
4. For every project-scoped call, adds the bound `projectId` to the POST body (`d2e_state` uses `POST /v1/projects/state`, and every mutation uses its normal route). `d2e_status` remains a health GET and `d2e_sculta_reference` is static.
5. Sends the authenticated JSON request with a timeout and the tool's abort signal.
6. Returns the d2e response data to DSH as the tool value; a non-ok response becomes a tool error carrying the domain code/message.

Read-only tools are marked concurrency-safe. Mutations, refresh and long geometry operations are not, so they do not run in parallel. Geometry generation/export use a 300-second tool/request budget; other calls use 30 seconds. Tool definitions carry the parameter rules directly (units, quaternion order, constraint direction, default offset, persistence caveats), and `d2e_sculta_reference` exposes a compact language reference with millimetre examples. `d2e_create_project` accepts the `empty` and `sampleAssembly` templates; `d2e_add_assembly_constraint` currently accepts only `faceCoincident` and `coaxial`. Plugin-side argument validation rejects wrong types, missing/extra fields and invalid enums before any HTTP request; redirects are rejected. Locale metadata and an original icon are packaged for DSH plugin display. There is no plugin-side model client, credential, or chat state.

When DSH provides its `webServer` service, the Host registers three authenticated, owner-only routes: `GET /d2e-panel/session-info`, `POST /d2e-panel/bind`, and `POST /d2e-panel/disable`. The info route resolves the same `parentSession` chain (child sessions inherit the parent binding) and reports connectivity, enabled state, binding, projects and the active d2e project. Bind validates the project against d2e state, switches d2e to it via `/v1/projects/active`, then stores the binding; disable deletes the Session's record. The Client registers control id `d2e-project-control` in `conversation.input.left` at order 10, immediately after the shipped `agent-preset` control, with locale namespace `d2e-project`; the disabled chip reads **3D2Everything** and clicking it opens a body-portaled popover using DSH theme tokens. The popover offers project selection, enable/bind, change-binding, open-project and disable actions. The control polls `session-info` every five seconds while mounted. No `conversation.chat.turnTail` registration exists.

The heartbeat posts `/v1/presence` every two seconds and is independent of tool calls. `AppState` keeps its timestamp in memory; the UI polls `get_dsh_status` every two seconds and on window focus. A heartbeat older than six seconds, DSH exiting, or disabling the plugin makes the indicator show **DSH 离线**; heartbeats show **DSH 在线**. State-changing automation requests — and project reselection through `projectId` — emit `d2e:workspace-changed`; the React shell listens for it, calls `refresh_workspace`, and replaces its snapshot so DSH edits appear in the viewport without a manual refresh.

## Dependency direction

```text
d2e-core       ──▶ std, serde, serde_json, sha2 (domain/store/solver/geometry)
d2e-sculta     ──▶ d2e-core
d2e-plugin-api ──▶ d2e-core, serde
d2e-desktop    ──▶ d2e-core, d2e-sculta, d2e-plugin-api, d2e-plugin-demo, tauri, serde,
                  serde_json, getrandom (automation token)
dsh-d2e-plugin ──▶ Node.js built-ins + global fetch (no npm dependencies)
```

DSH does not depend on the d2e Rust crates. The only contract between them is the versioned, authenticated HTTP/JSON API and discovery file. d2e does not depend on DSH packages.

## Security posture

- d2e's Tauri WebView receives IPC only; it has no filesystem/shell/dialog/HTTP plugin permissions. The CSP allows self, IPC and the dev server in development.
- The automation listener is loopback-only. Token comparison is required on every route; the token is random per launch and is not included in tool output or logs.
- DSH tool calls are equivalent to the same user acting in the workbench: they can create parts/assemblies, add/remove instances and constraints, generate Sculta artifacts and export. There is no per-action confirmation inside d2e; gate tool use in DSH if approval is required.
- Project scoping is opt-in and enforced by the Host plugin, not by a separate unprivileged token: a conversation has no d2e access until the user binds a project from the composer control, and the record is stored per Session id in DSH's `d2e_dsh_bindings` domain. All 16 tools are gated and return `d2e_not_enabled` before HTTP when no binding exists; child sessions inherit the nearest binding on the `parentSession` chain. Bound calls send an explicit `projectId` that d2e applies atomically under the workspace lock. There is no active-project fallback and no model-facing switch tool; bind and disable are authenticated, owner-only Host routes triggered only by the composer UI. Using a d2e project folder as a DSH Workspace is only sidebar organization and does not enable or bind the plugin.
- Recipe text from DSH is validated/saved and run by the bundled Sculta process, not executed as a shell command. No arbitrary file path is accepted by the bridge.
- The discovery file grants local control for the current session and should be treated as a credential. The old d2e `ai-settings.json` provider-key file is removed at startup and is no longer read.
- Project files are trusted local inputs; malformed files are skipped/reported on stderr. There is no multi-process locking or file watcher.

## Notes on historical documents

`docs/iteration-3.md` through `docs/iteration-6.md` describe earlier app-owned chat/agent iterations and are retained only as history; their chat, model-config and `d2e-ai` descriptions are superseded by the current DSH integration. The removed feature contracts (`ai-contract.md`, `ai-first-shell.md`, `ai-opencode-header.md`, `ai-agent-tools.md`) are no longer part of the current architecture.
