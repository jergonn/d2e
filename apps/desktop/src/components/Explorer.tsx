import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import type { AppSnapshot, ProjectFileNode } from "../lib/types";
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
  onDismissAssetError: () => void;
  onDismissRefreshError: () => void;
}

const ROOT_GROUP_ID = "tree-group-root";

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
  onDismissAssetError,
  onDismissRefreshError,
}: ExplorerProps) {
  const files = snapshot.files ?? [];
  const folderPaths = collectFolderPaths(files);
  const [creating, setCreating] = useState<AssetKind | null>(null);
  const [draft, setDraft] = useState("");
  const [localError, setLocalError] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set<string>([TREE_ROOT_KEY, ...defaultExpandedPaths(files)]),
  );
  const inputRef = useRef<HTMLInputElement>(null);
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
        onKeyDown={(event) => {
          if (event.target !== event.currentTarget) {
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

  return (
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

      <div className="explorer-tree">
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
              onKeyDown={(event) => {
                if (event.target !== event.currentTarget) {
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
  );
}
