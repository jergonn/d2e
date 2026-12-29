# Sculta host integration contract — iteration 5

This iteration makes Sculta a real engine inside the desktop app. A part can
own a `model.sculta` recipe; the user (and later AI) can run it to get a real
GLB, and the viewport shows that GLB instead of a placeholder. STL and 3MF
exports are produced from the same saved recipe.

AI tool calling is **not** part of this iteration. The goal is the real
geometry pipeline first.

## Files in one project

```text
parts/<partFolder>/
  part.json
  model.sculta                 # recipe source (created on first run)
geometry/<partFolder>/
  geometry.json                # metadata written by the host
  model.glb                    # output of Sculta eval
  model.png                    # preview output
exports/
  <safe part name>.stl         # written on demand
  <safe part name>.3mf
```

`geometry/<partFolder>/geometry.json` is an internal, versioned metadata file
owned by the host. It records `{formatVersion:1, partId, glb:"model.glb",
preview:"model.png"|null, scultaVersion, scriptHash, watertight, triangles,
vertices, faces, volume, size, warnings}`. Files are written atomically.
Part/model/geometry paths are resolved from the actual workspace part folder,
not from display names alone.

## Snapshot additions

`AppSnapshot` keeps every existing field and adds `geometries: PartGeometryView[]`.

```ts
interface PartGeometryView {
  partId: string;
  glb: string;              // relative to project root: "geometry/<folder>/model.glb"
  preview: string | null;   // "geometry/<folder>/model.png" or null
  scriptPath: string;       // "parts/<folder>/model.sculta"
  watertight: boolean;
  triangles: number;
  vertices: number;
  faces: number;
  volume: number | null;    // mm^3
  size: [number, number, number] | null; // mm
  scultaVersion: string;
  warnings: string[];
}
```

Only successful, single-part, watertight geometry has a view entry. It is
rebuilt from disk when snapshots are made; invalid/missing metadata is skipped
without deleting files. Geometry views belong to the active project.

## Commands

| Command | Args | Result |
| --- | --- | --- |
| `load_part_script` | `{ partId }` | `string` — script text, or `""` if the part has no `model.sculta` yet |
| `generate_part_geometry` | `{ partId, script }` | `AppSnapshot` |
| `read_part_glb` | `{ partId }` | `number[]` raw GLB bytes (bounded, e.g. max 64 MiB) |
| `export_part_geometry` | `{ partId, format: "step" \| "glb" \| "stl" \| "3mf" \| "pdf" \| "svg" \| "dxf", destination?: string }` | `{ format, path, relativePath, bytes }` |

New typed errors include `sculta_not_available`, `sculta_evaluation_failed`,
`sculta_invalid_geometry`, `part_geometry_not_found`, `invalid_sculta_script`,
`export_failed`; all Chinese messages, existing `{code,message}` shape.

### generate_part_geometry

1. Validate active project + partId and script (trim/non-empty, max 64 KiB).
2. Save the script atomically as `parts/<partFolder>/model.sculta` before
   running, so a failed attempt does not lose what the user typed.
3. Run the bundled Sculta executable. It is a child process with direct args,
   `eval --json --scene --no-fs --out ... --render ... --view iso --size 768
   --aa <abs recipe>`, timeout ~30 s, never a shell. Use the existing
   `d2e-sculta` adapter or extend it minimally.
4. Require a successful parse with exactly one named solid and
   `watertight == true`. Multi-solid/non-watertight/invalid output rejects with
   a typed error; keep any previous geometry/metadata intact if the new run
   fails (still leaving the edited script saved).
5. On success atomically write `model.glb`, `model.png` and `geometry.json`
   under `geometry/<partFolder>/`, then return a fresh snapshot with the new
   geometry view.
6. The subprocess must not block the webview/UI for long. Prefer a blocking
   pool for the Sculta run; do not hold the workspace mutex across it if that
   is straightforward. If that creates race hazards, a short synchronous
   command is acceptable for this prototype, but document the choice.
7. Do not modify part anchors/transforms. Sculta's own script errors should be
   surfaced in a concise readable message (preserve useful compiler lines);
   never include API keys or unrelated files.

### read_part_glb / export

- `read_part_glb` reads the current geometry view's GLB from the active
  project; missing metadata/file -> `part_geometry_not_found` (or an export
  error). It never launches Sculta.
- `export_part_geometry` uses the saved `model.sculta` (not unsaved editor
  text) and runs Sculta with `--scene --no-fs --out` to the chosen destination
  folder, or to `exports/<sanitized part name>.<ext>` when no destination is
  supplied; verify the file exists and is non-empty. It returns absolute
  `path`, project-relative `relativePath` for the default folder (or just the
  file name for a custom folder), and byte count. A custom destination must be
  an absolute folder path; missing folders are created. Do not require
  `geometry.json` to exist for export. Reject unknown formats.

## Bundling Sculta

- The pinned binary is already staged at
  `apps/desktop/src-tauri/resources/sculta.exe` (Sculta v0.5.0, SHA-256
  `b8aa89542cb1985642fdb1d93ff48932fe3c32829485bf64a3ef63adf2c8e593`), with
  `SCULTA-LICENSE.txt` and `SCULTA-NOTICE.txt`.
- Add them to `bundle.resources` in `apps/desktop/src-tauri/tauri.conf.json`.
- Resolve the executable at runtime in this order: `D2E_SCULTA_BIN` env (if
  non-empty), Tauri resource dir candidates (`resources/sculta.exe`,
  `sculta.exe`), executable-dir candidates, and a development fallback under
  the repo `.tools/sculta/extracted/sculta.exe` walked up from the executable
  or current directory. Report a clear `sculta_not_available` error including
  the checked locations if none is found. Do not require a system install.
- Never expose a webview shell/file permission. Rust alone spawns Sculta with
  fixed args; no arbitrary commands, no network.

## Viewport / UI

- Right tool window gains a `建模` tab (short label). For an active part it
  loads `model.sculta` through `load_part_script`, shows a compact monospace
  script editor, `运行 Sculta` (calls `generate_part_geometry`), a load-example
  action (known-valid chassis script), geometry stats after success
  (`水密`, triangles, size, faces, vertices), `导出 STL`, `导出 3MF`, and
  inline busy/error/success state. For an assembly/no active part, show a
  short hint. Script drafts are per active part; do not silently discard a
  user-edited draft when the snapshot refreshes.
- When a part has geometry (`snapshot.geometries`), the part viewport must load
  `read_part_glb` and render the real GLB with Three.js `GLTFLoader` at the
  origin, fitted to the view; do not render the placeholder on top. Real
  geometry is in metres (Sculta unit conversion), while workspace assembly
  translations are in millimetres, so assembly instances must scale the GLB by
  1000 to keep the existing mm assembly scene consistent. For assemblies,
  render real GLB for parts that have geometry and the existing placeholder
  only for parts that do not. Selection/gizmo/solver behavior must keep
  working. Dispose loaded scenes/geometries/materials on unmount or part
  change; handle loading/error/empty states.
- After `generate_part_geometry` returns a snapshot, replace App state from it
  and let the viewport reload. Opening a part with no geometry can auto-select
  the `建模` tool so the next action is obvious; parts with geometry can keep
  the normal properties tool. Do not display a placeholder caption when real
  geometry is showing; use an honest `Sculta 真实几何` caption instead.
- `read_part_glb` returns a number array (JSON); convert to a `Uint8Array`
  buffer and parse with `GLTFLoader.parse`. Handle large responses gracefully
  (existing max 64 MiB; typed models are small). No new packages or arbitrary
  script execution in the webview.

## Out of scope / verification

- No AI tool call loop in this iteration, no background file watcher, and no
  live GLB texture/material fidelity beyond what GLTFLoader renders. STEP is
  supported as AP214 polyhedral B-Rep for parts and placed assemblies. It is
  reference geometry rather than a native parametric CAD feature model; solid
  modeling features and smooth CAD surfaces must be rebuilt in the target CAD
  system when feature-level editing is required. PDF/SVG/DXF four-view
  engineering drawings are supported as reference drawings with overall
  dimensions and a title block; tolerances, GD&T, BOM and production approval
  remain out of scope.
- Verify with temp project folders + the real Sculta binary in Rust tests, and
  in the release app: run the chassis script for `底盘`, see the real GLB in
  the part tab and in an assembly instance, export STEP, GLB, STL and 3MF, then
  export a project delivery ZIP and verify its files.
