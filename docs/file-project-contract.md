# Pure-file project storage contract

The single app-data `workspace.json` is replaced by real project folders. A
project is self-contained and can be copied, backed up or put under Git. There
is no database and no central project registry.

## Root and identity

- Default projects root: the OS Documents directory joined with
  `3D2Everything` (`D2E_PROJECTS_ROOT` overrides it). The actual root path is
  exposed to the UI as `AppSnapshot.projectsRoot`.
- Each direct child directory containing a valid `project.json` is a project.
- **Project id = its folder name.** Copying a project into a folder with a new
  name therefore creates a new project id without rewriting team-internal ids.
  The display name comes from `project.json.name`. Project folders are scanned
  in deterministic case-insensitive name order.
- App-level state that is not project data stays in the app-data directory:
  `session.json` (`{ version:1, activeProjectId }`), `d2e-automation.json`
  (loopback API port and per-launch token), and legacy migration backups.
  Workbench preferences live in WebView localStorage. Missing/stale session id
  falls back to the first project; an empty root seeds the standard project.
  The old `ai-settings.json` provider-key file is no longer used.

## On-disk layout

```text
<projectsRoot>/
└─ 遥控车底盘/                     # folder name = project id
   ├─ project.json                 # { formatVersion:1, name, nextId }
   ├─ parts/
   │  ├─ 底盘/
   │  │  └─ part.json              # { formatVersion:1, id, name, description, anchors }
   │  └─ 电池托盘/
   │     └─ part.json
   ├─ assemblies/
   │  └─ 底盘总成.assembly.json     # { formatVersion:1, id, name, description, instances, constraints }
   ├─ geometry/                    # generated geometry artifacts and metadata
   ├─ drawings/
   ├─ exports/
   └─ history/
```

- `nextId` is per project. Ids need only be unique inside one project. New
  parts/assemblies allocate ids from it and update `project.json`.
- Part folder names and assembly filenames are derived from the display name
  with a Windows-safe sanitizer; collisions get a deterministic `-2`, `-3`
  suffix. The display name is always the one inside the file. On load, the
  actual on-disk folder/file path is authoritative, so manually renamed part
  folders continue to work.
- `project.json` is the only project metadata file. Part and assembly files do
  not store a project id. The seed project uses the folder name `遥控车底盘`.
- `geometry/`, `drawings/`, `exports/` and `history/` are real directories.
  Unknown files/directories inside a project are preserved and shown in the
  tree; core only rewrites the files it owns.
- A part's Sculta recipe lives at `parts/<part>/model.sculta`; generated GLBs
  and metadata live under `geometry/<part>/`, and STL/3MF exports under
  `exports/`.

## Migration from the old workspace

- Legacy file: `<app_data_dir>/workspace.json` (format v1 or v2). If the new
  projects root has no projects and that legacy file exists, read it with the
  existing v1/v2 parsing rules, create one folder per project (sanitized
  project name; collision suffix if needed), write its `project.json` and all
  parts/assemblies as individual files, write `session.json` with the old
  active project's new folder id, then rename the legacy file to
  `workspace.json.migrated.bak` (never overwrite an earlier backup; use
  `.migrated.1.bak`, …). Existing data must be preserved; a failed migration
  must not destroy the legacy file.
- If the root already contains at least one valid project, do not import the
  legacy file again. Leave it untouched.
- If the root is empty and there is no valid legacy file, create the seed
  project folder. Corrupt individual project/part/assembly files are skipped
  with a stderr warning and never overwritten; they should not crash startup.

## Snapshot contract

Existing fields remain `app`, `projects`, `activeProjectId`, `plugins`.
AppSnapshot also includes:

```ts
interface AppSnapshot {
  // ...existing fields
  projectsRoot: string;          // absolute OS path for display
  files: ProjectFileNode[];      // active project's real disk tree (children of project root)
  geometries: PartGeometryView[]; // successful watertight geometries of the active project
}

interface ProjectFileNode {
  name: string;                  // basename on disk
  path: string;                  // POSIX-style path relative to the project root
  kind: "folder" | "part" | "assembly" | "file";
  entityId?: string;             // part/assembly id for kind part/assembly; omitted otherwise
  children: ProjectFileNode[];   // [] for files; populated for folders
}
```

- `files` is built by scanning the active project folder, not invented from
  the in-memory arrays. `kind` is `part` for `parts/<folder>/part.json`
  (resolved by the scan), `assembly` for `assemblies/<name>.assembly.json`,
  `folder` for directories, and `file` for everything else (including
  `project.json` and any unknown files). Node order is deterministic: folders
  first, then files, each case-insensitive by name then raw name. Each node
  includes `children: []` when not a folder.
- `Project.id` / `activeProjectId` are folder names. `create_project_from_template`
  (`empty` or `sampleAssembly`) creates a new folder, makes it active and
  returns a snapshot; the New Project dialog calls it. `create_project` remains
  the empty-project command. `create_part` creates `parts/<safe name>/part.json`;
  `create_assembly` creates `assemblies/<safe name>.assembly.json`; assembly
  commands update the one affected assembly file and, if needed, `project.json`.
- Startup loads the workspace once; `bootstrap` returns that cached snapshot
  without rescanning. `refresh_workspace` rescans the projects root from disk
  and returns a fresh snapshot; the Explorer refresh control and the
  `d2e:workspace-changed` listener use it. Switching projects changes the
  active selection without rescanning. Tabs are UI state; on refresh, tabs
  whose entities no longer exist are closed with a notice.

## UI expectations

- The left explorer renders the actual disk tree from `snapshot.files` inside
  the active project root. For example:

  ```text
  ▾ 遥控车底盘
    ▾ parts
      ▾ 底盘
          part.json        ← opens the 底盘 part tab
      ▾ 电池托盘
          part.json
    ▾ assemblies
        底盘总成.assembly.json ← opens the 底盘总成 assembly tab
    ▾ geometry
    ▾ drawings
    ▾ exports
    ▾ history
      project.json
  ```

- Folder chevrons expand/collapse by `path`; clicking a `part` or `assembly`
  node opens/activates its existing editor tab. Other files are shown
  truthfully and are not clickable if they have no editor yet.
- Show the actual `projectsRoot` path near the explorer header (with tooltip)
  and a refresh affordance that calls `refresh_workspace`. Project creation
  uses `NewProjectDialog` (searchable templates, name, read-only projects root,
  optional open-sample) and `create_project_from_template`; part and assembly
  creation keep their existing inline controls. After every command use the
  returned snapshot so the tree is rebuilt from disk.
- The Explorer tree comes from `files`; the frontend does not invent on-disk
  files.
- Tabs, properties, the assembly panel and settings continue to use the
  returned snapshots.

## Out of scope

- Native folder picker / arbitrary projects root selection. The root is the
  documented default Documents folder; copying project folders there is the
  portability path for now.
- File watchers, rename/delete/duplicate commands, undo/redo, and automatic
  live reload when an external editor changes a file (manual refresh via
  `refresh_workspace` is available).
