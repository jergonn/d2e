// TypeScript mirrors of the IPC contract defined by the Rust host.
// Rust structs use `#[serde(rename_all = "camelCase")]`.

export type ContributionKind = "template";

export interface Contribution {
  id: string;
  kind: ContributionKind;
  name: string;
  description: string;
}

export interface PluginManifest {
  id: string;
  name: string;
  version: string;
  description: string;
}

export interface RegisteredPlugin {
  manifest: PluginManifest;
  contributions: Contribution[];
}

export type AnchorKind = "face" | "axis" | "point";

export interface Anchor {
  id: string;
  name: string;
  kind: AnchorKind;
  position: [number, number, number];
  direction: [number, number, number];
}

export interface Part {
  id: string;
  name: string;
  description: string;
  anchors: Anchor[];
}

/** Rigid transform: translation plus a normalized quaternion (x, y, z, w). */
export interface Transform {
  translation: [number, number, number];
  rotation: [number, number, number, number];
}

export interface AssemblyInstance {
  id: string;
  partId: string;
  name: string;
  transform: Transform;
  fixed: boolean;
}

export type ConstraintKind = "faceCoincident" | "coaxial" | "pointCoincident";

export interface AssemblyConstraint {
  id: string;
  kind: ConstraintKind;
  aInstanceId: string;
  aAnchorId: string;
  bInstanceId: string;
  bAnchorId: string;
  offset: number;
}

export interface Assembly {
  id: string;
  name: string;
  description: string;
  instances: AssemblyInstance[];
  constraints: AssemblyConstraint[];
}

export interface Project {
  id: string;
  name: string;
  parts: Part[];
  assemblies: Assembly[];
}

/** Built-in skeleton used when creating a new project. */
export type ProjectTemplate = "empty" | "sampleAssembly";

export interface AppInfo {
  name: string;
  version: string;
}

export type ProjectFileKind = "folder" | "part" | "assembly" | "file";

/**
 * One real on-disk entry of the active project folder, as scanned by Rust.
 * `path` is POSIX-style and relative to the project root; only part/assembly
 * nodes carry an `entityId` that resolves to an in-memory project entity.
 */
export interface ProjectFileNode {
  /** Basename on disk (e.g. `part.json`, `底盘总成.assembly.json`). */
  name: string;
  /** POSIX-style path relative to the project root. */
  path: string;
  kind: ProjectFileKind;
  /** Part/assembly id for `part`/`assembly` nodes; omitted otherwise. */
  entityId?: string;
  /** Populated for folders, `[]` for files. */
  children: ProjectFileNode[];
}

/**
 * One successful, single-part, watertight Sculta geometry owned by the active
 * project (see docs/sculta-app-contract.md). Rebuilt from disk by snapshots.
 */
export interface PartGeometryView {
  partId: string;
  /** GLB path relative to the project root, e.g. `geometry/<folder>/model.glb`. */
  glb: string;
  /** Preview PNG path relative to the project root, or null. */
  preview: string | null;
  /** Recipe path relative to the project root, e.g. `parts/<folder>/model.sculta`. */
  scriptPath: string;
  watertight: boolean;
  triangles: number;
  vertices: number;
  faces: number;
  /** Enclosed volume in mm³, or null when the host could not compute it. */
  volume: number | null;
  /** Bounding-box size in mm (X, Y, Z), or null. */
  size: [number, number, number] | null;
  scultaVersion: string;
  warnings: string[];
}

/** Returned by `bootstrap`, `create_project`, `switch_project` and every mutation. */
export interface AppSnapshot {
  app: AppInfo;
  projects: Project[];
  /** Folder name (inside `projectsRoot`) of the active project. */
  activeProjectId: string;
  plugins: RegisteredPlugin[];
  /** Absolute OS path of the projects root folder, for display. */
  projectsRoot: string;
  /** Real disk tree of the active project (children of the project folder). */
  files: ProjectFileNode[];
  /** Successful Sculta geometries of the active project (may be empty). */
  geometries: PartGeometryView[];
}

export type ExportFormat = "step" | "glb" | "stl" | "3mf" | "pdf" | "svg" | "dxf";

/**
 * Result of `export_part_geometry`. `path` is absolute; `relativePath` is
 * project-relative for the default `exports/` destination and just the file
 * name when the user chose another folder.
 */
export interface ExportResult {
  format: ExportFormat;
  path: string;
  relativePath: string;
  bytes: number;
}

/** One file stored inside a project delivery ZIP. */
export interface ProjectExportFile {
  /** Path inside the package folder, with POSIX separators. */
  path: string;
  /** `step`, `glb`, `stl`, `3mf`, or `md` for the generated README. */
  format: string;
  /** `assembly`, `part`, or `readme`. */
  kind: string;
  bytes: number;
}

/** Result of `export_project_bundle`: one ZIP under `exports/` or a chosen folder. */
export interface ProjectExportResult {
  /** Absolute path of the generated ZIP. */
  path: string;
  /** Project-relative path such as `exports/旋风冲锋_交付包_STEP-GLB.zip`. */
  relativePath: string;
  bytes: number;
  /** Top-level folder inside the ZIP. */
  packageFolder: string;
  formats: string[];
  files: ProjectExportFile[];
}

/** Rejection value of every Tauri command (Rust `ApiError`). */
export interface ApiError {
  code: string;
  message: string;
}

/** Live heartbeat of the external DSH plugin, returned by `get_dsh_status`. */
export interface DshStatus {
  connected: boolean;
  /** Milliseconds since the plugin was last seen, or null when never seen. */
  lastSeenAgoMs: number | null;
}
