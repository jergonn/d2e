# Sculta geometry kernel integration (iteration 1 spike)

Status (updated in iteration 5): **bundled and wired into the desktop host**.
The adapter crate `crates/d2e-sculta` drives the pinned Sculta v0.5.0
executable as a child process. The binary is now committed under
`apps/desktop/src-tauri/resources/` with its GPL license/notice and is called
by the host's generation/export commands; see
[iteration-5.md](iteration-5.md) and
[sculta-app-contract.md](sculta-app-contract.md). The notes below document the
original spike and remain the kernel/reference basis.

## Kernel version and provenance

| Item | Value |
| --- | --- |
| Project | [wrong-nebula/sculta](https://github.com/wrong-nebula/sculta), release [v0.5.0](https://github.com/wrong-nebula/sculta/releases/tag/v0.5.0) |
| Asset | [sculta-windows-x86_64.zip](https://github.com/wrong-nebula/sculta/releases/download/v0.5.0/sculta-windows-x86_64.zip) |
| Archive size | 7,007,545 bytes |
| Archive SHA-256 | `99af881e209b72d4fadd06d047e3b774b9e362570ac7c5f93041c22ee1a0a16c` (expected and verified) |
| Executables extracted | `sculta.exe` 8,490,496 bytes (used by the adapter); `sculta-mcp.exe` 8,188,928 bytes (not used) |
| Version reported | `sculta 0.5.0`; `sculta doctor` reports `0.5.0 windows-x86_64` |
| License | GPL-3.0-or-later (per the upstream project) |

### Obtaining the binary

The adapter looks for an explicit path or `D2E_SCULTA_BIN`; this repo's
integration test falls back to `.tools/sculta/extracted/sculta.exe` (gitignored).

```powershell
New-Item -ItemType Directory -Force -Path .tools/sculta | Out-Null
$zip = ".tools/sculta/sculta-windows-x86_64.zip"
curl.exe -L --fail -o $zip "https://github.com/wrong-nebula/sculta/releases/download/v0.5.0/sculta-windows-x86_64.zip"
(Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
# must print 99af881e209b72d4fadd06d047e3b774b9e362570ac7c5f93041c22ee1a0a16c
Expand-Archive -LiteralPath $zip -DestinationPath .tools/sculta/extracted -Force
$env:D2E_SCULTA_BIN = (Resolve-Path .tools/sculta/extracted/sculta.exe).Path
```

The zip contains only the executables; language details came from `sculta --help`
and `sculta spec [--topic curves|limits|scene|...]` (saved locally under
`.tools/sculta/docs/`).

## Sample recipe and outputs

Recipe: [`fixtures/sculta/chassis.sculta`](../fixtures/sculta/chassis.sculta) — a
96 × 58 × 4 mm mounting plate with R8 corners and two Ø6.4 mm through holes on
the X axis at x = ±34 mm. Units are metres by default; the recipe calls
`units("mm")` and the GLB is converted to metres by Sculta.

| Output | Size | Check |
| --- | --- | --- |
| [`fixtures/sculta/chassis.glb`](../fixtures/sculta/chassis.glb) | 13,468 bytes | Magic `glTF`, container version 2, declared length 13,468 = file size; `sculta inspect` reports `watertight: true`, 1 component, 0 boundary / non-manifold edges |
| [`fixtures/sculta/chassis-preview.png`](../fixtures/sculta/chassis-preview.png) | 30,251 bytes | 768×768 PNG, iso view, 2× antialiasing (`--view iso --size 768 --aa`) |

Geometry reported by `sculta eval --json`: 184 vertices, 466 edges, 280 faces,
372 triangles, Euler characteristic −2, genus 2, signed volume
21,794.515 mm³, bbox [−48, −29, 0]…[48, 29, 4] mm. `sculta inspect` on the GLB
reports 0.096 × 0.058 × 0.004 m, two cylindrical bores of Ø6.4 mm, and
`ok: true` with no warnings.

Regenerate (from the repo root, after extracting the binary):

```powershell
.tools/sculta/extracted/sculta.exe eval --scene --out fixtures/sculta/chassis.glb `
  --render fixtures/sculta/chassis-preview.png --view iso --size 768 --aa `
  fixtures/sculta/chassis.sculta
```

## Verified CLI contract

`sculta --help` and `sculta help eval` show:

```text
sculta eval [options] [file|-]
  --json  --scene  --no-fs  --out|-o FILE  --render PNG  --view VIEW
  --size PX  --aa  --strict|--no-strict (default strict)
```

The adapter always invokes (`Command` arguments directly, never a shell):

```text
sculta eval --json --scene --no-fs --out <abs>/<stem>.glb
       [--render <abs>/<stem>.png --view <quad|front|back|right|left|top|iso> --size <16..4096> [--aa]]
       <abs recipe.sculta>
```

- `--scene` exports all named parts (without it only the last-modified part is
  exported and Sculta warns).
- `--no-fs` keeps recipes from reading other files; self-contained recipes only.
- Exit codes: 0 success, 1 script/I/O/export error, 2 invalid CLI usage,
  3 strict manifold/invariant check failure.
- With `--json`, stdout is one JSON object. Success has `ok: true`, `parts`
  keyed by name (verts/edges/faces/tris, euler, genus, watertight,
  consistent_winding, non_manifold_edges, non_manifold_verts, boundary_edges,
  degenerate_faces, nan_verts, components, signed_volume, volume,
  surface_area, bbox_min/max, size, tags), `elapsed_ms`, `warnings`, `text`,
  plus `diff` and sometimes `unit`. Errors look like
  `{"error":"line 2: expected ')', got identifier 'cut'","ok":false}` with
  exit code 1. Some warnings are also echoed to stderr as `NOTE: ...`.
- Export itself does not print the output paths, so the adapter derives them
  from the output directory and stem and validates them on disk.

Captured during the spike: normal eval exit 0 / `ok:true`; syntax error exit 1
with `ok:false`; missing recipe exit 1 with `ok:false`; missing output
directory exit 1 with `ok:false` (the adapter therefore creates the directory
first).

## Adapter API (`crates/d2e-sculta`)

Synchronous, no Tauri/async dependencies; only `serde` and `serde_json` from
workspace dependencies.

| Item | Purpose |
| --- | --- |
| `Sculta::new(path)` | Explicit executable path or bare command name. |
| `Sculta::from_env()` | Reads `D2E_SCULTA_BIN` (`ScultaError::BinaryNotConfigured` if unset/empty). |
| `Sculta::with_timeout(Duration)` | Wall-clock limit per eval (default 30 s). |
| `Sculta::eval(&recipe, &EvalOptions)` | Runs one eval/export and returns `Result<EvalReport, ScultaError>`. |
| `EvalOptions::new(dir, stem)` | Output directory + stem; builders `.with_preview(PreviewView)`, `.with_preview_size(px)`, `.with_antialias(bool)`. |
| `EvalReport` | `glb_path`, `glb_bytes`, `preview_path`/`preview_bytes` (when requested), `unit`, `elapsed_ms`, `parts: Vec<PartSummary>`, `warnings`, `summary`, raw `stdout`/`stderr`; `.part(name)` lookup. |
| `PartSummary` | Vertices/edges/faces/triangles, genus, components, watertight, consistent_winding, non-manifold/boundary edge counts, volume, surface area, size and bbox. |
| `ScultaError` | `BinaryNotConfigured`, `BinaryNotFound`, `RecipeNotFound`, `InvalidOptions`, `Io`, `Spawn`, `Timeout`, `Evaluation`, `InvalidResponse`, `InvalidExport`; process-backed variants carry stdout/stderr. |

Behaviour details:

- The output stem must be 1–64 ASCII letters/digits/`-`/`_`, starting with a
  letter or digit; this prevents path traversal. Recipe and output directory
  paths are made absolute before being passed as arguments.
- `output_dir` is created if missing. Existing `<stem>.glb` and `<stem>.png`
  in that directory are removed before the run so stale files are never
  returned as fresh output.
- stdout/stderr are drained concurrently on reader threads while the parent
  polls the child with `try_wait`; on timeout the child is killed and reaped
  and `ScultaError::Timeout` is returned with whatever was captured.
- On exit 0 with `ok:true` the adapter checks the GLB header (magic `glTF`,
  version 2, declared length equals on-disk size) and, when requested, the PNG
  signature, before returning `EvalReport`.
- Exit 0 with `ok:false`, or non-zero exit with JSON or plain-text diagnostics,
  becomes `ScultaError::Evaluation`. Exit 0 with unparseable stdout becomes
  `InvalidResponse`. Exit 0 + `ok:true` with a missing/corrupt output becomes
  `InvalidExport`.

Tests:

- Unit tests cover env lookup, stem validation, success/error JSON parsing,
  missing-binary mapping, and pre-spawn rejection of a missing recipe/bad
  options.
- `crates/d2e-sculta/tests/chassis.rs` locates `D2E_SCULTA_BIN` or
  `.tools/sculta/extracted/sculta.exe`, evaluates `fixtures/sculta/chassis.sculta`
  into a fresh temp directory, and asserts watertight/genus-2 topology,
  volume, size, preview and GLB header. It prints a skip note and passes when
  neither binary exists.
- Run: `cargo test -p d2e-sculta`. The integration test's temp directory is
  unique per run and deleted afterwards.

## License note

Sculta is distributed under GPL-3.0-or-later. Keeping the executable under the
gitignored `.tools/sculta/` for internal prototyping does not vendor Sculta
source into this repository, but shipping it as a bundled sidecar or
distributing a product that uses it will need a license review (GPL
obligations for the combined distribution, or separate terms from upstream).
No upstream code is copied into `crates/d2e-sculta`; it is a process boundary
only.

## Limitations / next steps

- Windows `sculta.exe` only for now; `Sculta::new` is cross-platform by path,
  but bundling/signing/updating the sidecar is out of scope for this iteration.
- Blocking synchronous call; no progress stream, cancellation token, job queue,
  or concurrent-run management. The timeout kills only the direct child.
- One recipe and one export per call; no `lint`, `inspect`, `convert`, SVG
  blueprint, STEP/STL, camera file, or format selection yet.
- `--no-fs` is always on, so recipes cannot `load` other files. Other flags
  (`--unit`, `--strict/--no-strict`, `--chord-tol`, `--pivot`, `--profile`) are
  not exposed; recipes must set `units()` themselves.
- stdout must be a single JSON observation; anything a recipe prints would
  break parsing and surface as `InvalidResponse`.
- No automatic binary/version check (`SCULTA_VERSION` is documentation only)
  and no fallback discovery beyond explicit path / `D2E_SCULTA_BIN`.
- Partial outputs from failed runs are not cleaned up automatically (stale
  outputs are removed before the next run with the same stem).
- Host wiring (Tauri sidecar permissions, plugin command boundary, UI preview
  display) is intentionally left to the next step.
