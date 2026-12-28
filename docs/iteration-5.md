# Iteration 5 — Sculta inside the app

> Historical note: the AI read-only statements below describe iteration 5.
> Iteration 6 ([iteration-6.md](iteration-6.md)) added native tool calling for
> geometry, assembly and export. The Sculta pipeline described here is still
> current.

This round stopped treating Sculta as a spike. A part can now be built from a
real `model.sculta` recipe, and the desktop app runs the bundled Sculta engine,
loads the resulting GLB into its 3D viewport and exports STL/3MF from the same
saved recipe.

The AI-first shell from `c94a66f` is preserved: the AI conversation is the main
surface, the model is a verification pane, and project files are a drawer. The
modeling work lives in the `建模` tab under that verification pane.

## What changed

- **Bundled engine** — pinned Sculta v0.5.0 is shipped as a Tauri resource
  (`resources/sculta.exe`, 8,490,496 bytes) with the GPL-3.0 license and notice.
  The host resolves `D2E_SCULTA_BIN`, Tauri resource paths, executable-relative
  resources, then the dev `.tools` fallback. The webview gets no shell or file
  permission; Rust alone launches it with fixed arguments.
- **Per-part recipe and artifacts**:
  - `parts/<part>/model.sculta` — source recipe, saved atomically before a run;
  - `geometry/<part>/geometry.json` — host metadata;
  - `geometry/<part>/model.glb` and `model.png` — real Sculta output.
- **Validation** — a successful run must return exactly one named solid that
  is watertight and a single component, with valid finite bounds/volume.
  Syntax errors and Sculta diagnostics are returned as readable typed errors.
  Failed runs keep the previous GLB/metadata and the newly edited script.
- **Commands** — `load_part_script`, `generate_part_geometry`,
  `read_part_glb`, `export_part_geometry` (STL and 3MF). `AppSnapshot` now
  carries `geometries: PartGeometryView[]`, rebuilt from disk on every scan.
- **真实视口** — with geometry present, a part tab loads the GLB through
  `read_part_glb` and renders it with Three.js `GLTFLoader`; the placeholder is
  removed. Assembly instances display real GLBs (metres converted to the
  workspace millimetre scale) and keep placeholders only for parts that have no
  geometry. Selection, highlight, transform gizmo and solver rules remain.
- **建模 panel** — shows the recipe editor, `运行 Sculta`, a known-valid
  chassis example, geometry stats, and `导出 STL` / `导出 3MF`. Drafts survive
  tool/tab switching; a dirty draft is not overwritten by a refresh.

The full host/UI contract is in
[sculta-app-contract.md](sculta-app-contract.md).

## Live verification (Windows x64, 2026-12-25)

Using the rebuilt release executable and the real project
`C:\Users\sky\Documents\3D2Everything\遥控车底盘`:

- Opened `底盘` → `建模` → `载入示例` → `运行 Sculta`.
- Result in the real app: **水密 · 372 三角面 · 184 顶点 · 280 面 ·
  96 × 58 × 4 mm · 21,794.51 mm³ · Sculta v0.5.0**.
- The viewport showed the real blue rounded plate with two holes and a caption
  `Sculta 真实几何 · 372 三角面 · 96 × 58 × 4 mm`.
- `导出 STL` produced `exports/底盘.stl` (18,684 bytes).
- `导出 3MF` produced `exports/底盘.3mf` (23,938 bytes).
- For an assembly check, a temporary instance of `底盘` was added to
  `底盘总成`; the pane reported **1 个实例使用 Sculta 真实几何，4 个占位** and
  rendered the real chassis alongside the four placeholders. The temporary
  instance was then removed, restoring the user's assembly to 4 instances and
  0 constraints.
- The user's original assembly does not currently contain a `底盘` instance;
  all four existing instances are placeholder-only parts until those parts get
  their own recipes.

![Real Sculta chassis in the part view](assets/iteration-5-sculta-part.png)

![Real chassis mixed with placeholder instances in the assembly view](assets/iteration-5-sculta-assembly.png)

## Checks

- `pnpm --filter @d2e/desktop typecheck` — passed.
- `pnpm --filter @d2e/desktop build` — passed.
- `cargo fmt --all -- --check` — passed.
- `cargo test --workspace` — **99 tests passed**: 30 AI, 38 core, 17 host,
  5 plugin API, 2 demo plugin, 6 Sculta unit, 1 Sculta integration.
- `pnpm desktop:build` — passed; release exe 25,557,996 bytes, NSIS installer
  7,465,531 bytes (about 7.12 MiB). `target/release/resources/sculta.exe` is
  present next to the exe.
- Live checks covered real generation, GLB rendering in a part and an assembly,
  both export buttons, and the model files on disk. The app window was left
  open after verification.

## Still missing

- **AI still cannot execute this.** The conversation remains read-only; there
  is no tool-calling loop from AI to `generate_part_geometry` (or any other
  project command). The Sculta panel is user-driven today. This is the next
  gap, not a claim of autonomy.
- No sample generation for the other parts, no AI-written recipe, no STEP
  export, no revision history, no live external file watcher, no GUI parameter
  fields; the recipe editor is the parameter source. The AI-first shell's
  `AI 只读对话` badge is still accurate.
- Sculta is GPL-3.0-or-later and is bundled unmodified with its license text
  and notice. A written offer/source pointer for the exact upstream archive
  should be checked before distributing outside this local project.
