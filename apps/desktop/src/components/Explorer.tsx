import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import type { AppSnapshot, Project, ProjectFileNode } from "../lib/types";
import {
  TREE_ROOT_KEY,
  ancestorFolderPaths,
  collectFolderPaths,
  defaultExpandedPaths,
  findEntityPath,
  type AssetKind,
  type CreateRequest,
  type EditorTab,
} from "../lib/workbench";
import {
  AlertIcon,
  AssemblyIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CloseIcon,
  CubeIcon,
  DrawingIcon,
  FileIcon,
  FolderIcon,
  FolderPlusIcon,
  PackageIcon,
  RefreshIcon,
  TrashIcon,
} from "./icons";

interface ExplorerProps {
  snapshot: AppSnapshot;
  busy: boolean;
  changingRoot: boolean;
  refreshing: boolean;
  switchingTo: string | null;
  creatingAsset: AssetKind | null;
  switchError: string | null;
  assetError: string | null;
  refreshError: string | null;
  refreshNotice: string | null;
  createRequest: CreateRequest | null;
  activeTab: EditorTab | null;
  onConsumeCreateRequest: () => void;
  onOpenAsset: (kind: AssetKind, itemId: string) => void;
  onRefresh: () => Promise<boolean>;
  onChangeProjectsRoot: () => Promise<boolean>;
  onOpenNewProject: () => void;
  onSwitchProject: (projectId: string) => Promise<boolean>;
  onCreateAsset: (kind: AssetKind, name: string) => Promise<boolean>;
  onCreateFolder: (parentPath: string, name: string) => Promise<string | null>;
  onRenameEntry: (path: string, newName: string) => Promise<string | null>;
  onDeleteEntry: (path: string) => Promise<string | null>;
  onRenamePart: (partId: string, name: string) => Promise<string | null>;
  onDeletePart: (partId: string) => Promise<string | null>;
  onRenameAssembly: (assemblyId: string, name: string) => Promise<string | null>;
  onDeleteAssembly: (assemblyId: string) => Promise<string | null>;
  onRevealEntry: (path: string) => Promise<void>;
  onNotify: (message: string) => void;
  onDismissAssetError: () => void;
  onDismissRefreshError: () => void;
}

const ROOT_GROUP_ID = "tree-group-root";

interface TreeEntity {
  kind: AssetKind;
  id: string;
  path: string;
  name: string;
}

type TreeMenuState =
  | { x: number; y: number; type: "root" | "blank" }
  | { x: number; y: number; type: "node"; node: ProjectFileNode };

type TreeMenuTarget = { type: "root" | "blank" } | { type: "node"; node: ProjectFileNode };

type TreePromptState =
  | {
      kind: "new-folder";
      title: string;
      initial: string;
      placeholder: string;
      confirmLabel: string;
      parentPath: string;
    }
  | {
      kind: "rename-entry";
      title: string;
      initial: string;
      placeholder: string;
      confirmLabel: string;
      path: string;
    }
  | {
      kind: "rename-part";
      title: string;
      initial: string;
      placeholder: string;
      confirmLabel: string;
      partId: string;
    }
  | {
      kind: "rename-assembly";
      title: string;
      initial: string;
      placeholder: string;
      confirmLabel: string;
      assemblyId: string;
    };

type TreeDeleteTarget =
  | { kind: "entry"; path: string; label: string; isFolder: boolean }
  | { kind: "part"; partId: string; label: string }
  | { kind: "assembly"; assemblyId: string; label: string };

function childrenOf(node: ProjectFileNode): ProjectFileNode[] {
  return Array.isArray(node.children) ? node.children : [];
}

function assetKindOf(node: ProjectFileNode): AssetKind | null {
  return node.kind === "part" || node.kind === "assembly" ? node.kind : null;
}

function isInteractiveNode(node: ProjectFileNode): boolean {
  return (
    node.kind === "folder" ||
    (assetKindOf(node) !== null &&
      typeof node.entityId === "string" &&
      node.entityId.length > 0)
  );
}

function joinProjectFsPath(projectsRoot: string, projectId: string, relPath: string): string {
  const root = projectsRoot.replace(/[\\/]+$/, "");
  if (root === "") {
    return relPath;
  }
  const separator = root.includes("\\") || /^[A-Za-z]:/.test(root) ? "\\" : "/";
  const base = `${root}${separator}${projectId}`;
  return relPath === "" ? base : `${base}${separator}${relPath.split("/").join(separator)}`;
}

function collectManagedPartFolders(files: ProjectFileNode[]): Set<string> {
  const partsFolder = files.find((node) => node.kind === "folder" && node.path === "parts");
  const folders = new Set<string>();
  for (const child of partsFolder?.children ?? []) {
    if (
      child.kind === "folder" &&
      child.children.some(
        (grandchild) =>
          grandchild.name === "part.json" &&
          grandchild.kind === "part" &&
          typeof grandchild.entityId === "string" &&
          grandchild.entityId.length > 0,
      )
    ) {
      folders.add(child.path);
    }
  }
  return folders;
}

function isProtectedTreePath(path: string, managedPartFolders: Set<string>): boolean {
  const segments = path.split("/");
  if (segments[0] === "project.json" && segments.length === 1) {
    return true;
  }
  if (segments[0] === "geometry") {
    return true;
  }
  if (segments[0] === "parts") {
    if (segments.length === 1) {
      return true;
    }
    if (managedPartFolders.has(`${segments[0]}/${segments[1]}`)) {
      return true;
    }
  }
  if (segments[0] === "assemblies") {
    if (segments.length === 1) {
      return true;
    }
    if (segments.length >= 2 && segments[1].endsWith(".assembly.json")) {
      return true;
    }
  }
  if (
    (segments[0] === "drawings" || segments[0] === "exports" || segments[0] === "history") &&
    segments.length === 1
  ) {
    return true;
  }
  return false;
}

function canCreateFolderAt(path: string): boolean {
  if (path === "") {
    return true;
  }
  const first = path.split("/")[0];
  return first !== "parts" && first !== "assemblies" && first !== "geometry";
}

function entityForNode(node: ProjectFileNode, project: Project | null): TreeEntity | null {
  if (node.kind === "part" && node.entityId) {
    return {
      kind: "part",
      id: node.entityId,
      path: node.path,
      name: project?.parts.find((part) => part.id === node.entityId)?.name ?? node.name,
    };
  }
  if (node.kind === "assembly" && node.entityId) {
    return {
      kind: "assembly",
      id: node.entityId,
      path: node.path,
      name:
        project?.assemblies.find((assembly) => assembly.id === node.entityId)?.name ?? node.name,
    };
  }
  if (node.kind === "folder") {
    const partNode = node.children.find(
      (child) =>
        child.name === "part.json" &&
        child.kind === "part" &&
        typeof child.entityId === "string" &&
        child.entityId.length > 0,
    );
    if (partNode?.entityId) {
      return {
        kind: "part",
        id: partNode.entityId,
        path: node.path,
        name:
          project?.parts.find((part) => part.id === partNode.entityId)?.name ?? node.name,
      };
    }
  }
  return null;
}

/** Icon chosen from the node kind, then its directory/extension. */
function FileNodeIcon({ node }: { node: ProjectFileNode }) {
  if (node.kind === "part") {
    return <CubeIcon className="tree-file-icon tree-file-icon--part" aria-hidden="true" />;
  }
  if (node.kind === "assembly") {
    return <AssemblyIcon className="tree-file-icon tree-file-icon--assembly" aria-hidden="true" />;
  }
  const name = node.name.toLowerCase();
  const topFolder = (node.path.split("/")[0] ?? "").toLowerCase();
  if (topFolder === "drawings" || /\.(svg|dxf|dwg|png|jpe?g|webp|pdf)$/.test(name)) {
    return <DrawingIcon className="tree-file-icon" aria-hidden="true" />;
  }
  if (topFolder === "geometry" || /\.(stl|step|stp|obj|glb|gltf|iges|igs)$/.test(name)) {
    return <CubeIcon className="tree-file-icon" aria-hidden="true" />;
  }
  if (topFolder === "exports" || /\.(zip|7z|rar|tar|gz)$/.test(name)) {
    return <PackageIcon className="tree-file-icon" aria-hidden="true" />;
  }
  return <FileIcon className="tree-file-icon tree-file-icon--plain" aria-hidden="true" />;
}

/**
 * Project explorer: project switcher, inline creation forms and the active
 * project's real disk tree (`snapshot.files`). Folders expand/collapse by
 * relative path; nodes of kind `part`/`assembly` open their existing editor
 * tab via `entityId`. Everything else is displayed as-is and is not clickable.
 */
export default function Explorer({
  snapshot,
  busy,
  changingRoot,
  refreshing,
  switchingTo,
  creatingAsset,
  switchError,
  assetError,
  refreshError,
  refreshNotice,
  createRequest,
  activeTab,
  onConsumeCreateRequest,
  onOpenAsset,
  onRefresh,
  onChangeProjectsRoot,
  onOpenNewProject,
  onSwitchProject,
  onCreateAsset,
  onCreateFolder,
  onRenameEntry,
  onDeleteEntry,
  onRenamePart,
  onDeletePart,
  onRenameAssembly,
  onDeleteAssembly,
  onRevealEntry,
  onNotify,
  onDismissAssetError,
  onDismissRefreshError,
}: ExplorerProps) {
  const files = snapshot.files ?? [];
  const folderPaths = collectFolderPaths(files);
  const managedPartFolders = collectManagedPartFolders(files);
  const [creating, setCreating] = useState<AssetKind | null>(null);
  const [draft, setDraft] = useState("");
  const [localError, setLocalError] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<TreeMenuState | null>(null);
  const [treePrompt, setTreePrompt] = useState<TreePromptState | null>(null);
  const [promptValue, setPromptValue] = useState("");
  const [promptError, setPromptError] = useState<string | null>(null);
  const [promptBusy, setPromptBusy] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<TreeDeleteTarget | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set<string>([TREE_ROOT_KEY, ...defaultExpandedPaths(files)]),
  );
  const inputRef = useRef<HTMLInputElement>(null);
  const promptInputRef = useRef<HTMLInputElement>(null);
  const contextMenuRef = useRef<HTMLDivElement>(null);
  const previousProjectIdRef = useRef(snapshot.activeProjectId);
  const lastAutoExpandedRef = useRef<string | null>(null);

  const activeProject =
    snapshot.projects.find((project) => project.id === snapshot.activeProjectId) ?? null;
  const canUseProject = activeProject !== null;
  const projectsRoot =
    typeof snapshot.projectsRoot === "string" && snapshot.projectsRoot.trim() !== ""
      ? snapshot.projectsRoot
      : "";
  const rootDisplayPath = projectsRoot || "（未提供根目录）";
  const activeNodePath =
    activeTab !== null &&
    activeProject !== null &&
    activeTab.projectId === activeProject.id
      ? findEntityPath(files, activeTab.kind, activeTab.itemId)
      : null;

  const openCreator = (kind: AssetKind) => {
    if (!canUseProject) {
      return;
    }
    setCreating(kind);
    setDraft("");
    setLocalError(null);
    onDismissAssetError();
    setExpanded((previous) => {
      const next = new Set(previous);
      next.add(TREE_ROOT_KEY);
      const folderKey = kind === "part" ? "parts" : "assemblies";
      if (folderPaths.has(folderKey)) {
        next.add(folderKey);
      }
      return next.size === previous.size ? previous : next;
    });
    // If the field was already open, the effect below does not re-run.
    window.requestAnimationFrame(() => inputRef.current?.focus());
  };

  const cancelCreate = () => {
    if (creating !== null) {
      onDismissAssetError();
    }
    setCreating(null);
    setDraft("");
    setLocalError(null);
  };

  // Drop expansion entries whose folders disappeared from the refreshed tree.
  useEffect(() => {
    const present = collectFolderPaths(files);
    setExpanded((previous) => {
      let changed = false;
      const next = new Set<string>();
      for (const key of previous) {
        if (key === TREE_ROOT_KEY || present.has(key)) {
          next.add(key);
        } else {
          changed = true;
        }
      }
      return changed ? next : previous;
    });
  }, [files]);

  // Switching projects resets expansion to the new project's defaults.
  useEffect(() => {
    if (previousProjectIdRef.current === snapshot.activeProjectId) {
      return;
    }
    previousProjectIdRef.current = snapshot.activeProjectId;
    lastAutoExpandedRef.current = null;
    if (creating !== null) {
      setCreating(null);
      setDraft("");
      setLocalError(null);
    }
    setExpanded(
      new Set<string>([TREE_ROOT_KEY, ...defaultExpandedPaths(snapshot.files ?? [])]),
    );
    // Only an active-project change should reset; callbacks come from this render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot.activeProjectId]);

  // Reveal the active editor's file (including freshly created parts/assemblies)
  // by opening its ancestor folders, without fighting later manual collapses.
  useEffect(() => {
    if (activeNodePath === null) {
      lastAutoExpandedRef.current = null;
      return;
    }
    if (lastAutoExpandedRef.current === activeNodePath) {
      return;
    }
    lastAutoExpandedRef.current = activeNodePath;
    const ancestors = ancestorFolderPaths(activeNodePath);
    if (ancestors.length === 0) {
      return;
    }
    const present = collectFolderPaths(files);
    setExpanded((previous) => {
      let changed = false;
      const next = new Set(previous);
      next.add(TREE_ROOT_KEY);
      for (const path of ancestors) {
        if (present.has(path) && !next.has(path)) {
          next.add(path);
          changed = true;
        }
      }
      return changed ? next : previous;
    });
  }, [activeNodePath, files]);

  // Menus / toolbar ask the explorer to reveal a specific inline create field.
  useEffect(() => {
    if (!createRequest) {
      return;
    }
    if (!canUseProject) {
      onConsumeCreateRequest();
      return;
    }
    openCreator(createRequest.kind);
    onConsumeCreateRequest();
    // Only a new request should trigger this; callbacks come from the same render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [createRequest]);

  // Focus the inline field whenever it opens (including programmatic requests).
  useEffect(() => {
    if (creating !== null) {
      inputRef.current?.focus();
    }
  }, [creating, createRequest]);

  // Close the context menu on outside input, Escape, resize or scrolling.
  useEffect(() => {
    if (contextMenu === null) {
      return;
    }
    const closeOutside = (event: PointerEvent) => {
      if (
        contextMenuRef.current &&
        event.target instanceof Node &&
        !contextMenuRef.current.contains(event.target)
      ) {
        setContextMenu(null);
      }
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setContextMenu(null);
      }
    };
    const closeOnViewportChange = () => setContextMenu(null);
    window.addEventListener("pointerdown", closeOutside, true);
    window.addEventListener("keydown", closeOnEscape, true);
    window.addEventListener("resize", closeOnViewportChange);
    window.addEventListener("scroll", closeOnViewportChange, true);
    return () => {
      window.removeEventListener("pointerdown", closeOutside, true);
      window.removeEventListener("keydown", closeOnEscape, true);
      window.removeEventListener("resize", closeOnViewportChange);
      window.removeEventListener("scroll", closeOnViewportChange, true);
    };
  }, [contextMenu]);

  // Put keyboard focus on the first enabled menu item when the menu opens.
  useEffect(() => {
    if (contextMenu === null) {
      return;
    }
    const frame = window.requestAnimationFrame(() => {
      contextMenuRef.current
        ?.querySelector<HTMLButtonElement>('[role="menuitem"]:not([disabled])')
        ?.focus();
    });
    return () => window.cancelAnimationFrame(frame);
  }, [contextMenu]);

  // Focus and select the current name in the tree action dialog.
  useEffect(() => {
    if (treePrompt === null) {
      return;
    }
    const frame = window.requestAnimationFrame(() => {
      promptInputRef.current?.focus();
      promptInputRef.current?.select();
    });
    return () => window.cancelAnimationFrame(frame);
  }, [treePrompt]);

  // Escape closes tree action dialogs unless their request is in flight.
  useEffect(() => {
    if (treePrompt === null && deleteTarget === null) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      if (treePrompt !== null && !promptBusy) {
        setTreePrompt(null);
        setPromptError(null);
      }
      if (deleteTarget !== null && !deleteBusy) {
        setDeleteTarget(null);
        setDeleteError(null);
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => document.removeEventListener("keydown", onKeyDown, true);
  }, [treePrompt, deleteTarget, promptBusy, deleteBusy]);

  const openContextMenu = (x: number, y: number, target: TreeMenuTarget) => {
    const width = 232;
    const height = 380;
    setContextMenu({
      ...target,
      x: Math.max(8, Math.min(x, window.innerWidth - width - 8)),
      y: Math.max(8, Math.min(y, window.innerHeight - height - 8)),
    } as TreeMenuState);
  };

  const openContextMenuFromElement = (element: HTMLElement, target: TreeMenuTarget) => {
    const rect = element.getBoundingClientRect();
    openContextMenu(rect.left + 18, rect.bottom, target);
  };

  const openNewFolderPrompt = (parentPath: string) => {
    setContextMenu(null);
    setDeleteTarget(null);
    setPromptError(null);
    setPromptValue("");
    setTreePrompt({
      kind: "new-folder",
      title: "新建文件夹",
      initial: "",
      placeholder: "输入文件夹名称",
      confirmLabel: "创建",
      parentPath,
    });
  };

  const openRenamePrompt = (node: ProjectFileNode, entity: TreeEntity | null) => {
    setContextMenu(null);
    setPromptError(null);
    if (entity?.kind === "part") {
      setPromptValue(entity.name);
      setTreePrompt({
        kind: "rename-part",
        title: "重命名零件",
        initial: entity.name,
        placeholder: "输入零件名称",
        confirmLabel: "保存",
        partId: entity.id,
      });
    } else if (entity?.kind === "assembly") {
      setPromptValue(entity.name);
      setTreePrompt({
        kind: "rename-assembly",
        title: "重命名装配体",
        initial: entity.name,
        placeholder: "输入装配体名称",
        confirmLabel: "保存",
        assemblyId: entity.id,
      });
    } else {
      setPromptValue(node.name);
      setTreePrompt({
        kind: "rename-entry",
        title: "重命名",
        initial: node.name,
        placeholder: "输入新名称",
        confirmLabel: "保存",
        path: node.path,
      });
    }
  };

  const openDeletePrompt = (node: ProjectFileNode, entity: TreeEntity | null) => {
    setContextMenu(null);
    setDeleteError(null);
    if (entity?.kind === "part") {
      setDeleteTarget({ kind: "part", partId: entity.id, label: entity.name });
    } else if (entity?.kind === "assembly") {
      setDeleteTarget({ kind: "assembly", assemblyId: entity.id, label: entity.name });
    } else {
      setDeleteTarget({
        kind: "entry",
        path: node.path,
        label: node.name,
        isFolder: node.kind === "folder",
      });
    }
  };

  const submitTreePrompt = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (treePrompt === null || promptBusy) {
      return;
    }
    const value = promptValue.trim();
    if (value === "") {
      setPromptError("请输入名称。");
      return;
    }
    setPromptBusy(true);
    setPromptError(null);
    let error: string | null;
    switch (treePrompt.kind) {
      case "new-folder":
        error = await onCreateFolder(treePrompt.parentPath, value);
        break;
      case "rename-entry":
        error = await onRenameEntry(treePrompt.path, value);
        break;
      case "rename-part":
        error = await onRenamePart(treePrompt.partId, value);
        break;
      case "rename-assembly":
        error = await onRenameAssembly(treePrompt.assemblyId, value);
        break;
    }
    setPromptBusy(false);
    if (error === null) {
      setTreePrompt(null);
    } else {
      setPromptError(error);
    }
  };

  const confirmDelete = async () => {
    if (deleteTarget === null || deleteBusy) {
      return;
    }
    setDeleteBusy(true);
    setDeleteError(null);
    let error: string | null;
    if (deleteTarget.kind === "part") {
      error = await onDeletePart(deleteTarget.partId);
    } else if (deleteTarget.kind === "assembly") {
      error = await onDeleteAssembly(deleteTarget.assemblyId);
    } else {
      error = await onDeleteEntry(deleteTarget.path);
    }
    setDeleteBusy(false);
    if (error === null) {
      setDeleteTarget(null);
    } else {
      setDeleteError(error);
    }
  };

  const copyEntryPath = async (relPath: string) => {
    setContextMenu(null);
    if (!activeProject) {
      return;
    }
    const fullPath = joinProjectFsPath(projectsRoot, activeProject.id, relPath);
    let copied = false;
    try {
      await navigator.clipboard.writeText(fullPath);
      copied = true;
    } catch {
      const area = document.createElement("textarea");
      area.value = fullPath;
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.appendChild(area);
      area.select();
      try {
        copied = document.execCommand("copy");
      } catch {
        copied = false;
      }
      area.remove();
    }
    onNotify(copied ? `已复制路径：${fullPath}` : "复制路径失败，请检查剪贴板权限。");
  };

  const toggleFolder = (path: string) => {
    setExpanded((previous) => {
      const next = new Set(previous);
      if (next.has(path)) {
        next.delete(path);
      } else {
        next.add(path);
      }
      return next;
    });
  };

  const handleNodeActivate = (node: ProjectFileNode) => {
    if (node.kind === "folder") {
      toggleFolder(node.path);
      return;
    }
    const kind = assetKindOf(node);
    if (kind !== null && typeof node.entityId === "string" && node.entityId.length > 0) {
      onOpenAsset(kind, node.entityId);
    }
  };

  const handleTreeKeyDown = (event: ReactKeyboardEvent<HTMLUListElement>) => {
    const key = event.key;
    if (
      key !== "ArrowDown" &&
      key !== "ArrowUp" &&
      key !== "ArrowRight" &&
      key !== "ArrowLeft" &&
      key !== "Home" &&
      key !== "End"
    ) {
      return;
    }
    const focused = (event.target as HTMLElement).closest<HTMLElement>('[role="treeitem"]');
    if (!focused || !event.currentTarget.contains(focused)) {
      return;
    }
    const items = Array.from(
      event.currentTarget.querySelectorAll<HTMLElement>(
        '[role="treeitem"]:not([aria-disabled="true"])',
      ),
    );
    const index = items.indexOf(focused);
    if (index < 0) {
      return;
    }
    let next: HTMLElement | null = null;
    switch (key) {
      case "ArrowDown":
        next = items[index + 1] ?? null;
        break;
      case "ArrowUp":
        next = items[index - 1] ?? null;
        break;
      case "Home":
        next = items[0] ?? null;
        break;
      case "End":
        next = items[items.length - 1] ?? null;
        break;
      case "ArrowRight": {
        const expandedState = focused.getAttribute("aria-expanded");
        if (expandedState === "false") {
          event.preventDefault();
          focused.click();
          return;
        }
        if (expandedState === "true") {
          const candidate = items[index + 1];
          if (
            candidate &&
            Number(candidate.getAttribute("aria-level")) ===
              Number(focused.getAttribute("aria-level")) + 1
          ) {
            next = candidate;
          }
        }
        break;
      }
      case "ArrowLeft": {
        if (focused.getAttribute("aria-expanded") === "true") {
          event.preventDefault();
          focused.click();
          return;
        }
        const group = focused.parentElement?.closest<HTMLElement>('[role="group"]');
        const parent = group?.parentElement;
        if (parent instanceof HTMLElement && parent.getAttribute("role") === "treeitem") {
          next = parent;
        }
        break;
      }
      default:
        return;
    }
    if (next !== null) {
      event.preventDefault();
      next.focus();
    }
  };

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (creating === null || busy) {
      return;
    }
    const kind = creating;
    const name = draft.trim();
    if (name === "") {
      setLocalError(kind === "part" ? "请输入零件名称。" : "请输入装配体名称。");
      return;
    }
    setLocalError(null);
    const ok = await onCreateAsset(kind, name);
    if (ok) {
      setCreating(null);
      setDraft("");
      setLocalError(null);
    }
  };

  const handleInputKeyDown = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      if (!busy) {
        cancelCreate();
      }
    }
  };

  const renderCreator = (kind: AssetKind) => {
    const error = localError ?? assetError;
    const kindSubmitting = creatingAsset === kind;
    const inputId = `explorer-create-${kind}`;
    const errorId = `explorer-create-${kind}-error`;
    const fieldLabel = kind === "part" ? "新零件名称" : "新装配体名称";
    const placeholder = kind === "part" ? "输入零件名称…" : "输入装配体名称…";
    const confirmLabel = kind === "part" ? "确认新建零件" : "确认新建装配体";
    return (
      <div className="tree-create">
        <form className="inline-create" onSubmit={handleSubmit} noValidate>
          <label className="visually-hidden" htmlFor={inputId}>
            {fieldLabel}
          </label>
          <input
            ref={inputRef}
            id={inputId}
            className="inline-input"
            type="text"
            value={draft}
            placeholder={placeholder}
            autoComplete="off"
            spellCheck={false}
            disabled={busy}
            aria-invalid={error !== null ? true : undefined}
            aria-describedby={error !== null ? errorId : undefined}
            onChange={(event) => {
              setDraft(event.target.value);
              if (localError !== null) {
                setLocalError(null);
              }
              if (assetError !== null) {
                onDismissAssetError();
              }
            }}
            onKeyDown={handleInputKeyDown}
          />
          <button
            type="submit"
            className="inline-confirm"
            disabled={busy}
            aria-label={kindSubmitting ? `${confirmLabel}（进行中）` : confirmLabel}
            title="确认（Enter）"
          >
            {kindSubmitting ? (
              <span className="mini-spinner" aria-hidden="true" />
            ) : (
              <CheckIcon aria-hidden="true" />
            )}
          </button>
          <button
            type="button"
            className="inline-cancel"
            disabled={busy}
            aria-label="取消新建"
            title="取消（Esc）"
            onClick={cancelCreate}
          >
            <CloseIcon aria-hidden="true" />
          </button>
        </form>
        {error !== null ? (
          <p id={errorId} className="inline-error" role="alert">
            <AlertIcon aria-hidden="true" />
            <span>{error}</span>
          </p>
        ) : null}
      </div>
    );
  };

  const renderNode = (node: ProjectFileNode, depth: number, indexPath: string): ReactNode => {
    const children = childrenOf(node);
    const isFolder = node.kind === "folder";
    const assetKind = assetKindOf(node);
    const interactive = isInteractiveNode(node);
    const isOpen = isFolder && expanded.has(node.path);
    const selected = assetKind !== null && activeNodePath === node.path;
    const groupId = `tree-group-${indexPath}`;
    const indent = 4 + depth * 14;
    const displayName =
      assetKind !== null && typeof node.entityId === "string"
        ? (assetKind === "part"
            ? activeProject?.parts.find((part) => part.id === node.entityId)?.name
            : activeProject?.assemblies.find((assembly) => assembly.id === node.entityId)
                ?.name) ?? null
        : null;

    let tooltip: string;
    if (isFolder) {
      tooltip = `${node.path} · ${children.length} 项`;
    } else if (assetKind !== null) {
      tooltip = interactive
        ? `${displayName ?? node.name}\n${node.path}`
        : `${node.path}\n未在项目数据中找到对应实体，无法打开`;
    } else {
      tooltip = `${node.path}\n暂无可用的编辑器`;
    }

    return (
      <li
        key={node.path}
        role="treeitem"
        aria-level={depth + 1}
        aria-expanded={isFolder ? isOpen : undefined}
        aria-selected={assetKind !== null && interactive ? selected : undefined}
        aria-controls={isFolder && isOpen ? groupId : undefined}
        aria-disabled={interactive ? undefined : true}
        tabIndex={interactive ? 0 : undefined}
        className={`tree-node${selected ? " is-selected" : ""}`}
        title={tooltip}
        onClick={(event) => {
          if (
            (event.target as HTMLElement).closest('[role="treeitem"]') !== event.currentTarget
          ) {
            return;
          }
          handleNodeActivate(node);
        }}
        onContextMenu={(event) => {
          if (
            (event.target as HTMLElement).closest('[role="treeitem"]') !== event.currentTarget
          ) {
            return;
          }
          event.preventDefault();
          event.stopPropagation();
          openContextMenu(event.clientX, event.clientY, { type: "node", node });
        }}
        onKeyDown={(event) => {
          if (event.target !== event.currentTarget) {
            return;
          }
          if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
            event.preventDefault();
            event.stopPropagation();
            openContextMenuFromElement(event.currentTarget, { type: "node", node });
            return;
          }
          if (event.key !== "Enter" && event.key !== " ") {
            return;
          }
          if (!interactive) {
            return;
          }
          event.preventDefault();
          handleNodeActivate(node);
        }}
      >
        {isFolder ? (
          <div className="tree-row tree-folder-row tree-row-main" style={{ paddingLeft: indent }}>
            <ChevronRightIcon
              className={`tree-chevron${isOpen ? " is-open" : ""}`}
              aria-hidden="true"
            />
            <FolderIcon className="tree-icon" aria-hidden="true" />
            <span className="tree-label">{node.name}</span>
          </div>
        ) : (
          <div
            className={`tree-row tree-row--file${selected ? " is-selected" : ""}${
              interactive ? "" : " is-static"
            }`}
            style={{ paddingLeft: indent }}
          >
            <span className="tree-chevron-spacer" aria-hidden="true" />
            <FileNodeIcon node={node} />
            <span className="tree-label">{node.name}</span>
          </div>
        )}
        {isFolder && isOpen ? (
          <ul className="tree-group" id={groupId} role="group">
            {children.length === 0 ? (
              <li role="none">
                <p className="tree-empty" style={{ paddingLeft: indent + 20 }}>
                  空
                </p>
              </li>
            ) : (
              children.map((child, index) =>
                renderNode(child, depth + 1, `${indexPath}-${index}`),
              )
            )}
          </ul>
        ) : null}
      </li>
    );
  };

  const rootOpen = expanded.has(TREE_ROOT_KEY);

  const menuItem = (
    label: string,
    onSelect: () => void,
    options: {
      disabled?: boolean;
      danger?: boolean;
      title?: string;
      icon?: ReactNode;
    } = {},
  ) => (
    <button
      key={label}
      type="button"
      role="menuitem"
      className={`tree-menu-item${options.danger ? " is-danger" : ""}`}
      disabled={options.disabled}
      title={options.title}
      onClick={() => {
        setContextMenu(null);
        onSelect();
      }}
    >
      <span className="tree-menu-icon" aria-hidden="true">
        {options.icon}
      </span>
      <span>{label}</span>
    </button>
  );

  const renderContextMenu = () => {
    if (contextMenu === null) {
      return null;
    }
    const node = contextMenu.type === "node" ? contextMenu.node : null;
    const entity = node ? entityForNode(node, activeProject) : null;
    const isFolder = contextMenu.type !== "node" || node?.kind === "folder";
    const folderActionPath = contextMenu.type === "node" ? contextMenu.node.path : "";
    const canToggle =
      contextMenu.type === "root" ||
      (contextMenu.type === "node" && contextMenu.node.kind === "folder");
    const isExpanded =
      contextMenu.type === "root"
        ? rootOpen
        : contextMenu.type === "node" && expanded.has(contextMenu.node.path);
    const toggleLabel =
      contextMenu.type === "root"
        ? isExpanded
          ? "折叠根目录"
          : "展开根目录"
        : isExpanded
          ? "折叠文件夹"
          : "展开文件夹";
    const toggleCurrent = () => {
      if (contextMenu.type === "root") {
        toggleFolder(TREE_ROOT_KEY);
      } else if (contextMenu.type === "node") {
        toggleFolder(contextMenu.node.path);
      }
    };
    const protectedEntry = node
      ? isProtectedTreePath(node.path, managedPartFolders)
      : true;
    const title =
      entity?.name ??
      (contextMenu.type === "root"
        ? (activeProject?.name ?? "项目")
        : contextMenu.type === "node"
          ? contextMenu.node.name
          : "项目");
    const heading =
      entity !== null
        ? `${entity.kind === "part" ? "零件" : "装配体"} · ${title}`
        : title;

    let items: ReactNode[];
    if (entity !== null && node !== null) {
      const kindLabel = entity.kind === "part" ? "零件" : "装配体";
      items = [
        menuItem("打开", () => onOpenAsset(entity.kind, entity.id)),
        <div key="entity-sep-1" className="tree-menu-sep" role="separator" />,
        menuItem(`重命名${kindLabel}…`, () => openRenamePrompt(node, entity), {
          disabled: busy,
        }),
        menuItem(`删除${kindLabel}…`, () => openDeletePrompt(node, entity), {
          disabled: busy,
          danger: true,
          icon: <TrashIcon aria-hidden="true" />,
        }),
        <div key="entity-sep-2" className="tree-menu-sep" role="separator" />,
        menuItem("打开所在文件夹", () => {
          void onRevealEntry(node.path);
        }, { icon: <FolderIcon aria-hidden="true" /> }),
        menuItem("复制完整路径", () => {
          void copyEntryPath(node.path);
        }),
      ];
    } else if (isFolder) {
      items = [];
      if (canToggle) {
        items.push(menuItem(toggleLabel, toggleCurrent));
        items.push(<div key="folder-sep-toggle" className="tree-menu-sep" role="separator" />);
      }
      items.push(
        menuItem("新建零件", () => openCreator("part"), {
          disabled: !canUseProject || busy,
          icon: <CubeIcon aria-hidden="true" />,
        }),
        menuItem("新建装配体", () => openCreator("assembly"), {
          disabled: !canUseProject || busy,
          icon: <AssemblyIcon aria-hidden="true" />,
        }),
        menuItem("新建文件夹…", () => openNewFolderPrompt(folderActionPath), {
          disabled: !canUseProject || busy || !canCreateFolderAt(folderActionPath),
          icon: <FolderPlusIcon aria-hidden="true" />,
        }),
      );
      if (node !== null && !protectedEntry) {
        items.push(
          <div key="folder-sep-edit" className="tree-menu-sep" role="separator" />,
          menuItem("重命名…", () => openRenamePrompt(node, null), { disabled: busy }),
          menuItem("删除…", () => openDeletePrompt(node, null), {
            disabled: busy,
            danger: true,
            icon: <TrashIcon aria-hidden="true" />,
          }),
        );
      }
      items.push(
        <div key="folder-sep-view" className="tree-menu-sep" role="separator" />,
        menuItem("刷新文件树", () => {
          void onRefresh();
        }, { disabled: busy, icon: <RefreshIcon aria-hidden="true" /> }),
        menuItem("在文件资源管理器中打开", () => {
          void onRevealEntry(folderActionPath);
        }, { icon: <FolderIcon aria-hidden="true" /> }),
        menuItem("复制完整路径", () => {
          void copyEntryPath(folderActionPath);
        }),
      );
    } else {
      items = [];
      if (node !== null && !protectedEntry) {
        items.push(
          menuItem("重命名…", () => openRenamePrompt(node, null), { disabled: busy }),
          menuItem("删除…", () => openDeletePrompt(node, null), {
            disabled: busy,
            danger: true,
            icon: <TrashIcon aria-hidden="true" />,
          }),
          <div key="file-sep" className="tree-menu-sep" role="separator" />,
        );
      }
      items.push(
        menuItem("打开所在文件夹", () => {
          void onRevealEntry(folderActionPath);
        }, { icon: <FolderIcon aria-hidden="true" /> }),
        menuItem("复制完整路径", () => {
          void copyEntryPath(folderActionPath);
        }),
      );
    }

    return (
      <div
        ref={contextMenuRef}
        className="tree-context-menu"
        role="menu"
        aria-label="项目文件操作"
        style={{ left: contextMenu.x, top: contextMenu.y }}
        onContextMenu={(event) => event.preventDefault()}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <div className="tree-context-heading" title={heading}>
          {heading}
        </div>
        {items}
      </div>
    );
  };

  const promptDialog =
    treePrompt === null ? null : (
      <div
        className="tree-dialog-layer"
        onMouseDown={(event) => {
          if (event.target === event.currentTarget && !promptBusy) {
            setTreePrompt(null);
            setPromptError(null);
          }
        }}
      >
        <div
          className="tree-dialog"
          role="dialog"
          aria-modal="true"
          aria-labelledby="tree-prompt-title"
        >
          <h3 id="tree-prompt-title" className="tree-dialog-title">
            {treePrompt.title}
          </h3>
          <form
            className="tree-dialog-form"
            onSubmit={(event) => {
              void submitTreePrompt(event);
            }}
            noValidate
          >
            <input
              ref={promptInputRef}
              className="tree-dialog-input"
              type="text"
              value={promptValue}
              placeholder={treePrompt.placeholder}
              autoComplete="off"
              spellCheck={false}
              disabled={promptBusy}
              aria-label={treePrompt.title}
              aria-invalid={promptError !== null ? true : undefined}
              onChange={(event) => {
                setPromptValue(event.target.value);
                if (promptError !== null) {
                  setPromptError(null);
                }
              }}
              onKeyDown={(event) => {
                if (event.key === "Escape") {
                  event.preventDefault();
                  event.stopPropagation();
                  if (!promptBusy) {
                    setTreePrompt(null);
                    setPromptError(null);
                  }
                }
              }}
            />
            {promptError !== null ? (
              <p className="tree-dialog-error" role="alert">
                <AlertIcon aria-hidden="true" />
                <span>{promptError}</span>
              </p>
            ) : null}
            <div className="tree-dialog-actions">
              <button
                type="button"
                className="secondary-button"
                disabled={promptBusy}
                onClick={() => {
                  setTreePrompt(null);
                  setPromptError(null);
                }}
              >
                取消
              </button>
              <button type="submit" className="primary-button" disabled={promptBusy}>
                {promptBusy ? <span className="mini-spinner" aria-hidden="true" /> : null}
                {promptBusy ? "处理中…" : treePrompt.confirmLabel}
              </button>
            </div>
          </form>
        </div>
      </div>
    );

  const deleteMessage =
    deleteTarget === null
      ? ""
      : deleteTarget.kind === "part"
        ? `确定删除零件“${deleteTarget.label}”吗？它的文件夹与几何缓存会一并删除；若仍有装配体在使用该零件，删除会被拒绝。之后可在应用中撤销。`
        : deleteTarget.kind === "assembly"
          ? `确定删除装配体“${deleteTarget.label}”吗？它会从项目文件中移除。之后可在应用中撤销。`
          : deleteTarget.isFolder
            ? `确定删除文件夹“${deleteTarget.label}”及其中的所有内容吗？之后可在应用中撤销。`
            : `确定删除文件“${deleteTarget.label}”吗？之后可在应用中撤销。`;

  const deleteDialog =
    deleteTarget === null ? null : (
      <div
        className="tree-dialog-layer"
        onMouseDown={(event) => {
          if (event.target === event.currentTarget && !deleteBusy) {
            setDeleteTarget(null);
            setDeleteError(null);
          }
        }}
      >
        <div
          className="tree-dialog tree-dialog--danger"
          role="alertdialog"
          aria-modal="true"
          aria-labelledby="tree-delete-title"
          aria-describedby="tree-delete-message"
        >
          <h3 id="tree-delete-title" className="tree-dialog-title">
            确认删除
          </h3>
          <p id="tree-delete-message" className="tree-dialog-message">
            {deleteMessage}
          </p>
          {deleteError !== null ? (
            <p className="tree-dialog-error" role="alert">
              <AlertIcon aria-hidden="true" />
              <span>{deleteError}</span>
            </p>
          ) : null}
          <div className="tree-dialog-actions">
            <button
              type="button"
              className="secondary-button"
              disabled={deleteBusy}
              onClick={() => {
                setDeleteTarget(null);
                setDeleteError(null);
              }}
            >
              取消
            </button>
            <button
              type="button"
              className="primary-button tree-dialog-danger"
              disabled={deleteBusy}
              onClick={() => {
                void confirmDelete();
              }}
            >
              {deleteBusy ? <span className="mini-spinner" aria-hidden="true" /> : null}
              {deleteBusy ? "正在删除…" : "删除"}
            </button>
          </div>
        </div>
      </div>
    );

  return (
    <>
    <aside className="explorer" aria-label="项目资源管理器">
      <div className="explorer-head">
        <span className="explorer-title">资源管理器</span>
        <div className="explorer-actions">
          <button
            type="button"
            className="icon-button"
            title="新建零件"
            aria-label="新建零件"
            disabled={!canUseProject || busy}
            onClick={() => openCreator("part")}
          >
            <CubeIcon aria-hidden="true" />
          </button>
          <button
            type="button"
            className="icon-button"
            title="新建装配体"
            aria-label="新建装配体"
            disabled={!canUseProject || busy}
            onClick={() => openCreator("assembly")}
          >
            <AssemblyIcon aria-hidden="true" />
          </button>
          <button
            type="button"
            className="icon-button"
            title="刷新文件树（从磁盘重新读取）"
            aria-label={refreshing ? "正在刷新文件树" : "刷新文件树"}
            aria-busy={refreshing || undefined}
            disabled={busy}
            onClick={() => {
              void onRefresh();
            }}
          >
            {refreshing ? (
              <span className="mini-spinner" aria-hidden="true" />
            ) : (
              <RefreshIcon aria-hidden="true" />
            )}
          </button>
        </div>
      </div>

      <div className="explorer-project">
        <div className="project-switch-row">
          <div className="project-select-wrap">
            <select
              className="project-select"
              aria-label="当前项目"
              title={activeProject ? `当前项目：${activeProject.name}` : "当前没有项目"}
              value={activeProject?.id ?? ""}
              disabled={busy || snapshot.projects.length === 0}
              onChange={(event) => {
                const nextId = event.target.value;
                if (nextId !== "" && nextId !== snapshot.activeProjectId) {
                  void onSwitchProject(nextId);
                }
              }}
            >
              {snapshot.projects.length === 0 ? (
                <option value="">尚无项目</option>
              ) : (
                snapshot.projects.map((project) => (
                  <option key={project.id} value={project.id}>
                    {project.name === project.id
                      ? project.name
                      : `${project.name} · ${project.id}`}
                  </option>
                ))
              )}
            </select>
            {switchingTo !== null ? (
              <span className="mini-spinner project-select-spinner" aria-hidden="true" />
            ) : (
              <ChevronDownIcon className="project-select-chevron" aria-hidden="true" />
            )}
          </div>
          <button
            type="button"
            className="icon-button icon-button--framed"
            title="新建项目"
            aria-label="新建项目"
            disabled={busy}
            onClick={onOpenNewProject}
          >
            <FolderPlusIcon aria-hidden="true" />
          </button>
        </div>
        <p className="explorer-root" title={`项目根目录：${rootDisplayPath}`}>
          <span className="explorer-root-label">根目录</span>
          <span className="explorer-root-path">{rootDisplayPath}</span>
          <button
            type="button"
            className="explorer-root-change"
            title="更改项目根目录（旧位置的文件不会被移动）"
            aria-label="更改项目根目录"
            disabled={busy}
            onClick={() => {
              void onChangeProjectsRoot();
            }}
          >
            {changingRoot ? <span className="mini-spinner" aria-hidden="true" /> : null}
            {changingRoot ? "切换中" : "更改"}
          </button>
        </p>
        {switchError !== null ? (
          <p className="inline-error" role="alert">
            <AlertIcon aria-hidden="true" />
            <span>{switchError}</span>
          </p>
        ) : null}
        {refreshError !== null ? (
          <div className="inline-error explorer-notice" role="alert">
            <AlertIcon aria-hidden="true" />
            <span>{refreshError}</span>
            <button
              type="button"
              className="explorer-notice-dismiss"
              aria-label="关闭刷新错误提示"
              title="关闭提示"
              onClick={onDismissRefreshError}
            >
              <CloseIcon aria-hidden="true" />
            </button>
          </div>
        ) : null}
        {refreshNotice !== null ? (
          <p className="explorer-info" role="status">
            {refreshNotice}
          </p>
        ) : null}
      </div>

      <div
        className="explorer-tree"
        onContextMenu={(event) => {
          if ((event.target as HTMLElement).closest('[role="treeitem"], .tree-create')) {
            return;
          }
          event.preventDefault();
          event.stopPropagation();
          openContextMenu(event.clientX, event.clientY, { type: "blank" });
        }}
      >
        {creating !== null ? renderCreator(creating) : null}
        {activeProject === null ? (
          <p className="tree-empty tree-empty--block">
            尚无可用项目。新建或切换项目后，项目文件夹中的真实文件会显示在这里。
          </p>
        ) : (
          <ul
            className="tree-list"
            role="tree"
            aria-label="项目文件"
            onKeyDown={handleTreeKeyDown}
          >
            <li
              role="treeitem"
              aria-level={1}
              aria-expanded={rootOpen}
              aria-controls={rootOpen ? ROOT_GROUP_ID : undefined}
              tabIndex={0}
              className="tree-node tree-node--root"
              title={`项目文件夹：${activeProject.id}\n根目录：${rootDisplayPath}`}
              onClick={(event) => {
                if (
                  (event.target as HTMLElement).closest('[role="treeitem"]') !== event.currentTarget
                ) {
                  return;
                }
                toggleFolder(TREE_ROOT_KEY);
              }}
              onContextMenu={(event) => {
                if (
                  (event.target as HTMLElement).closest('[role="treeitem"]') !==
                  event.currentTarget
                ) {
                  return;
                }
                event.preventDefault();
                event.stopPropagation();
                openContextMenu(event.clientX, event.clientY, { type: "root" });
              }}
              onKeyDown={(event) => {
                if (event.target !== event.currentTarget) {
                  return;
                }
                if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                  event.preventDefault();
                  event.stopPropagation();
                  openContextMenuFromElement(event.currentTarget, { type: "root" });
                  return;
                }
                if (event.key !== "Enter" && event.key !== " ") {
                  return;
                }
                event.preventDefault();
                toggleFolder(TREE_ROOT_KEY);
              }}
            >
              <div className="tree-row tree-folder-row tree-row-main" style={{ paddingLeft: 4 }}>
                <ChevronRightIcon
                  className={`tree-chevron${rootOpen ? " is-open" : ""}`}
                  aria-hidden="true"
                />
                <FolderIcon className="tree-icon" aria-hidden="true" />
                <span className="tree-label tree-label--strong">{activeProject.name}</span>
                {activeProject.id !== activeProject.name ? (
                  <span
                    className="tree-root-id"
                    title={`项目文件夹：${activeProject.id}`}
                  >
                    {activeProject.id}
                  </span>
                ) : null}
              </div>
              {rootOpen ? (
                <ul className="tree-group" id={ROOT_GROUP_ID} role="group">
                  {files.length === 0 ? (
                    <li role="none">
                      <p className="tree-empty" style={{ paddingLeft: 38 }}>
                        空
                      </p>
                    </li>
                  ) : (
                    files.map((node, index) => renderNode(node, 1, String(index)))
                  )}
                </ul>
              ) : null}
            </li>
          </ul>
        )}
      </div>
    </aside>
    {contextMenu !== null ? createPortal(renderContextMenu(), document.body) : null}
    {treePrompt !== null ? createPortal(promptDialog, document.body) : null}
    {deleteTarget !== null ? createPortal(deleteDialog, document.body) : null}
    </>
  );
}
