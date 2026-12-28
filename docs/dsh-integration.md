# DSH integration

DSH owns the conversation and the model configuration. 3D2Everything (d2e) owns projects, assembly solving, Sculta geometry and exports. The bridge is a two-part DSH bundle — a Host plugin (16 gated tools and composer binding routes) and a web Client composer control — plus the desktop app's loopback automation API. The plugin is maintained at [jergonn/dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin). There is no model client, chat UI, conversation store or provider-key store in d2e.

## Runtime flow

1. d2e starts and binds an HTTP server to `127.0.0.1` on an ephemeral port.
2. d2e generates a 256-bit random token for that launch and atomically writes a discovery file:

   ```json
   {
     "product": "3D2Everything",
     "version": 1,
     "host": "127.0.0.1",
     "port": 54321,
     "token": "<64 lowercase hex characters>",
     "pid": 1234
   }
   ```

   The default path is `%APPDATA%\com.threed2everything.desktop\d2e-automation.json`. `D2E_CONTROL_FILE` overrides it. `D2E_AUTOMATION_PORT` can fix the port (default `0` lets the OS choose one).
3. The DSH plugin reads this file on every call and sends the token as `X-D2E-Token`. It never connects to a host other than `127.0.0.1`.
4. DSH calls a `d2e_*` tool. The Host looks up the nearest `{ projectId, projectName }` binding record along the Session's `parentSession` chain in DSH storage domain `d2e_dsh_bindings` (table `sessions`). A missing record fails with `d2e_not_enabled` before any HTTP request; there is no active-project fallback. Subagents and forks inherit their parent conversation's binding. For every enabled project-scoped call, the Host attaches the bound explicit `projectId` to its POST body (`d2e_state` uses `POST /v1/projects/state`; `d2e_status` remains a health GET and `d2e_sculta_reference` is static). On the d2e side, synchronous routes select the target and perform the write/read-back under one workspace lock; async geometry jobs use the scoped locking described below. Successful mutations are persisted before the result returns.
5. While the plugin is active it also posts an authenticated heartbeat (`POST /v1/presence`) every two seconds. d2e treats the plugin as connected while the most recent heartbeat is under six seconds old. The desktop status bar shows **DSH 在线** or **DSH 离线** from that presence state.
6. State-changing automation calls — and calls that switch the active project through `projectId`, including `POST /v1/projects/state` — emit the Tauri event `d2e:workspace-changed`. Failed calls that may have partly saved work (such as a recipe saved before a Sculta error) also notify. The React workbench listens, rescans through `refresh_workspace`, and replaces its snapshot so the viewport, Explorer and open tabs reflect DSH's edits automatically without manual refresh.

Restarting d2e rewrites the discovery file with a new port and token, so the plugin needs no reconfiguration. If d2e is not running, enabled tools return an actionable connection error and change nothing; disabled conversations fail earlier at the binding gate with `d2e_not_enabled`.

## Authentication and limits

- Every automation route requires `X-D2E-Token: <token>` (or `Authorization: Bearer <token>`). The server rejects a missing or wrong token with HTTP 401 and never prints the token.
- Bind address is always `127.0.0.1`; there is no remote binding or CORS browser surface.
- The HTTP server bounds headers (~64 KiB) and request bodies (~8 MiB), applies read/write timeouts, and closes each connection after one request.
- The API exposes only the validated project operations in this document. There is no shell, arbitrary filesystem, arbitrary URL fetch or process-spawn endpoint.
- The token is a temporary control credential for the local desktop session. Protect the discovery file like any other credential.

The composer control's routes (`/d2e-panel/session-info`, `/d2e-panel/bind` and `/d2e-panel/disable`) are registered on DSH's authenticated web server, not on d2e's loopback port. They require DSH authentication and an owner principal (403 otherwise); the Host handler then calls the loopback API.

## Wire format

Success is HTTP 200 with `{ "ok": true, "data": <value> }`. Failures use an HTTP error status and:

```json
{ "ok": false, "error": { "code": "stable_code", "message": "Human-readable message." } }
```

Domain failures reuse the existing d2e error codes (`anchor_not_found`, `assembly_not_found`, `constraint_conflict`, `project_not_found`, and so on). Transport/protocol failures use `unauthorized`, `invalid_request`, `not_found`, `method_not_allowed`, `body_too_large` or `internal_error`. An unknown project id returns `project_not_found`; a non-string `projectId` or an unknown `template` returns `invalid_request`.

All JSON property names are camelCase. Lengths are millimetres; a rotation is a normalized quaternion ordered `[x, y, z, w]`.

### Automation state

`GET /v1/state`, `POST /v1/projects/state`, and every successful route that returns automation state return:

```json
{
  "activeProjectId": "遥控车底盘",
  "project": {
    "id": "遥控车底盘",
    "name": "遥控车底盘",
    "parts": [
      {
        "id": "part-0001",
        "name": "底盘",
        "description": "",
        "anchors": [
          {
            "id": "top",
            "name": "顶面",
            "kind": "face",
            "position": [0, 0, 4],
            "direction": [0, 0, 1]
          }
        ]
      }
    ],
    "assemblies": [
      {
        "id": "assembly-0002",
        "name": "底盘总成",
        "description": "",
        "instances": [
          {
            "id": "instance-0003",
            "partId": "part-0001",
            "name": "底盘",
            "transform": {
              "translation": [0, 0, 0],
              "rotation": [0, 0, 0, 1]
            },
            "fixed": true
          }
        ],
        "constraints": []
      }
    ]
  },
  "projects": [{ "id": "遥控车底盘", "name": "遥控车底盘" }],
  "geometries": [
    {
      "partId": "part-0001",
      "glb": "geometry/底盘/model.glb",
      "preview": null,
      "scriptPath": "parts/底盘/model.sculta",
      "watertight": true,
      "triangles": 372,
      "vertices": 188,
      "faces": 188,
      "volume": 22272,
      "size": [96, 58, 4],
      "scultaVersion": "0.5.0",
      "warnings": []
    }
  ],
  "projectsRoot": "C:\\Users\\user\\Documents\\3D2Everything"
}
```

`project` is `null` only when no valid project exists. Every instance and constraint id is generated by d2e and is authoritative; clients must read state instead of guessing ids. `geometries` contains only successful, single-solid, watertight geometry. The script-reading and export routes return their own smaller objects instead of this shape.

`projectsRoot` is the absolute active projects directory. It can change when the user picks a different location for a new project in the workbench; subsequent state and health responses report the new root. The Host uses project state to populate the composer project list, validate a chosen binding and report d2e's active project. Automation-created projects use the current root.

## Routes

| Method and path | Request body | Data returned |
| --- | --- | --- |
| `GET /v1/health` | — | `{ name, version, apiVersion, pid, projectsRoot }` |
| `GET /v1/state` | — | Automation state |
| `POST /v1/projects/state` | `{}` | Same automation state as `GET /v1/state`, after project preselection |
| `POST /v1/presence` | `{}` (other object fields ignored) | Mark the DSH plugin heartbeat; `{ connected: true }` |
| `POST /v1/refresh` | `{}` | Reload the projects root from disk, then automation state |
| `POST /v1/projects` | `{ name, template? }` | Create a project (`"empty"` default or `"sampleAssembly"`), make it active, automation state |
| `POST /v1/projects/active` | `{ projectId }` | Switch active project, automation state |
| `POST /v1/parts` | `{ name }` | Create a placeholder part in the active project, automation state |
| `POST /v1/assemblies` | `{ name }` | Create an empty assembly in the active project, automation state |
| `POST /v1/assemblies/instances` | `{ assemblyId, partId }` | Add an instance, automation state |
| `POST /v1/assemblies/instances/remove` | `{ assemblyId, instanceId }` | Remove the instance and its constraints, automation state |
| `POST /v1/assemblies/instances/transform` | `{ assemblyId, instanceId, translation, rotation }` | Set `[x,y,z]` mm and quaternion `[x,y,z,w]`, re-solve, automation state |
| `POST /v1/assemblies/instances/fixed` | `{ assemblyId, instanceId, fixed }` | Fix/unfix the instance, re-solve, automation state |
| `POST /v1/assemblies/constraints` | `{ assemblyId, kind, aInstanceId, aAnchorId, bInstanceId, bAnchorId, offset? }` | Add `faceCoincident`/`coaxial`/`pointCoincident`, default `offset` 0 mm, re-solve, automation state |
| `POST /v1/assemblies/constraints/remove` | `{ assemblyId, constraintId }` | Remove a constraint, leaving current transforms, automation state |
| `POST /v1/parts/script` | `{ partId }` | `{ partId, script }`; empty string when no recipe exists |
| `POST /v1/parts/geometry/generate` | `{ partId, script }` | Validate/save the Sculta recipe, evaluate it, automation state |
| `POST /v1/parts/geometry/export` | `{ partId, format: "stl" \| "3mf" }` | `{ format, path, relativePath, bytes }` |

Notes:

- Every POST route except `/v1/presence` accepts an optional top-level `projectId` string. Under one workspace lock, d2e selects that target (switching only if needed), parses the route fields, performs the write or read, and builds any returned state. A non-string value returns `invalid_request`; an unknown id returns `project_not_found` and leaves the active project unchanged. Read-only POST routes can therefore still change project selection and emit `d2e:workspace-changed`.
- The `sampleAssembly` template copies the built-in `遥控车底盘` seed: 5 parts, 1 assembly with 1 constraint, and next id 13. Creation still writes ordinary project files and returns automation state for the newly active project.
- The parent/child direction of a constraint is meaningful: `a` is the parent frame and `b` is the child; `offset` runs along the parent anchor's world direction.
- `pointCoincident` requires two point anchors (for example the default `origin` / 中心点 anchor), places the child point at the parent point with the same offset input, and leaves the child's rotation unchanged. The HTTP route accepts it; the bundled `d2e_add_assembly_constraint` tool currently restricts `kind` to `faceCoincident` and `coaxial`.
- `generate` saves the edited recipe before evaluating it. A failed evaluation can therefore leave the recipe changed while the previous geometry remains; on failure, read `d2e_state` before retrying.
- `export` always exports the part's **saved** recipe, never an unsaved script. `path` is absolute; `relativePath` is relative to the targeted project folder.
- `fixed` instances are solver roots. Constrained non-fixed instances are solver-driven and may move when a transform or constraint changes.
- A shared automation operation mutex serializes automation calls, including target selection, route dispatch and state changes. Only `GET /v1/health` and `POST /v1/presence` bypass it so they stay responsive during a long operation. Geometry generation and export hold that automation lock across the Sculta call, so other automation tool calls wait. Workbench Tauri commands do not take the automation lock, but share the workspace mutex.
- Project-scoped routes are also atomic against workbench commands. `with_project` / `with_project_snapshot` hold the workspace mutex while selecting the target, parsing fields, performing the action and (for state routes) reading back the snapshot; a UI switch or project creation cannot land between those steps. `ensure_project` remains a standalone selection helper and is tested, but automation uses the scoped helpers.
- Async geometry generation selects and saves the recipe under one workspace lock, runs Sculta without that lock, then commits and builds the returned snapshot under one final lock. If a UI switch or project creation changed the active project during the Sculta run, the commit is rejected and no write is redirected to the new project. Export selects and plans under one lock; the planned job pins the selected project's absolute script and output paths, so a later UI switch cannot redirect it. Sculta evaluation and export run on d2e's blocking pool. Automation requests that may change project state also emit the workbench refresh event.

## DSH plugin

The bridge is the [dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) bundle, package `@local/d2e-dsh`, Host row id `d2e-dsh`, with its Client entry exported as `./client`. The Host registers 16 tools in the Host tool registry:

| DSH tool | d2e API |
| --- | --- |
| `d2e_status` | `GET /v1/health` |
| `d2e_state` | `POST /v1/projects/state` |
| `d2e_sculta_reference` | none — static plugin reference for Sculta-Pipe units, examples and limits |
| `d2e_refresh` | `POST /v1/refresh` |
| `d2e_create_project` | `POST /v1/projects` (`template?`: `empty` or `sampleAssembly`) |
| `d2e_create_part` | `POST /v1/parts` |
| `d2e_create_assembly` | `POST /v1/assemblies` |
| `d2e_load_part_script` | `POST /v1/parts/script` |
| `d2e_generate_part_geometry` | `POST /v1/parts/geometry/generate` |
| `d2e_export_part_geometry` | `POST /v1/parts/geometry/export` |
| `d2e_add_assembly_instance` | `POST /v1/assemblies/instances` |
| `d2e_remove_assembly_instance` | `POST /v1/assemblies/instances/remove` |
| `d2e_set_instance_transform` | `POST /v1/assemblies/instances/transform` |
| `d2e_set_instance_fixed` | `POST /v1/assemblies/instances/fixed` |
| `d2e_add_assembly_constraint` | `POST /v1/assemblies/constraints` |
| `d2e_remove_assembly_constraint` | `POST /v1/assemblies/constraints/remove` |

All 16 tools are gated per conversation. A conversation becomes enabled only when the user binds a project from the 3D2Everything composer control. The Host stores `{ projectId, projectName }` per DSH Session id in the DSH storage domain `d2e_dsh_bindings` (table `sessions`); if that storage service is unavailable it falls back to an in-memory map. A missing record means disabled: every `d2e_*` tool, including `d2e_status` and `d2e_sculta_reference`, is wrapped by a binding gate and returns tool error code `d2e_not_enabled` before any HTTP request. Binding lookup walks the `parentSession` chain nearest-first, so a subagent or forked Session inherits its parent conversation's binding. There is no active-project fallback. A DSH project-folder Workspace is only useful for sidebar grouping; it does not enable or bind the plugin.

For enabled conversations, `d2e_status` still returns the health payload including `projectsRoot`, while every project-state read or mutation sends the bound explicit top-level `projectId` (`d2e_state` posts to `/v1/projects/state`). `d2e_create_project` accepts `template: "empty" | "sampleAssembly"`; it creates and activates the new project in d2e for its returned state, but the Host keeps the conversation's existing binding. There is no model-facing tool to switch or forge a binding; the user-facing bind/disable routes are owned by the composer control. The old `d2e_switch_project` tool and workspace-derived binding are gone.

State, status, reference and recipe reads are marked concurrency-safe and may run in parallel; every enabled project-scoped call brings d2e to the bound project, so `d2e_state` and mutations can change d2e's active project to it. All mutations, refresh and long geometry/export calls are not concurrency-safe, so DSH does not execute two edits against the same project in parallel. Mutations default to a 30-second timeout; Sculta generation and export allow 300 seconds on both the tool and the HTTP request. The heartbeat is independent of tool calls and uses a short 1.5-second request timeout; it keeps retrying quietly when d2e is not running. Plugin-side argument validation rejects wrong types, missing or extra fields and invalid enum values before any HTTP request. HTTP redirects are rejected so the bearer token is never forwarded.

### Composer control (Client half)

`client.js` is loaded through the package's `dsh.client` metadata (`platform: web`, `immediately: true`, injecting `@deepseek-ai/dsh-client-ui-conversation`). It registers control id `d2e-project-control` in the `conversation.input.left` slot at order 10 with locale namespace `d2e-project` (Chinese/English strings), placing it immediately after DSH's shipped `agent-preset` mode/agent selector. When disabled the chip reads **3D2Everything**; when enabled it shows **3D2Everything · project-name**. Clicking it opens a document-body-portaled popover using DSH theme tokens: d2e status, a project selector, an **启用并绑定** / **更改绑定** / **打开项目** primary action, and **停用插件** when enabled. It polls `/d2e-panel/session-info` every five seconds while mounted and uses a sequence guard to ignore stale responses. There is no `conversation.chat.turnTail` registration and no per-answer project card.

The Host serves the control through three authenticated, owner-only routes on DSH's web server:

| Route | Method | Purpose |
| --- | --- | --- |
| `/d2e-panel/session-info` | GET (`?sessionId=`) | `{ connected, error, enabled, binding, projects, activeProject }`; connected results also include `bindingValid`. `error` describes an unreachable d2e. |
| `/d2e-panel/bind` | POST (`?sessionId=&projectId=`) | Validate the chosen id against d2e state, switch d2e to it via `POST /v1/projects/active`, store the per-Session binding, return `{ ok: true, binding }`. Unknown project: 409 `project_not_found`. |
| `/d2e-panel/disable` | POST (`?sessionId=`) | Delete the Session's binding record, return `{ ok: true }`. |

The routes resolve bindings along the same `parentSession` chain, so a child Session's info reports the inherited project. Missing `sessionId`/`projectId` returns 400 `invalid_request`; bind failures talking to d2e return 502 `d2e_unavailable`; disable storage failures return 500 `binding_store_failed`. The control never reads model credentials or stores conversations.

### Connection indicator

The desktop frontend polls the read-only Tauri command `get_dsh_status`, which returns `{ connected: boolean, lastSeenAgoMs: number | null }`. It reflects the same shared presence timestamp updated by `POST /v1/presence`; it does not call DSH or require DSH credentials. The UI keeps no model setting, conversation, or DSH token. The status bar shows **DSH 在线** while heartbeats arrive; when DSH exits, the plugin unloads, or its heartbeats stop, the six-second TTL expires and it switches to **DSH 离线**.

The row accepts an optional `controlFile` value when the d2e app-data folder is non-default:

```yaml
- insert:
    - id: d2e-dsh
      name: '@local/d2e-dsh'
      config:
        controlFile: 'C:\Users\user\AppData\Roaming\com.threed2everything.desktop\d2e-automation.json'
```

`D2E_CONTROL_FILE` in the environment takes effect when `controlFile` is absent. The plugin has display metadata in Chinese and English, an original icon, and no model or network dependency beyond the local API. It runs as a Host tool provider and adds no chat UI; its Client half only renders the compact composer control because DSH already owns the conversation surface.

## Verification

- `cargo test --workspace` passes 98 tests (d2e-core 53, d2e-desktop 31, plugin-api 5, plugin-demo 2, sculta 6 unit + 1 integration). Host tests start the automation server on an ephemeral loopback port against a temporary project root and cover authentication, routes, project templates, `projectId` selection (including `invalid_request` for wrong types and `project_not_found` for unknown ids), and health/presence bypassing the operation lock while state routes wait. Deterministic hook tests hold the workspace lock against a concurrent UI switch and verify that scoped routes cannot have their write redirected.
- In the separate [dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) repository, `node --test test/plugin.test.mjs` passes 17 tests against a mock HTTP server: 16-tool registration and disposal, disabled-conversation refusal with `d2e_not_enabled`, explicit `projectId` on state and mutations, parent-session binding inheritance, template forwarding while keeping the current binding, argument/token/default-offset/long-operation routes, domain errors, redirect rejection, the missing-app message, the Sculta reference, presence heartbeat, owner-only Host `session-info`/`bind`/`disable` routes with child inheritance, and Client registration in `conversation.input.left` with no `turnTail` registration.
- `pnpm typecheck` and `pnpm build` pass (58 frontend modules). A live UI run on the rebuilt d2e app opened the New Project dialog, selected 示例装配, created `测试样机`, and landed on the `底盘总成` tab with 5 instances and 1 constraint while the status bar showed **DSH 在线**.
- A real installed DSH Host probe in a disabled conversation returned exactly `d2e_not_enabled`, proving tool gating and binding-storage open. Slot inspection showed `d2e-project-control` active in `conversation.input.left` after `agent-preset` and no d2e occupant in `conversation.chat.turnTail`. The DSH composer visual UI could not be inspected through CUA because app access timed out; no live bind click was verified. Binding, switching and storage behavior are covered by the unit tests and route tests above.
- An earlier live bridge run on 2026-12-28 created a part and assembly, added and unfixed instances, added a `faceCoincident` constraint, generated real 372-triangle 96×58×4 mm geometry, reloaded the saved recipe, exported an 18,684-byte STL and removed the constraint/instance. The workbench showed the new project files and real geometry without a manual refresh; its status bar showed **DSH 在线** while a heartbeat process was active and **DSH 离线** after it stopped.

![The New Project dialog with searchable blank and sample templates, a read-only location and a live path preview](assets/d2e-new-project-dialog.png)

![The created sample project open on the 底盘总成 tab with 5 instances and 1 constraint, and DSH 在线 in the status bar](assets/d2e-new-project-result.png)

![3D2Everything workbench after DSH-driven modeling, showing real Sculta geometry and the DSH 在线 status indicator](assets/dsh-e2e-connected.png)
