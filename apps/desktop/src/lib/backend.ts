import { invoke, isTauri } from "@tauri-apps/api/core";
import type {
  AppSnapshot,
  ConstraintKind,
  DshStatus,
  ExportFormat,
  ExportResult,
  ProjectExportResult,
  ProjectTemplate,
} from "./types";

// All communication with the Rust host goes through these typed wrappers.
// Components never call `invoke` directly and never mutate domain data.

/**
 * Read the snapshot already loaded at startup without rescanning disk.
 */
export function bootstrap(): Promise<AppSnapshot> {
  if (!isTauri()) {
    return Promise.reject(
      new Error(
        "未检测到 Tauri 桌面运行时。请使用 pnpm desktop:dev 打开桌面窗口；浏览器预览无法读取 Rust 状态。",
      ),
    );
  }
  return invoke<AppSnapshot>("bootstrap");
}

/**
 * Show the main window after the first startup frame has painted. The Tauri
 * window is created hidden so WebView2's blank white surface is never shown.
 */
export function revealMainWindow(): Promise<void> {
  if (!isTauri()) {
    return Promise.resolve();
  }
  return invoke<void>("reveal_main_window");
}

/** Rescan the projects root from disk and return the full UI snapshot. */
export function refreshWorkspace(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("refresh_workspace");
}

/** Restore the previous persisted workspace state and return the new snapshot. */
export function undoWorkspace(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("undo");
}

/** Re-apply the state undone by `undoWorkspace` and return the new snapshot. */
export function redoWorkspace(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("redo");
}

/** Ask the Rust core to create a persisted project. Returns the new snapshot. */
export function createProject(name: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("create_project", { name });
}

/**
 * Create a project from a built-in template. `empty` keeps the original
 * empty-skeleton behavior; `sampleAssembly` seeds the built-in 遥控车底盘
 * example (five parts, one assembly, one constraint). Returns the new snapshot.
 * When `projectsRoot` differs from the active root, the backend creates the
 * project there and switches the active projects root to that location.
 */
export function createProjectFromTemplate(
  name: string,
  template: ProjectTemplate,
  projectsRoot?: string,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("create_project_from_template", {
    name,
    template,
    projectsRoot: projectsRoot ?? null,
  });
}

/**
 * Open the native folder picker for a projects root. Resolves to null when
 * the user cancels.
 */
export function pickProjectsRoot(initialDir?: string): Promise<string | null> {
  return invoke<string | null>("pick_projects_root", {
    initialDir: initialDir ?? null,
  });
}

/**
 * Switch to an existing projects root that already contains at least one
 * valid project. Creating a project in a new folder uses
 * `createProjectFromTemplate` with a `projectsRoot` instead.
 */
export function setProjectsRoot(projectsRoot: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("set_projects_root", { projectsRoot });
}

/** Ask the Rust core to switch the active project. Returns the new snapshot. */
export function switchProject(projectId: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("switch_project", { projectId });
}

/** Ask the Rust core to create an (initially empty) part in the active project. */
export function createPart(name: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("create_part", { name });
}

/** Ask the Rust core to create an assembly in the active project. */
export function createAssembly(name: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("create_assembly", { name });
}

// ------------------------------------------------------- manual assembly loop
// Every command returns the complete snapshot produced by the Rust solver.
// Callers replace their snapshot with the resolved value (no optimistic edits)
// and turn rejections into UI text with `describeBackendError`.

/** Add an instance of a project part to an assembly. The first instance is fixed by Rust. */
export function addAssemblyInstance(assemblyId: string, partId: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("add_assembly_instance", { assemblyId, partId });
}

/** Remove an instance (and, in Rust, every constraint that references it). */
export function removeAssemblyInstance(
  assemblyId: string,
  instanceId: string,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("remove_assembly_instance", { assemblyId, instanceId });
}

/** Set an instance's rigid transform: translation + quaternion (x, y, z, w). */
export function setInstanceTransform(
  assemblyId: string,
  instanceId: string,
  translation: [number, number, number],
  rotation: [number, number, number, number],
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("set_instance_transform", {
    assemblyId,
    instanceId,
    translation,
    rotation,
  });
}

/** Mark an instance as a solver root (fixed) or as a solvable child. */
export function setInstanceFixed(
  assemblyId: string,
  instanceId: string,
  fixed: boolean,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("set_instance_fixed", { assemblyId, instanceId, fixed });
}

export interface AddAssemblyConstraintInput {
  assemblyId: string;
  kind: ConstraintKind;
  aInstanceId: string;
  aAnchorId: string;
  bInstanceId: string;
  bAnchorId: string;
  offset: number;
}

/** Add an anchor-based constraint; Rust solves before committing it. */
export function addAssemblyConstraint(input: AddAssemblyConstraintInput): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("add_assembly_constraint", {
    assemblyId: input.assemblyId,
    kind: input.kind,
    aInstanceId: input.aInstanceId,
    aAnchorId: input.aAnchorId,
    bInstanceId: input.bInstanceId,
    bAnchorId: input.bAnchorId,
    offset: input.offset,
  });
}

/** Remove a constraint. Rust leaves the current transforms where they are. */
export function removeAssemblyConstraint(
  assemblyId: string,
  constraintId: string,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("remove_assembly_constraint", { assemblyId, constraintId });
}

// ------------------------------------------------------------------ Sculta
// Geometry pipeline (docs/sculta-app-contract.md). The recipe is saved by
// `generate_part_geometry` before evaluation; `export_part_geometry` always
// exports the saved recipe, never the caller's unsaved editor text.

/** Read `model.sculta` for a part. Resolves to "" when the part has no recipe yet. */
export function loadPartScript(partId: string): Promise<string> {
  return invoke<string>("load_part_script", { partId });
}

/**
 * Run Sculta on `script` for a part. On success Rust writes the recipe, GLB,
 * preview and metadata atomically and returns a fresh snapshot to install.
 */
export function generatePartGeometry(partId: string, script: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("generate_part_geometry", { partId, script });
}

/**
 * Raw GLB bytes (JSON number array) of the part's current geometry view.
 * Convert to a `Uint8Array` / `ArrayBuffer` before handing them to GLTFLoader.
 */
export function readPartGlb(partId: string): Promise<number[]> {
  return invoke<number[]>("read_part_glb", { partId });
}

const EXPORT_FORMATS: readonly ExportFormat[] = [
  "step",
  "glb",
  "stl",
  "3mf",
  "pdf",
  "svg",
  "dxf",
];

/** Export the part's saved recipe to the project `exports/` folder or a chosen destination. */
export function exportPartGeometry(
  partId: string,
  format: ExportFormat,
  destination?: string | null,
): Promise<ExportResult> {
  if (!EXPORT_FORMATS.includes(format)) {
    return Promise.reject(new Error(`不支持的导出格式：${String(format)}`));
  }
  return invoke<ExportResult>("export_part_geometry", {
    partId,
    format,
    destination: destination ?? null,
  });
}

/**
 * Export the active project as a single delivery ZIP. STEP and GLB include
 * placed assembly files in addition to the per-part files; STL and 3MF are
 * exported per part.
 */
export function exportProjectBundle(
  formats: ExportFormat[],
  destination?: string | null,
): Promise<ProjectExportResult> {
  const unique = EXPORT_FORMATS.filter((format) => formats.includes(format));
  if (unique.length === 0) {
    return Promise.reject(new Error("请至少选择一种导出格式。"));
  }
  return invoke<ProjectExportResult>("export_project_bundle", {
    formats: unique,
    destination: destination ?? null,
  });
}

/**
 * Open the native folder picker for an export destination. The initial folder
 * is the project's `exports/` directory unless a previous destination is
 * provided.
 */
export function pickExportFolder(
  projectId: string,
  initialDir?: string | null,
): Promise<string | null> {
  return invoke<string | null>("pick_export_folder", {
    projectId,
    initialDir: initialDir ?? null,
  });
}

// ------------------------------------------------------------ project tree

/** Create an empty folder under a project directory. Returns a new snapshot. */
export function createProjectFolder(
  parentPath: string,
  name: string,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("create_project_folder", { parentPath, name });
}

/** Rename an unmanaged file or folder. Returns a new snapshot. */
export function renameProjectEntry(
  path: string,
  newName: string,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("rename_project_entry", { path, newName });
}

/** Delete an unmanaged file or folder. Returns a new snapshot. */
export function deleteProjectEntry(path: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("delete_project_entry", { path });
}

/** Rename a part, its folder and its geometry folder. Returns a new snapshot. */
export function renamePart(partId: string, name: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("rename_part", { partId, name });
}

/** Delete an unreferenced part and its geometry. Returns a new snapshot. */
export function deletePart(partId: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("delete_part", { partId });
}

/** Rename an assembly and its file. Returns a new snapshot. */
export function renameAssembly(
  assemblyId: string,
  name: string,
): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("rename_assembly", { assemblyId, name });
}

/** Delete an assembly and its file. Returns a new snapshot. */
export function deleteAssembly(assemblyId: string): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("delete_assembly", { assemblyId });
}

/** Open the containing folder of a project entry in the OS file manager. */
export function revealProjectEntry(path: string): Promise<void> {
  return invoke<void>("reveal_project_entry", { path });
}

// ------------------------------------------------------------------ DSH bridge
// The desktop app only reports whether the external DSH plugin is reachable.
// Models, API keys and conversations live in DSH, never in this frontend.

/**
 * Read the live plugin heartbeat. Callers treat a rejection as "not
 * connected"; the status indicator never surfaces the error text.
 */
export function getDshStatus(): Promise<DshStatus> {
  return invoke<DshStatus>("get_dsh_status");
}

/**
 * Turn whatever a rejected command threw into a user-facing message.
 * Domain errors arrive as `{ code, message }`; transport errors may be strings
 * or `Error` objects.
 */
export function describeBackendError(error: unknown): string {
  if (typeof error === "string" && error.trim() !== "") {
    return error;
  }
  if (typeof error === "object" && error !== null && "message" in error) {
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string" && message.trim() !== "") {
      return message;
    }
  }
  return "操作失败：桌面后端返回了无法识别的响应。";
}
