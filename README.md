<p align="center">
  <img src="apps/desktop/app-icon.png" width="96" alt="3D2Everything app icon">
</p>

<h1 align="center">3D2Everything</h1>

<p align="center"><strong>A local-first Windows 3D modeling and assembly workbench, built for DeepSeek Harness.</strong></p>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> · <strong>English</strong>
</p>

<p align="center">
  <a href="https://github.com/jergonn/d2e/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/jergonn/d2e/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/jergonn/d2e/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/jergonn/d2e?display_name=tag&sort=semver"></a>
  <a href="LICENSE"><img alt="License: Apache 2.0" src="https://img.shields.io/badge/License-Apache%202.0-blue.svg"></a>
  <a href="https://github.com/jergonn/dsh-d2e-plugin"><img alt="DSH plugin" src="https://img.shields.io/badge/DSH%20plugin-dsh--d2e--plugin-4c6ef5"></a>
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-0078D6?logo=windows&logoColor=white">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white">
</p>

3D2Everything (`d2e`) is a local-first Windows desktop workbench for parts, assemblies, Sculta geometry and STL/3MF export. **DeepSeek Harness (DSH) owns the conversation, model selection and model credentials.** d2e is the deterministic modeling and assembly application that DSH drives through the separate [dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin).

There is no chat panel, model provider setting or API key inside d2e.

<p align="center">
  <img src="docs/assets/d2e-new-project-result.png" width="900" alt="3D2Everything showing a real Sculta assembly with instances, constraints and DSH online">
</p>

## Contents

- [Features](#features)
- [Download and install](#download-and-install)
- [Connect DeepSeek Harness](#connect-deepseek-harness)
- [Screenshots](#screenshots)
- [Build from source](#build-from-source)
- [Release automation](#release-automation)
- [How it works](#how-it-works)
- [Project data](#project-data)
- [Repository layout](#repository-layout)
- [Commands](#commands)
- [Known limitations](#known-limitations)
- [License and third-party notices](#license-and-third-party-notices)
- [Documentation](#documentation)

## Features

- **Pure-file projects.** One folder per project under the active projects root (`<Documents>\3D2Everything` by default, changeable to any absolute folder). `project.json`, `parts/<part>/part.json`, `assemblies/<name>.assembly.json`, `geometry/`, `drawings/`, `exports/` and `history/` are ordinary files written atomically. Projects stay editable, inspectable and easy to back up.
- **Parts and anchors.** Parts carry predefined anchors such as `top`, `bottom`, `axis-x`, `axis-z` and the point anchor `origin` / 中心点, plus part-specific anchors. Parts without a recipe show a placeholder.
- **Manual and programmatic assembly.** Assemblies hold placed instances and `faceCoincident`, `coaxial` or `pointCoincident` anchor constraints. A pure-Rust solver computes transforms and rejects conflicts without saving. Instances can be added, removed, moved, rotated, fixed/unfixed and constrained from the workbench or through DSH tools.
- **Real Sculta geometry and one-click export.** A part's saved `model.sculta` recipe is evaluated by the bundled Sculta process into a real GLB, loaded in the Three.js viewport. A successful result must be one watertight solid. **File → 导出项目或零件…** opens an export dialog: choose a single part or the whole project, then pick STEP / GLB / STL / 3MF or a **four-view engineering drawing** (PDF / SVG / DXF). The dialog's **导出位置** section can target any absolute folder (remembered per project) or restore the default project `exports/` folder. A project export writes one delivery ZIP containing per-part files, placed assembly STEP and GLB files where applicable, and placed four-view drawings with front/right/top/isometric wireframes, overall dimensions and a title block. The drawings are reference-level, not complete tolerance/GD&T/BOM production drawings. Single-part exports are also available from the modeling panel.
- **STEP is reference geometry, not native CAD history.** The app offers STEP, GLB, STL and 3MF. STEP is AP214 millimetres with the assembly hierarchy, positions and basic color styles, but its geometry is a tessellated polyhedral B-Rep. After import into SolidWorks or UG it can be viewed, measured, positioned and used as a boundary reference; it cannot be edited like native sketches, features or smooth CAD surfaces. The export dialog states this explicitly. Real feature-level editing requires rebuilding in the target CAD system or editing the original 3D2Everything project.
- **Workbench UI.** 3D viewport, model verification, properties, Sculta editor, assembly editor, plugin descriptors, project-file explorer, undo/redo history and appearance/viewport preferences. The IDE-style **新建项目** dialog offers searchable templates (空白项目 / 示例装配), a name, an editable save location with a native folder picker and a live create-path preview; the sample can open its `底盘总成` assembly after creation. The project tree supports right-click actions for creating parts/assemblies/folders, renaming and deleting parts, assemblies and unmanaged files/folders, revealing the containing folder in File Explorer, copying the full path and refreshing.
- **DeepSeek Harness bridge.** The separate [dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) adds 16 `d2e_*` tools and a compact **3D2Everything** control after DSH's mode selector. It is opt-in per conversation: the tools stay inert until you enable the plugin and bind a project. The binding is stored per DSH Session id, subagents inherit it, and every state or mutation call sends the bound `projectId`. A two-second heartbeat drives d2e's live **DSH 在线 / DSH 离线** indicator.
- **No embedded AI.** Earlier chat and provider screens are gone. Model selection, credentials and conversations stay entirely in DSH.

## Download and install

Install the latest **NSIS installer** from [GitHub Releases](https://github.com/jergonn/d2e/releases/latest):

- `3D2Everything_<version>_x64-setup.exe` installs per user and needs no administrator rights for the default location.
- `3D2Everything-windows-x64-portable.zip` is a portable folder with `d2e-desktop.exe`, the WebView2 loader, bundled Sculta resources and license files.

Requirements:

- Windows 10 or 11, x64.
- [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) (preinstalled on Windows 11 and current Windows 10).
- No Node.js, Rust or Sculta installation is needed for the packaged app.

The installer and executable are currently **unsigned**, so Windows SmartScreen may show a warning. Only x64 Windows is targeted.

## Connect DeepSeek Harness

The DSH bridge lives in its own repository: **[jergonn/dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin)**. It is a Host + Client plugin for DSH 0.4.x; no model configuration or API key is configured inside d2e.

1. Clone the plugin and install it into the active DSH profile with **Plugins → Add plugin**, selecting the local plugin directory. Its Host entry id is `d2e-dsh`.
2. Start 3D2Everything. It exposes an authenticated API on `127.0.0.1` and writes its address and per-launch token to `%APPDATA%\com.threed2everything.desktop\d2e-automation.json`.
3. In a DSH conversation, click the **3D2Everything** control after the mode selector, choose a project and click **启用并绑定**.
4. Ask DSH to model or assemble in natural language. DSH chooses the tool sequence; d2e validates and persists every change against the bound project.

Until a conversation is enabled, every `d2e_*` call returns `d2e_not_enabled`. Bindings are per DSH Session and are not inferred from a DSH Workspace folder. There is no active-project fallback and no model-facing tool for switching projects.

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/assets/d2e-new-project-dialog.png" alt="New project dialog with searchable templates"></td>
    <td width="50%"><img src="docs/assets/dsh-e2e-connected.png" alt="A part generated through DSH shown in the 3D2Everything workbench"></td>
  </tr>
  <tr>
    <td align="center">New project dialog with searchable templates</td>
    <td align="center">A DSH-generated part with real Sculta geometry</td>
  </tr>
</table>

## Build from source

### Prerequisites

- **Rust stable (MSVC toolchain)** with `rustup`, plus **Visual Studio Build Tools** and the **Desktop development with C++** workload (MSVC v143 and the Windows 10/11 SDK). These are the standard [Tauri v2 Windows prerequisites](https://v2.tauri.app/start/prerequisites/).
- **Node.js ≥ 22.12** and **pnpm 10**. This repository pins `pnpm@10.34.5` through `packageManager`.
- **WebView2 Runtime** for running the app.
- Network access on the first build for pnpm and Cargo packages and the NSIS tooling that the Tauri CLI downloads.

Sculta is bundled in `apps/desktop/src-tauri/resources/` with its license and notice, so a separate Sculta installation is not required.

### Develop

```powershell
pnpm install
pnpm desktop:dev
```

`pnpm dev` starts only the Vite dev server on <http://localhost:1420>. A normal browser has no Tauri runtime; use `pnpm desktop:dev` for the real app.

### Test

```powershell
pnpm build
cargo test --workspace
```

Build the frontend before `cargo test` on a fresh checkout: the desktop host's Tauri build script expects `apps/desktop/dist`.

### Build a release bundle

```powershell
pnpm desktop:build
```

Artifacts land under the root `target/` directory:

| Artifact | Location |
| --- | --- |
| Desktop executable | `target/release/d2e-desktop.exe` |
| NSIS installer | `target/release/bundle/nsis/3D2Everything_<version>_x64-setup.exe` |

For a manually built portable folder, copy `d2e-desktop.exe`, `WebView2Loader.dll` (when produced) and `target/release/resources/` beside each other. The release workflow does this automatically.

## Release automation

Releases are built by GitHub Actions on Windows; nothing needs to be uploaded by hand.

- **CI** — [.github/workflows/ci.yml](.github/workflows/ci.yml) runs the frontend build and `cargo test --workspace` on pushes to `main`, pull requests and manual dispatch.
- **Release** — [.github/workflows/release.yml](.github/workflows/release.yml) runs on any `v*` tag. It builds and tests, creates the NSIS installer and portable ZIP, then creates or updates the GitHub Release for that tag with both files attached.

To publish a version:

1. Update the version in `package.json`, `apps/desktop/package.json`, `Cargo.toml` and `apps/desktop/src-tauri/tauri.conf.json`.
2. Run the checks locally, commit the changes, and create the matching tag:

   ```powershell
   git tag v0.1.0
   git push origin v0.1.0
   ```

3. Open the repository's [Actions](https://github.com/jergonn/d2e/actions) page. **Release** builds the assets and attaches them to [Releases](https://github.com/jergonn/d2e/releases). The workflow verifies that the tag matches `tauri.conf.json` before building.

To rebuild an existing tag, run the **Release** workflow manually and enter that tag. The build is unsigned; code signing can be added to the workflow later.

## How it works

```mermaid
flowchart LR
    DSH["DeepSeek Harness<br/>conversation · model · credentials"]
    Plugin["dsh-d2e-plugin<br/>Host plugin + composer control"]
    App["3D2Everything desktop<br/>Tauri 2 · Rust · React"]
    Files[("Project folders<br/>JSON · GLB · STL / 3MF")]

    DSH -->|"16 d2e_* tools"| Plugin
    Plugin -->|"authenticated 127.0.0.1 API"| App
    App --> Files
```

- d2e starts a loopback-only automation server on an ephemeral `127.0.0.1` port. It writes the port and a per-launch bearer token to `%APPDATA%\com.threed2everything.desktop\d2e-automation.json`. `D2E_CONTROL_FILE` overrides the path; `D2E_AUTOMATION_PORT` may fix the port.
- The DSH plugin reads that discovery file on every call. A bound Session sends an explicit `projectId`; a conversation with no enabled binding is stopped by the Host plugin with `d2e_not_enabled` before any HTTP request.
- d2e serializes automation operations and holds the workspace lock from target selection through a write and its read-back, so a workbench project switch cannot redirect a mutation. Async geometry jobs pin their selected target and reject a commit after a UI switch.
- Every mutation goes through the same validated project operations as the manual workbench. The automation API offers no arbitrary shell, filesystem or external-network capability.
- Restarting either app needs no plugin reconfiguration. Start d2e first, then enable and bind a project in DSH.

The complete route list, payloads and error shapes are in [docs/dsh-integration.md](docs/dsh-integration.md).

## Project data

- **Projects root** — `<Documents>\3D2Everything` by default. You can enter any absolute folder in the **新建项目** dialog or pick one with **浏览…**; the choice is saved in `projects-root.json` under the app-data directory and reused on the next launch. `D2E_PROJECTS_ROOT` has the highest priority. Creating a project in a different folder switches the active projects root; files and projects at the previous location are left untouched (use **更改** next to the explorer's 根目录 to reopen your previous folder). Each direct child folder with a valid `project.json` is a project and the folder name is the project id. A project contains `project.json`, `parts/<part>/part.json`, `assemblies/<assembly>.assembly.json`, plus `geometry/`, `drawings/`, `exports/` and `history/`.
- **App state** — in `%APPDATA%\com.threed2everything.desktop`: `session.json` (active project id), `projects-root.json` (last selected projects root), `d2e-automation.json` (loopback port and per-launch token), per-root undo/redo state under `history/` and any legacy migration backups. The DSH bridge's own bindings live in DSH, not in d2e.
- **Removed AI data** — earlier versions stored provider settings and a key in `ai-settings.json`. The key file is deleted best-effort at startup; d2e has no model configuration, API key or chat history. DSH keeps its own credentials and conversations.
- **Workbench preferences** — WebView `localStorage` key `3d2everything.workbench.settings.v1`. Each project's last custom export folder is remembered under `3d2everything.export.destination.v1:<projectId>`.

The discovery file contains a per-launch bearer token and must not be shared. The API is local-only and not a remote-control service.

## Repository layout

```text
.github/workflows/            CI and tag-driven Release automation
apps/desktop/                 Tauri desktop host + React workbench
  src/                        React + TypeScript workbench
  src-tauri/src/              Tauri commands, state, Sculta bridge and automation.rs loopback API
crates/d2e-core/              domain types, solver, pure-file projects, history, geometry pipeline
crates/d2e-sculta/            Sculta adapter
crates/d2e-plugin-api/        compiled-in display plugin boundary
plugins/d2e-plugin-demo/      compiled-in demo descriptor
docs/                         architecture, contracts and DSH integration
fixtures/                     example Sculta fixtures
apps/desktop/src-tauri/resources/  bundled Sculta executable and notices
```

The executable DSH bridge is not part of this repository; it is maintained at [jergonn/dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin).

## Commands

| Command | Purpose |
| --- | --- |
| `pnpm install` | Install workspace dependencies |
| `pnpm desktop:dev` | Run the desktop app in development (Vite + Tauri) |
| `pnpm dev` | Vite dev server only, for browser UI iteration |
| `pnpm typecheck` | TypeScript check |
| `pnpm build` | Typecheck and build the frontend into `apps/desktop/dist` |
| `pnpm desktop:build` | Full release build: frontend, executable and NSIS installer |
| `cargo test --workspace` | Rust tests for core, plugins, host, automation API and Sculta adapter |
| `cargo check --workspace` | Fast Rust compile check |

## Known limitations

- Real geometry requires a saved `model.sculta` recipe and a successful Sculta run. Only one watertight solid is accepted. There is no parametric feature tree, BOM or native CAD feature history; exported drawings are four-view reference drawings.
- Only `faceCoincident`, `coaxial` and `pointCoincident` constraints exist. The DSH `d2e_add_assembly_constraint` tool exposes `faceCoincident` and `coaxial`. There are no revolute/slider joints or anchor editor.
- Only one projects root is active at a time: projects from different folders are not merged into one list. The tree can rename/delete parts, assemblies and unmanaged files/folders, but there is no in-app project-folder rename/delete/duplicate command, file watcher or revision history UI. External edits appear after refresh or reopen.
- The compiled-in plugin registry is display-only. Third-party d2e plugins are not dynamically loaded. The executable DSH extension is the separate `dsh-d2e-plugin` repository.
- The installer is unsigned and only x64 Windows is targeted.

## License and third-party notices

[![License: Apache 2.0](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](LICENSE)

3D2Everything's own source code is released under the [Apache License, Version 2.0](LICENSE), © 2026 jergonn. You may use, modify and redistribute it under the terms of that license.

Sculta is a separate bundled program licensed under GPL-3.0-or-later. The unmodified bundled executable and its notices are in [apps/desktop/src-tauri/resources](apps/desktop/src-tauri/resources). Its license and notice are not replaced by d2e's license.

## Documentation

- [Architecture](docs/architecture.md)
- [File project contract](docs/file-project-contract.md)
- [DSH integration](docs/dsh-integration.md)
- [Sculta integration](docs/sculta-integration.md)
- [DSH plugin repository](https://github.com/jergonn/dsh-d2e-plugin)
