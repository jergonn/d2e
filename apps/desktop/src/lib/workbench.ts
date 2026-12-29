import type {
  AppSnapshot,
  Assembly,
  ExportFormat,
  ExportResult,
  ProjectFileNode,
} from "./types";

// UI-only types shared by the workbench shell components.

export type AssetKind = "part" | "assembly";
export type CreateKind = "project" | AssetKind;

/** Explorer state key for the project root row (relative file paths are never empty). */
export const TREE_ROOT_KEY = "\u0000project-root";

/** Every folder path in a snapshot's file tree, used to validate expansion state. */
export function collectFolderPaths(nodes: ProjectFileNode[]): Set<string> {
  const result = new Set<string>();
  const walk = (list: ProjectFileNode[]) => {
    for (const node of list) {
      if (node.kind !== "folder") {
        continue;
      }
      result.add(node.path);
      walk(node.children ?? []);
    }
  };
  walk(Array.isArray(nodes) ? nodes : []);
  return result;
}

/**
 * Relative ancestor folders of a file path, outermost first:
 * `parts/底盘/part.json` → `["parts", "parts/底盘"]`.
 */
export function ancestorFolderPaths(path: string): string[] {
  const segments = path.split("/").filter((segment) => segment.length > 0);
  const result: string[] = [];
  for (let index = 1; index < segments.length; index += 1) {
    result.push(segments.slice(0, index).join("/"));
  }
  return result;
}

/**
 * Folders opened by default for a freshly shown project: the top level plus
 * one level of children, so `parts/<name>/part.json` and the standard
 * generated folders read like the disk layout in the contract. Deeper or
 * later-added folders start collapsed and stay under user control.
 */
export function defaultExpandedPaths(nodes: ProjectFileNode[]): Set<string> {
  const result = new Set<string>();
  const walk = (list: ProjectFileNode[], depth: number) => {
    for (const node of list) {
      if (node.kind !== "folder") {
        continue;
      }
      if (depth <= 2) {
        result.add(node.path);
      }
      walk(node.children ?? [], depth + 1);
    }
  };
  walk(Array.isArray(nodes) ? nodes : [], 1);
  return result;
}

/**
 * Find the relative path of the on-disk file that backs an editor tab. Returns
 * null when the entity no longer exists in the refreshed tree.
 */
export function findEntityPath(
  nodes: ProjectFileNode[],
  kind: AssetKind,
  entityId: string,
): string | null {
  for (const node of nodes) {
    if (node.kind === kind && node.entityId === entityId) {
      return node.path;
    }
    const nested = findEntityPath(node.children ?? [], kind, entityId);
    if (nested !== null) {
      return nested;
    }
  }
  return null;
}

/** True when a snapshot still contains the part/assembly referenced by a tab. */
export function snapshotHasEntity(
  snapshot: AppSnapshot,
  projectId: string,
  kind: AssetKind,
  entityId: string,
): boolean {
  const project = snapshot.projects.find((entry) => entry.id === projectId);
  if (!project) {
    return false;
  }
  return kind === "part"
    ? project.parts.some((part) => part.id === entityId)
    : project.assemblies.some((assembly) => assembly.id === entityId);
}
export type RightTool = "properties" | "assembly" | "model" | "plugins";

/**
 * Sculta actions owned by App and threaded into the modeling panel:
 * - `loadScript` reads `model.sculta` (or "" when none exists).
 * - `generate` runs Sculta and replaces the App snapshot with the returned one.
 * - `exportGeometry` exports the *saved* recipe as STL/3MF.
 * Rejections carry a user-facing message (see `describeBackendError`).
 */
export interface ScultaHandlers {
  loadScript: (partId: string) => Promise<string>;
  generate: (partId: string, script: string) => Promise<AppSnapshot>;
  exportGeometry: (
    partId: string,
    format: ExportFormat,
    destination?: string | null,
  ) => Promise<ExportResult>;
}

/**
 * Runs one assembly command and replaces the app snapshot with the returned
 * one. Resolves to `null` on success, or to a user-facing error message.
 * Commands are serialized by the app shell and never applied optimistically.
 */
export type RunAssemblyMutation = (task: () => Promise<AppSnapshot>) => Promise<string | null>;

/** Applies a gizmo drag through `set_instance_transform` (same contract as the panel). */
export type CommitInstanceTransform = (
  assemblyId: string,
  instanceId: string,
  translation: [number, number, number],
  rotation: [number, number, number, number],
) => Promise<string | null>;
export type SettingsCategoryId =
  | "appearance"
  | "editor"
  | "viewport"
  | "plugins"
  | "about";
export type ViewSettingKey = "showGrid" | "showAxes" | "autoRotate";

/** One open editor tab. `id` is the stable key, `projectId` the owner. */
export interface EditorTab {
  id: string;
  kind: AssetKind;
  itemId: string;
  projectId: string;
}

/** View model of an open tab, resolved against the latest Rust snapshot. */
export interface OpenTabView {
  id: string;
  kind: AssetKind;
  name: string;
  exists: boolean;
}

/** A request from the menu bar / toolbar to open an inline create field. */
export interface CreateRequest {
  kind: AssetKind;
  seq: number;
}

/** Real fields of the file currently shown in the editor. */
export interface SelectedItemInfo {
  kind: AssetKind;
  id: string;
  name: string;
  description: string;
  assembly: Assembly | null;
}

export const SHORTCUTS: Array<{ keys: string[]; description: string }> = [
  { keys: ["Ctrl", ","], description: "打开设置" },
  { keys: ["Esc"], description: "关闭对话框，或取消正在输入的新建项" },
  { keys: ["Enter"], description: "确认新建项目、零件或装配体" },
  { keys: ["Delete"], description: "关闭当前聚焦的编辑器标签页" },
];
