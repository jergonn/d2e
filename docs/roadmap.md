# Remaining work after iteration 6

This is the gap list against the goals: a project-based 3D workbench where a
designer and AI create real parts, assemble them, keep drawings linked, and
deliver printable or integration-ready output. It is ordered by dependency,
not by how impressive each item sounds.

## Already in place

- Tauri 2 + React/TypeScript/Three.js desktop workbench, now in the AI-first
  shell: `AI 设计台` main surface, `模型验证` pane, `项目文件` drawer and
  `属性/建模/装配/插件` detail tabs. Pure-file project folders under
  `<Documents>\3D2Everything` with legacy migration, and a pure-Rust core.
- Parts, anchors, assembly instances, unit-quaternion transforms, fixed roots,
  face-fit and coaxial constraints with a deterministic solver.
- Manual assembly UI (add/remove instances, selection, transform gizmo/numeric
  edit, fixed toggle, constraints, solver-driven notes) and a persisted
  workspace.
- Real OpenAI-compatible model chat with project context and server-side key
  storage (live OpenCode gateway test and chat verified).
- **Sculta v0.5.0 is bundled and wired into the host and viewport.** A per-part
  `model.sculta` recipe runs through the real engine; a watertight single solid
  produces real GLB/PNG under `geometry/<part>/`, appears in part and assembly
  views, and can be exported to STL/3MF from the `建模` tab. Live verification:
  372 triangles / 96×58×4 mm chassis, STL + 3MF files written.
- **AI agent tools are live in iteration 6.** Native OpenAI-compatible
  `tool_calls` drive 10 validated active-project commands in a bounded Rust
  loop (create parts/assemblies, build Sculta geometry, add/remove instances,
  move/rotate, fix, add/remove constraints, export STL/3MF). Every turn
  returns a trace and fresh snapshot; failures are fed back to the model. A
  live OpenCode probe executed add-instance + fixed + face-coincident
  constraint successfully on a temp project copy (real user project untouched).

## P0 — the still-missing minimum deliverable loop

1. ~~**Wire Sculta into the host and viewport**~~ — **done in iteration 5** for
   a single user-run recipe per part. Still open from this item: immutable
   revisions, rendering diagnostics in the viewport beyond the typed error,
   and recipes/revisions for the remaining seed parts. Real geometry is now
   compiled, selected, rendered and exported; the user's existing assembly
   has no `底盘` instance so its four placeholder instances remain
   placeholders until built and added.

2. **Real part parameters, revisions and history**
   - Give parts a recipe, typed editable parameters, generation status and
     immutable revisions; add undo/redo and project version snapshots.
   - Anchor editor and part-level validation; regenerate dependent instances
     when a part revision changes.
   - Acceptance: changing a parameter regenerates the part and updates
     assemblies/drawings, with a reversible history trail.

3. ~~**AI tool calling and design actions**~~ — **done in iteration 6** for the
   10 active-project tools. Still open from this item: per-action human
   confirmation, undo/revert and a persistent audit history; GUI visual
   verification of the trace was blocked by a locked desktop at the end of the
   round (the backend tool loop was verified live headlessly).
   - Add photo/sketch input for reference-hardware envelopes, with key
     dimensions confirmed by the user (never treated as precise measurements);
     mark reference parts so they are excluded from print output.
   - Persist per-project conversations and tool results; streaming is optional.
   - Acceptance: a text request can produce a reviewed part revision or
     assembly change from the current project, and every AI action is
     attributable, confirmable and undoable.

4. **Assembly depth and checks**
   - Anchor editing and roll/orientation control; more mates (parallel,
     distance, concentric hole/fastener, etc.), subassemblies, instance
     visibility/locking.
   - Interference/clearance checks, anchor/constraint consistency, watertight
     and printability checks; clear error locations.
   - Acceptance: a multi-part RC chassis can be assembled with inspectable
     operations and a failing check identifies the conflicting entities.

5. **Drawings, BOM and delivery**
   - Linked part and assembly drawings (PDF/SVG), key dimensions, part numbers
     and BOM; automatic update after model/assembly changes.
   - 3MF/STL (and STEP where appropriate) print export, GLB + manifest for
     scene integration, immutable delivery snapshots and re-openable versions.
   - Acceptance: the RC chassis produces a drawing/BOM package and a printable
     3MF/STL set containing designed parts only.

## P1 — platform and business extension

6. **Executable plugin system**
   - Current plugins are descriptors only. Add real host-side handlers for AI
     tools, exporters, checkers and templates; official plugin boundaries and
     version compatibility; enable/disable and failure isolation. No untrusted
     third-party dynamic loading until isolation is designed.

7. **Pure-file operations hardening**
   - Stay file-based (no database): native project-root/folder picker
     (including project directories outside Documents), file watcher/live
     reload, rename/delete/duplicate, backup/recovery UI, inter-process locking
     and crash-safe multi-file transactions.

8. **AI expansion and provider support**
   - Conversation persistence, streaming, provider presets, local-model
     tooling, proxy configuration, token/cost visibility and safe key
     encryption via the OS credential store. Current key storage is a local
     app-data file, not an OS keychain.

9. **Warehouse scenario plugin**
   - Racks, totes, conveyors, slots/anchors, business IDs, GLB + manifest and
     an optional Web runtime. This is the first proof that the core can support
     a second scenario without hardcoding it.

## P2 — later, not in the first usable release

- Cloud collaboration, permissions and multi-user sync.
- Kinematic/dynamic simulation, animation, photoreal rendering/camera/light
  design, CAM/slicing and tolerance certification.
- Full CAD constraint solver, weldments, sheet metal, surfacing and sculpting.
- Dynamic third-party plugin marketplace.
- Mobile targets and non-Windows packaging.

## Engineering backlog (parallel, as features land)

- Replace hand-written TypeScript IPC mirrors with generated bindings.
- Expand automated tests: end-to-end Tauri window tests, real-provider smoke
  tests with a user-supplied key, migration/fixture coverage, performance
  benchmarks for large projects and mesh generation.
- Code-sign the Windows binaries/installer and verify the NSIS install/uninstall
  flow on a clean machine.
- Accessibility audit, keyboard navigation coverage and reduced-motion audit
  across all new AI/assembly states.
