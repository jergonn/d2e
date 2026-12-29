import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import Explorer from "./components/Explorer";
import ExportDialog from "./components/ExportDialog";
import NewProjectDialog from "./components/NewProjectDialog";
import SettingsDialog from "./components/SettingsDialog";
import TopChrome, {
  type ConstraintAnchorPick,
  type ConstraintPickDraft,
  type MenuId,
} from "./components/TopChrome";
import VerificationPane from "./components/VerificationPane";
import { AlertIcon, BrandMark, FolderIcon, RefreshIcon } from "./components/icons";
import {
  addAssemblyConstraint,
  bootstrap,
  createAssembly,
  createPart,
  createProjectFolder,
  createProjectFromTemplate,
  deleteAssembly,
  deletePart,
  deleteProjectEntry,
  describeBackendError,
  exportPartGeometry,
  exportProjectBundle,
  generatePartGeometry,
  getDshStatus,
  loadPartScript,
  pickProjectsRoot,
  refreshWorkspace,
  renameAssembly,
  renamePart,
  renameProjectEntry,
  revealProjectEntry,
  setProjectsRoot,
  setInstanceTransform,
  switchProject,
  undoWorkspace,
  redoWorkspace,
} from "./lib/backend";
import { parseFiniteNumber } from "./lib/assembly";
import { acceleratorFromEvent, actionForAccelerator } from "./lib/shortcuts";
import {
  loadSettings,
  saveSettings,
  type AppSettings,
} from "./lib/settings";
import type { ViewportControllerRef } from "./lib/viewControl";
import type {
  AppSnapshot,
  DshStatus,
  ExportFormat,
  ExportResult,
  PartGeometryView,
  ProjectExportResult,
  ProjectTemplate,
} from "./lib/types";
import {
  snapshotHasEntity,
  type AssetKind,
  type CommitInstanceTransform,
  type CreateKind,
  type CreateRequest,
  type EditorTab,
  type OpenTabView,
  type RightTool,
  type RunAssemblyMutation,
  type ScultaHandlers,
  type SelectedItemInfo,
  type SettingsCategoryId,
  type ViewSettingKey,
} from "./lib/workbench";
import type { ConstraintKind } from "./lib/types";

/** How often the desktop UI checks for a fresh DSH plugin heartbeat. */
const DSH_STATUS_POLL_MS = 2000;
const EMPTY_HIDDEN_INSTANCES: readonly string[] = [];

/** Compact "last seen" text for the DSH heartbeat tooltip. */
function formatDshLastSeen(lastSeenAgoMs: number | null): string {
  if (lastSeenAgoMs === null || !Number.isFinite(lastSeenAgoMs) || lastSeenAgoMs < 0) {
    return "尚无心跳记录";
  }
  const seconds = Math.floor(lastSeenAgoMs / 1000);
  if (seconds < 1) {
    return "刚刚";
  }
  if (seconds < 60) {
    return `${seconds} 秒前`;
  }
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) {
    return `${minutes} 分钟前`;
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return `${hours} 小时前`;
  }
  return `${Math.floor(hours / 24)} 天前`;
}

/** UI-only selection of an assembly instance; owned by one editor tab. */
interface InstanceSelection {
  tabId: string;
  instanceId: string;
}

/** UI-only constraint-creation draft; owned by one assembly editor tab. */
interface ConstraintDraftState {
  tabId: string;
  draft: ConstraintPickDraft & { assemblyId: string };
}

/** One anchor picked on the 3D model during constraint creation. */
type PickedAnchor = ConstraintAnchorPick;

/**
 * Which dock tab makes sense for a newly shown target: assemblies open the
 * assembly editor; a part without generated geometry opens the Sculta modeler
 * so running the recipe is the obvious next action; parts that already have
 * geometry keep the normal properties view.
 */
function preferredToolFor(
  kind: AssetKind,
  itemId: string,
  geometries: PartGeometryView[],
): RightTool {
  if (kind === "assembly") {
    return "assembly";
  }
  return geometries.some((entry) => entry.partId === itemId) ? "properties" : "model";
}

/**
 * Application shell. Rust remains the single source of truth for projects,
 * parts, assemblies and plugins: every mutation returns a fresh snapshot that
 * replaces the one held here. Local state is limited to IDE chrome (tabs,
 * open tool window, menus) and versioned local preferences.
 */
export default function App() {
  const [snapshot, setSnapshot] = useState<AppSnapshot | null>(null);
  const [booting, setBooting] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);
  // Live heartbeat of the external DSH plugin. It starts offline until the
  // first poll succeeds; nothing here configures models or keys.
  const [dshStatus, setDshStatus] = useState<DshStatus>({
    connected: false,
    lastSeenAgoMs: null,
  });

  const [newProjectOpen, setNewProjectOpen] = useState(false);
  const [exportDialogOpen, setExportDialogOpen] = useState(false);
  const [creatingProject, setCreatingProject] = useState(false);
  const creatingProjectRef = useRef(false);
  const [changingRoot, setChangingRoot] = useState(false);
  const [treeBusy, setTreeBusy] = useState(false);
  const [switchingTo, setSwitchingTo] = useState<string | null>(null);
  const [creatingAsset, setCreatingAsset] = useState<AssetKind | null>(null);
  const [projectError, setProjectError] = useState<string | null>(null);
  const [switchError, setSwitchError] = useState<string | null>(null);
  const [assetError, setAssetError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const [refreshNotice, setRefreshNotice] = useState<string | null>(null);
  const refreshInFlightRef = useRef(false);
  const historyBusyRef = useRef(false);
  const [historyBusy, setHistoryBusy] = useState(false);

  const [tabs, setTabs] = useState<EditorTab[]>([]);
  const [activeTabId, setActiveTabId] = useState<string | null>(null);
  const [createRequest, setCreateRequest] = useState<CreateRequest | null>(null);
  const requestSeqRef = useRef(0);

  const [rightTool, setRightTool] = useState<RightTool>("properties");
  // The project explorer is an in-flow sidebar and starts open, so projects
  // can be switched or created as soon as the workbench loads.
  const [explorerVisible, setExplorerVisible] = useState(true);
  const [detailsVisible, setDetailsVisible] = useState(true);
  const [openMenu, setOpenMenu] = useState<MenuId | null>(null);

  // Manual assembly UI state. The selected instance is not persisted; it is
  // cleared whenever its tab/project closes or the instance leaves the snapshot.
  const [instanceSelection, setInstanceSelection] = useState<InstanceSelection | null>(null);
  // Hidden instances are a view-only overlay per editor tab. They are never
  // written to the assembly snapshot, so exports and solver state are untouched.
  const [hiddenInstancesByTab, setHiddenInstancesByTab] = useState<
    Record<string, string[]>
  >({});
  const [assemblyBusy, setAssemblyBusy] = useState(false);
  const assemblyBusyRef = useRef(false);
  const viewportControllerRef = useRef<ViewportControllerRef["current"]>(null);
  const selectedInstanceRef = useRef<string | null>(null);
  // Draft for the top toolbar's click-on-model constraint workflow. Scoped to
  // one assembly tab and cleared whenever the active tab/project changes.
  const [constraintDraft, setConstraintDraft] = useState<ConstraintDraftState | null>(null);
  const constraintOffsetText = "0";
  const [constraintFeedback, setConstraintFeedback] = useState<string | null>(null);
  // Sculta runs/exports are serialized with snapshot-replacing commands so a
  // slow geometry job never races a project switch, refresh or assembly edit.
  const scultaBusyRef = useRef(false);

  const [settings, setSettings] = useState<AppSettings>(() => loadSettings());
  const [draftSettings, setDraftSettings] = useState<AppSettings | null>(null);
  const [settingsCategory, setSettingsCategory] =
    useState<SettingsCategoryId>("appearance");
  const settingsRef = useRef(settings);
  settingsRef.current = settings;

  const [systemPrefersLight, setSystemPrefersLight] = useState<boolean>(() =>
    typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-color-scheme: light)").matches
      : false,
  );

  const busy =
    creatingProject ||
    changingRoot ||
    treeBusy ||
    switchingTo !== null ||
    creatingAsset !== null ||
    assemblyBusy ||
    refreshing ||
    historyBusy;
  const activeProject =
    snapshot === null
      ? null
      : (snapshot.projects.find((project) => project.id === snapshot.activeProjectId) ?? null);

  // ------------------------------------------------------------------ effects

  // Cancel an in-progress constraint pick when switching tabs or projects, or
  // when Escape is pressed anywhere outside an input field.
  useEffect(() => {
    setConstraintDraft(null);
    setConstraintFeedback(null);
  }, [activeTabId, snapshot?.activeProjectId]);

  // Bootstrap: read the snapshot already loaded during Tauri setup.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const next = await bootstrap();
        if (!cancelled) {
          setSnapshot(next);
          setLoadError(null);
        }
      } catch (error) {
        if (!cancelled) {
          setLoadError(describeBackendError(error));
        }
      } finally {
        if (!cancelled) {
          setBooting(false);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [reloadToken]);

  // A workspace with zero projects opens the New Project dialog once, as soon
  // as the first snapshot arrives. Dismissing it is respected; the dialog can
  // still be reopened from the File menu or the Explorer's New Project button.
  const autoOpenedNewProjectRef = useRef(false);
  useEffect(() => {
    if (snapshot === null || autoOpenedNewProjectRef.current) {
      return;
    }
    autoOpenedNewProjectRef.current = true;
    if (snapshot.projects.length === 0) {
      setNewProjectOpen(true);
    }
  }, [snapshot]);

  // Poll the external DSH plugin heartbeat while mounted, and refresh right
  // away when the window regains focus. A rejected call means "not connected"
  // and never surfaces an error in the workbench. Models, keys and
  // conversations stay in DSH; this is only a connectivity indicator.
  useEffect(() => {
    let cancelled = false;
    let inFlight = false;

    const poll = async () => {
      if (cancelled || inFlight) {
        return;
      }
      inFlight = true;
      try {
        const next = await getDshStatus();
        if (!cancelled) {
          setDshStatus({
            connected: next.connected === true,
            lastSeenAgoMs:
              typeof next.lastSeenAgoMs === "number" && Number.isFinite(next.lastSeenAgoMs)
                ? Math.max(0, next.lastSeenAgoMs)
                : null,
          });
        }
      } catch {
        if (!cancelled) {
          setDshStatus({ connected: false, lastSeenAgoMs: null });
        }
      } finally {
        inFlight = false;
      }
    };

    const timer = window.setInterval(() => {
      void poll();
    }, DSH_STATUS_POLL_MS);
    const handleFocus = () => {
      void poll();
    };
    window.addEventListener("focus", handleFocus);
    void poll();

    return () => {
      cancelled = true;
      window.clearInterval(timer);
      window.removeEventListener("focus", handleFocus);
    };
  }, []);

  // Track the OS light/dark preference for the "system" theme option.
  useEffect(() => {
    if (typeof window.matchMedia !== "function") {
      return;
    }
    const query = window.matchMedia("(prefers-color-scheme: light)");
    const update = () => setSystemPrefersLight(query.matches);
    update();
    query.addEventListener("change", update);
    return () => query.removeEventListener("change", update);
  }, []);

  const effectiveSettings = draftSettings ?? settings;
  const resolvedTheme: "dark" | "light" =
    effectiveSettings.theme === "system"
      ? systemPrefersLight
        ? "light"
        : "dark"
      : effectiveSettings.theme;

  // Apply theme + density tokens to the document root. While the Settings
  // dialog is open this previews the draft live; only Apply/OK persist it.
  useEffect(() => {
    const root = document.documentElement;
    root.dataset.theme = resolvedTheme;
    root.dataset.density = effectiveSettings.density;
    root.style.colorScheme = resolvedTheme;
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) {
      meta.setAttribute("content", resolvedTheme === "light" ? "#e9eaee" : "#191a1c");
    }
  }, [resolvedTheme, effectiveSettings.density]);

  // Keep the instance selection valid: clear it on tab/project switches and
  // whenever the selected instance leaves the snapshot the backend returned.
  useEffect(() => {
    setInstanceSelection((current) => {
      if (current === null) {
        return current;
      }
      if (snapshot === null || current.tabId !== activeTabId) {
        return null;
      }
      const tab = tabs.find((entry) => entry.id === current.tabId);
      const project = snapshot.projects.find(
        (entry) => entry.id === snapshot.activeProjectId,
      );
      if (!tab || !project || tab.projectId !== project.id || tab.kind !== "assembly") {
        return null;
      }
      const assembly = project.assemblies.find((entry) => entry.id === tab.itemId);
      if (!assembly || !assembly.instances.some((entry) => entry.id === current.instanceId)) {
        return null;
      }
      return current;
    });
  }, [snapshot, activeTabId, tabs]);

  // Drop hidden ids for closed tabs, removed instances and projects that are
  // no longer active. Hidden state is deliberately local to this session.
  useEffect(() => {
    setHiddenInstancesByTab((current) => {
      if (snapshot === null) {
        return current;
      }
      const project = snapshot.projects.find(
        (entry) => entry.id === snapshot.activeProjectId,
      );
      if (!project) {
        return Object.keys(current).length === 0 ? current : {};
      }
      let changed = false;
      const next: Record<string, string[]> = {};
      for (const [tabId, hiddenIds] of Object.entries(current)) {
        const tab = tabs.find((entry) => entry.id === tabId);
        if (
          !tab ||
          tab.projectId !== project.id ||
          tab.kind !== "assembly"
        ) {
          changed = true;
          continue;
        }
        const assembly = project.assemblies.find((entry) => entry.id === tab.itemId);
        if (!assembly) {
          changed = true;
          continue;
        }
        const liveIds = new Set(assembly.instances.map((instance) => instance.id));
        const filtered = hiddenIds.filter((instanceId) => liveIds.has(instanceId));
        if (filtered.length !== hiddenIds.length) {
          changed = true;
        }
        if (filtered.length > 0) {
          next[tabId] = filtered;
        }
      }
      return changed ? next : current;
    });
  }, [snapshot, tabs]);

  // A hidden instance cannot remain the active selection or keep its gizmo.
  useEffect(() => {
    setInstanceSelection((current) => {
      if (current === null) {
        return current;
      }
      const hiddenIds = hiddenInstancesByTab[current.tabId];
      return hiddenIds?.includes(current.instanceId) ? null : current;
    });
  }, [hiddenInstancesByTab]);

  // ------------------------------------------------------ manual assembly actions

  /**
   * Serialize assembly commands. The task resolves to the snapshot returned by
   * Rust; it replaces the held snapshot wholesale. Resolves to `null` on
   * success or to a user-facing message from `describeBackendError`.
   */
  const runAssemblyMutation = useCallback<RunAssemblyMutation>(async (task) => {
    if (assemblyBusyRef.current) {
      return "正在处理上一项装配操作，请稍候。";
    }
    if (scultaBusyRef.current) {
      return "正在运行 Sculta 或导出几何，请稍候再试。";
    }
    if (refreshInFlightRef.current) {
      return "正在刷新文件树，请稍候再试。";
    }
    assemblyBusyRef.current = true;
    setAssemblyBusy(true);
    try {
      const next = await task();
      // Rust is the single source of truth: replace, never merge or patch.
      setSnapshot(next);
      return null;
    } catch (error) {
      return describeBackendError(error);
    } finally {
      assemblyBusyRef.current = false;
      setAssemblyBusy(false);
    }
  }, []);

  const commitInstanceTransform = useCallback<CommitInstanceTransform>(
    (assemblyId, instanceId, translation, rotation) =>
      runAssemblyMutation(() =>
        setInstanceTransform(assemblyId, instanceId, translation, rotation),
      ),
    [runAssemblyMutation],
  );

  const selectInstance = useCallback(
    (instanceId: string | null) => {
      if (instanceId === null || activeTabId === null) {
        setInstanceSelection(null);
        return;
      }
      setInstanceSelection({ tabId: activeTabId, instanceId });
    },
    [activeTabId],
  );

  const updateActiveHiddenInstances = useCallback(
    (hiddenIds: string[]) => {
      if (activeTabId === null) {
        return;
      }
      const unique = Array.from(new Set(hiddenIds));
      setHiddenInstancesByTab((current) => {
        const previous = current[activeTabId] ?? EMPTY_HIDDEN_INSTANCES;
        if (
          previous.length === unique.length &&
          previous.every((instanceId, index) => instanceId === unique[index])
        ) {
          return current;
        }
        const next = { ...current };
        if (unique.length === 0) {
          delete next[activeTabId];
        } else {
          next[activeTabId] = unique;
        }
        return next;
      });
    },
    [activeTabId],
  );

  const cancelConstraintPick = useCallback(() => {
    setConstraintDraft(null);
    setConstraintFeedback(null);
  }, []);

  /**
   * Handle the viewport's A→B anchor picks. The first pick stores A; the second
   * pick validates that it belongs to a different instance, calls Rust through
   * `runAssemblyMutation` and clears the draft on success.
   */
  const handlePickAnchor = useCallback(
    async (pick: PickedAnchor) => {
      if (
        constraintDraft === null ||
        activeTabId !== constraintDraft.tabId ||
        assemblyBusyRef.current
      ) {
        return;
      }
      const { tabId, draft } = constraintDraft;
      const assembly = snapshot?.projects
        .find((project) => project.id === snapshot.activeProjectId)
        ?.assemblies.find((entry) => entry.id === draft.assemblyId);
      if (assembly === undefined) {
        cancelConstraintPick();
        return;
      }
      if (draft.a === null) {
        const firstAnchor = pick;
        setConstraintDraft({
          tabId,
          draft: { ...draft, a: firstAnchor },
        });
        setConstraintFeedback(null);
        return;
      }
      const a = draft.a;
      if (pick.instanceId === a.instanceId) {
        setConstraintFeedback("A 与 B 不能是同一个实例，请选取另一个实例上的锚点。");
        return;
      }
      const offset = parseFiniteNumber(constraintOffsetText);
      if (offset === null) {
        setConstraintFeedback("请输入有效的偏移数值。");
        return;
      }
      const nextDraft: ConstraintDraftState["draft"] = { ...draft, a: pick, offset };
      const message = await runAssemblyMutation(() =>
        addAssemblyConstraint({
          assemblyId: draft.assemblyId,
          kind: nextDraft.kind,
          aInstanceId: a.instanceId,
          aAnchorId: a.anchorId,
          bInstanceId: pick.instanceId,
          bAnchorId: pick.anchorId,
          offset,
        }),
      );
      if (message !== null) {
        setConstraintFeedback(message);
        setConstraintDraft({ tabId, draft: nextDraft });
        return;
      }
      setConstraintDraft(null);
      setConstraintFeedback(null);
    },
    [
      constraintDraft,
      activeTabId,
      snapshot,
      constraintOffsetText,
      cancelConstraintPick,
      runAssemblyMutation,
    ],
  );

  // ------------------------------------------------------ Sculta geometry actions
  // Typed wrappers live in lib/backend.ts; these callbacks own snapshot
  // replacement and serialize with the other snapshot-mutating commands.

  const loadScriptForPart = useCallback(async (partId: string): Promise<string> => {
    try {
      return await loadPartScript(partId);
    } catch (error) {
      throw new Error(describeBackendError(error));
    }
  }, []);

  const generateGeometryForPart = useCallback(
    async (partId: string, script: string): Promise<AppSnapshot> => {
      if (scultaBusyRef.current) {
        throw new Error("已有 Sculta 任务正在运行，请稍候再试。");
      }
      if (assemblyBusyRef.current || refreshInFlightRef.current) {
        throw new Error("正在处理其他项目操作，请稍候再试。");
      }
      scultaBusyRef.current = true;
      try {
        const next = await generatePartGeometry(partId, script);
        if (next === null || typeof next !== "object" || !Array.isArray(next.projects)) {
          throw new Error("桌面后端返回了无效的项目快照。");
        }
        // Rust is the single source of truth: install the returned snapshot
        // wholesale so the viewport reloads the freshly generated GLB.
        setSnapshot(next);
        return next;
      } catch (error) {
        throw new Error(describeBackendError(error));
      } finally {
        scultaBusyRef.current = false;
      }
    },
    [],
  );

  const exportGeometryForPart = useCallback(
    async (
      partId: string,
      format: ExportFormat,
      destination?: string | null,
    ): Promise<ExportResult> => {
      if (scultaBusyRef.current) {
        throw new Error("已有 Sculta 任务正在运行，请稍候再试。");
      }
      if (assemblyBusyRef.current || refreshInFlightRef.current) {
        throw new Error("正在处理其他项目操作，请稍候再试。");
      }
      scultaBusyRef.current = true;
      try {
        const result = await exportPartGeometry(partId, format, destination);
        try {
          // Reflect the new file in the Explorer without turning a successful
          // export into an error if the follow-up refresh fails.
          setSnapshot(await refreshWorkspace());
        } catch {
          // The export itself succeeded and its path is returned below.
        }
        return result;
      } catch (error) {
        throw new Error(describeBackendError(error));
      } finally {
        scultaBusyRef.current = false;
      }
    },
    [],
  );

  const exportProjectForDialog = useCallback(
    async (
      formats: ExportFormat[],
      destination?: string | null,
    ): Promise<ProjectExportResult> => {
      if (scultaBusyRef.current) {
        throw new Error("已有 Sculta 任务正在运行，请稍候再试。");
      }
      if (assemblyBusyRef.current || refreshInFlightRef.current) {
        throw new Error("正在处理其他项目操作，请稍候再试。");
      }
      scultaBusyRef.current = true;
      try {
        const result = await exportProjectBundle(formats, destination);
        try {
          setSnapshot(await refreshWorkspace());
        } catch {
          // The ZIP already exists; expose its path in the dialog regardless.
        }
        return result;
      } catch (error) {
        throw new Error(describeBackendError(error));
      } finally {
        scultaBusyRef.current = false;
      }
    },
    [],
  );

  const scultaHandlers = useMemo<ScultaHandlers>(
    () => ({
      loadScript: loadScriptForPart,
      generate: generateGeometryForPart,
      exportGeometry: exportGeometryForPart,
    }),
    [loadScriptForPart, generateGeometryForPart, exportGeometryForPart],
  );

  // ---------------------------------------------------------- snapshot actions

  const resetWorkspace = useCallback(() => {
    setTabs([]);
    setActiveTabId(null);
    setExportDialogOpen(false);
    setCreateRequest(null);
    setAssetError(null);
    setProjectError(null);
    setSwitchError(null);
    setRefreshError(null);
    setRefreshNotice(null);
    setInstanceSelection(null);
    setConstraintDraft(null);
    setConstraintFeedback(null);
  }, []);

  /**
   * Install a fresh snapshot returned by a mutation or refresh and keep only
   * tabs whose entities still exist. A project change resets the workspace
   * chrome through resetWorkspace.
   */
  const installWorkspaceSnapshot = (next: AppSnapshot): void => {
    if (snapshot === null) {
      setSnapshot(next);
      return;
    }
    const projectChanged = next.activeProjectId !== snapshot.activeProjectId;
    setSnapshot(next);
    if (projectChanged) {
      resetWorkspace();
      return;
    }
    const remainingTabs = tabs.filter(
      (tab) =>
        tab.projectId === next.activeProjectId &&
        snapshotHasEntity(next, tab.projectId, tab.kind, tab.itemId),
    );
    const removedCount = tabs.length - remainingTabs.length;
    if (removedCount === 0) {
      return;
    }
    setTabs(remainingTabs);
    if (activeTabId !== null && !remainingTabs.some((tab) => tab.id === activeTabId)) {
      const fallback = remainingTabs[remainingTabs.length - 1] ?? null;
      setActiveTabId(fallback?.id ?? null);
      if (fallback && fallback.projectId === next.activeProjectId) {
        setRightTool(preferredToolFor(fallback.kind, fallback.itemId, next.geometries ?? []));
      }
      setInstanceSelection(null);
    }
    setRefreshNotice(`已关闭 ${removedCount} 个在磁盘上已不存在的文件标签页。`);
  };

  const handleCreateProject = async (
    name: string,
    template: ProjectTemplate,
    openExample = false,
    projectsRoot?: string,
  ): Promise<boolean> => {
    if (creatingProjectRef.current || busy) {
      return false;
    }
    if (scultaBusyRef.current) {
      setProjectError("正在运行 Sculta 或导出几何，请稍候再试。");
      return false;
    }
    creatingProjectRef.current = true;
    setCreatingProject(true);
    setProjectError(null);
    setSwitchError(null);
    setAssetError(null);
    setRefreshError(null);
    setRefreshNotice(null);
    try {
      const next = await createProjectFromTemplate(name, template, projectsRoot);
      setSnapshot(next);
      resetWorkspace();
      if (template === "sampleAssembly" && openExample) {
        // Derive the new project and its example assembly from the snapshot
        // the backend just returned; never rely on hard-coded ids.
        const nextProject =
          next.projects.find((project) => project.id === next.activeProjectId) ?? null;
        const assembly =
          nextProject?.assemblies.find((entry) => entry.name === "底盘总成") ??
          nextProject?.assemblies[0] ??
          null;
        if (nextProject !== null && assembly !== null) {
          openAsset("assembly", assembly.id, nextProject.id, next.geometries ?? []);
        }
      }
      setNewProjectOpen(false);
      return true;
    } catch (error) {
      setProjectError(describeBackendError(error));
      return false;
    } finally {
      creatingProjectRef.current = false;
      setCreatingProject(false);
    }
  };

  /**
   * Switch the active projects root to another folder that already contains
   * at least one valid project. Creating a project in a new location is
   * handled by handleCreateProject instead.
   */
  const handleChangeProjectsRoot = async (): Promise<boolean> => {
    if (busy || snapshot === null) {
      return false;
    }
    if (scultaBusyRef.current || assemblyBusyRef.current || refreshInFlightRef.current) {
      setSwitchError("正在处理其他项目操作，请稍候再试。");
      return false;
    }
    setChangingRoot(true);
    setSwitchError(null);
    setProjectError(null);
    setAssetError(null);
    setRefreshError(null);
    setRefreshNotice(null);
    try {
      const picked = await pickProjectsRoot(snapshot.projectsRoot);
      if (picked === null) {
        return false;
      }
      const next = await setProjectsRoot(picked);
      const rootChanged = next.projectsRoot !== snapshot.projectsRoot;
      setSnapshot(next);
      if (rootChanged) {
        resetWorkspace();
      }
      return true;
    } catch (error) {
      setSwitchError(describeBackendError(error));
      return false;
    } finally {
      setChangingRoot(false);
    }
  };

  const handleSwitchProject = async (projectId: string): Promise<boolean> => {
    if (busy || snapshot === null || projectId === snapshot.activeProjectId) {
      return false;
    }
    if (scultaBusyRef.current) {
      setSwitchError("正在运行 Sculta 或导出几何，请稍候再试。");
      return false;
    }
    setSwitchingTo(projectId);
    setSwitchError(null);
    setProjectError(null);
    setAssetError(null);
    setRefreshError(null);
    setRefreshNotice(null);
    try {
      const next = await switchProject(projectId);
      setSnapshot(next);
      resetWorkspace();
      return true;
    } catch (error) {
      setSwitchError(describeBackendError(error));
      return false;
    } finally {
      setSwitchingTo(null);
    }
  };

  const openAsset = (
    kind: AssetKind,
    itemId: string,
    projectId: string,
    geometryList: PartGeometryView[] = snapshot?.geometries ?? [],
  ) => {
    const id = `${kind}:${itemId}`;
    setTabs((previous) =>
      previous.some((tab) => tab.id === id)
        ? previous
        : [...previous, { id, kind, itemId, projectId }],
    );
    setActiveTabId(id);
    // Put the relevant detail dock panel (assembly editor or properties)
    // under the model viewport for the object the user just picked.
    setRightTool(preferredToolFor(kind, itemId, geometryList));
  };

  /** Switch the active work target; its detail dock follows the object kind. */
  const handleActivateTab = (tabId: string) => {
    setActiveTabId(tabId);
    const tab = tabs.find((entry) => entry.id === tabId);
    if (
      tab &&
      snapshot !== null &&
      tab.projectId === snapshot.activeProjectId
    ) {
      setRightTool(preferredToolFor(tab.kind, tab.itemId, snapshot.geometries ?? []));
    }
  };

  const handleCreateAsset = async (kind: AssetKind, name: string): Promise<boolean> => {
    if (busy || snapshot === null) {
      return false;
    }
    if (scultaBusyRef.current) {
      setAssetError("正在运行 Sculta 或导出几何，请稍候再试。");
      return false;
    }
    const currentProject = snapshot.projects.find(
      (project) => project.id === snapshot.activeProjectId,
    );
    if (!currentProject) {
      return false;
    }
    setCreatingAsset(kind);
    setAssetError(null);
    setRefreshError(null);
    setRefreshNotice(null);
    const previousIds = new Set(
      kind === "part"
        ? currentProject.parts.map((part) => part.id)
        : currentProject.assemblies.map((assembly) => assembly.id),
    );
    try {
      const next = kind === "part" ? await createPart(name) : await createAssembly(name);
      setSnapshot(next);
      const nextProject =
        next.projects.find((project) => project.id === next.activeProjectId) ?? null;
      const nextItems =
        kind === "part" ? (nextProject?.parts ?? []) : (nextProject?.assemblies ?? []);
      const created = [...nextItems]
        .reverse()
        .find((entry) => !previousIds.has(entry.id));
      if (created && nextProject) {
        if (nextProject.id !== currentProject.id) {
          resetWorkspace();
        }
        openAsset(kind, created.id, nextProject.id, next.geometries ?? []);
      }
      return true;
    } catch (error) {
      setAssetError(describeBackendError(error));
      return false;
    } finally {
      setCreatingAsset(null);
    }
  };

  /**
   * Rescan the projects root from disk. This replaces the whole snapshot with
   * its result and keeps
   * all UI state (tabs, settings) that is still valid. Tabs whose
   * entity is no longer on disk are closed with an inline notice.
   */
  const handleRefreshWorkspace = async (): Promise<boolean> => {
    if (snapshot === null || busy || refreshInFlightRef.current) {
      return false;
    }
    if (scultaBusyRef.current) {
      setRefreshError("正在运行 Sculta 或导出几何，请稍候再试。");
      return false;
    }
    if (assemblyBusyRef.current) {
      return false;
    }
    refreshInFlightRef.current = true;
    setRefreshing(true);
    setRefreshError(null);
    setRefreshNotice(null);
    try {
      const next = await refreshWorkspace();
      installWorkspaceSnapshot(next);
      return true;
    } catch (error) {
      setRefreshError(describeBackendError(error));
      return false;
    } finally {
      refreshInFlightRef.current = false;
      setRefreshing(false);
    }
  };

  /** Run one project-tree mutation and install its returned snapshot. */
  const runTreeOperation = async (
    operation: () => Promise<AppSnapshot>,
  ): Promise<string | null> => {
    if (snapshot === null || busy) {
      return "当前无法执行该操作，请稍候再试。";
    }
    if (
      scultaBusyRef.current ||
      assemblyBusyRef.current ||
      refreshInFlightRef.current
    ) {
      return "正在处理其他项目操作，请稍候再试。";
    }
    setTreeBusy(true);
    setRefreshNotice(null);
    try {
      const next = await operation();
      installWorkspaceSnapshot(next);
      return null;
    } catch (error) {
      return describeBackendError(error);
    } finally {
      setTreeBusy(false);
    }
  };

  const handleCreateFolder = (parentPath: string, name: string): Promise<string | null> =>
    runTreeOperation(() => createProjectFolder(parentPath, name));

  const handleRenameEntry = (path: string, newName: string): Promise<string | null> =>
    runTreeOperation(() => renameProjectEntry(path, newName));

  const handleDeleteEntry = (path: string): Promise<string | null> =>
    runTreeOperation(() => deleteProjectEntry(path));

  const handleRenamePart = (partId: string, name: string): Promise<string | null> =>
    runTreeOperation(() => renamePart(partId, name));

  const handleDeletePart = (partId: string): Promise<string | null> =>
    runTreeOperation(() => deletePart(partId));

  const handleRenameAssembly = (
    assemblyId: string,
    name: string,
  ): Promise<string | null> =>
    runTreeOperation(() => renameAssembly(assemblyId, name));

  const handleDeleteAssembly = (assemblyId: string): Promise<string | null> =>
    runTreeOperation(() => deleteAssembly(assemblyId));

  const handleRevealEntry = async (path: string): Promise<void> => {
    if (snapshot === null) {
      return;
    }
    try {
      await revealProjectEntry(path);
    } catch (error) {
      setRefreshError(describeBackendError(error));
    }
  };

  /** Run an undo or redo command and install the snapshot Rust returns. */
  const runHistoryCommand = useCallback(async (direction: "undo" | "redo") => {
    if (historyBusyRef.current) {
      return;
    }
    if (
      snapshot === null ||
      creatingProjectRef.current ||
      switchingTo !== null ||
      creatingAsset !== null ||
      assemblyBusyRef.current ||
      refreshInFlightRef.current ||
      scultaBusyRef.current
    ) {
      setRefreshNotice("正在处理其他工作区操作，请稍候再试。");
      return;
    }
    historyBusyRef.current = true;
    setHistoryBusy(true);
    try {
      const next = direction === "undo" ? await undoWorkspace() : await redoWorkspace();
      if (next === null || typeof next !== "object" || !Array.isArray(next.projects)) {
        throw new Error("桌面后端返回了无效的项目快照。");
      }
      setSnapshot(next);
      setRefreshNotice(direction === "undo" ? "已撤销上一步操作。" : "已重做操作。");
    } catch (error) {
      setRefreshNotice(describeBackendError(error));
    } finally {
      historyBusyRef.current = false;
      setHistoryBusy(false);
    }
  }, [snapshot, switchingTo, creatingAsset]);

  // DSH runs in another process. Every state-changing bridge call emits one
  // Tauri event, which refreshes the same snapshot path as a manual rescan so
  // the viewport, explorer and open tabs reflect DSH's edits automatically.
  // Keep the newest handler in a ref; the listener itself is mounted once.
  const refreshWorkspaceRef = useRef(handleRefreshWorkspace);
  refreshWorkspaceRef.current = handleRefreshWorkspace;
  useEffect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    let retryTimer: number | undefined;
    const refresh = () => {
      if (disposed) {
        return;
      }
      void refreshWorkspaceRef.current().then((refreshed) => {
        if (!refreshed && !disposed) {
          // A manual edit, Sculta run or refresh may be in flight; coalesce
          // DSH changes and retry after it settles.
          retryTimer = window.setTimeout(refresh, 500);
        }
      });
    };
    void listen("d2e:workspace-changed", () => {
      if (retryTimer !== undefined) {
        window.clearTimeout(retryTimer);
        retryTimer = undefined;
      }
      refresh();
    })
      .then((stop) => {
        if (disposed) {
          stop();
        } else {
          unlisten = stop;
        }
      })
      .catch(() => {
        // Browser-only preview has no Tauri event bridge; manual refresh remains.
      });
    return () => {
      disposed = true;
      if (retryTimer !== undefined) {
        window.clearTimeout(retryTimer);
      }
      unlisten?.();
    };
  }, []);

  // --------------------------------------------------------------- editor tabs

  const closeTab = (tabId: string) => {
    const index = tabs.findIndex((tab) => tab.id === tabId);
    if (index === -1) {
      return;
    }
    const remaining = tabs.filter((tab) => tab.id !== tabId);
    setTabs(remaining);
    if (activeTabId === tabId) {
      const nextActive = remaining[Math.min(index, remaining.length - 1)] ?? null;
      setActiveTabId(nextActive?.id ?? null);
      if (nextActive && snapshot !== null && nextActive.projectId === snapshot.activeProjectId) {
        setRightTool(preferredToolFor(nextActive.kind, nextActive.itemId, snapshot.geometries ?? []));
      }
    }
  };

  const closeActiveTab = () => {
    if (activeTabId !== null) {
      closeTab(activeTabId);
    }
  };

  const closeAllTabs = useCallback(() => {
    setTabs([]);
    setActiveTabId(null);
    setInstanceSelection(null);
    setConstraintDraft(null);
    setConstraintFeedback(null);
  }, []);

  // ---------------------------------------------------------- settings actions

  const openSettings = useCallback((category: SettingsCategoryId) => {
    setSettingsCategory(category);
    setDraftSettings((previous) => previous ?? settingsRef.current);
    setOpenMenu(null);
  }, []);

  const handleSettingsPreview = useCallback((next: AppSettings) => {
    setDraftSettings(next);
  }, []);

  const commitSettings = useCallback((next: AppSettings) => {
    setSettings(next);
    saveSettings(next);
  }, []);

  const handleSettingsApply = useCallback(
    (next: AppSettings) => {
      commitSettings(next);
      setDraftSettings(next);
    },
    [commitSettings],
  );

  const handleSettingsOk = useCallback(
    (next: AppSettings) => {
      commitSettings(next);
      setDraftSettings(null);
    },
    [commitSettings],
  );

  const handleSettingsCancel = useCallback(() => {
    setDraftSettings(null);
  }, []);

  const toggleViewSetting = (key: ViewSettingKey) => {
    const next: AppSettings = { ...settings, [key]: !settings[key] };
    commitSettings(next);
  };

  // ------------------------------------------------------------ chrome actions

  const handleToggleExplorer = () => {
    if (explorerVisible) {
      setCreateRequest(null);
    }
    setExplorerVisible(!explorerVisible);
  };

  const handleToggleDetails = () => {
    setDetailsVisible((visible) => !visible);
  };

  const requestCreate = (kind: CreateKind) => {
    if (busy) {
      return;
    }
    if (kind === "project") {
      // The dialog itself explains when a Sculta run blocks the actual
      // creation, so opening it never fails silently.
      setProjectError(null);
      setOpenMenu(null);
      setNewProjectOpen(true);
      return;
    }
    if (scultaBusyRef.current || activeProject === null) {
      return;
    }
    setAssetError(null);
    requestSeqRef.current += 1;
    setCreateRequest({ kind, seq: requestSeqRef.current });
    setExplorerVisible(true);
    setOpenMenu(null);
  };

  const handleConsumeCreateRequest = useCallback(() => {
    setCreateRequest(null);
  }, []);
  const dismissProjectError = useCallback(() => setProjectError(null), []);
  const dismissAssetError = useCallback(() => setAssetError(null), []);
  const dismissRefreshError = useCallback(() => setRefreshError(null), []);
  const handleCancelNewProject = useCallback(() => {
    if (creatingProjectRef.current) {
      return;
    }
    setNewProjectOpen(false);
    setProjectError(null);
  }, []);

  const handleOpenProject = useCallback(() => {
    if (busy) {
      return;
    }
    setOpenMenu(null);
    if (explorerVisible) {
      const selector = document.querySelector<HTMLSelectElement>(".project-select");
      if (selector && !selector.disabled) {
        selector.focus();
        return;
      }
    }
    setProjectError(null);
    setNewProjectOpen(true);
  }, [busy, explorerVisible]);

  const handleOpenExport = useCallback(() => {
    setOpenMenu(null);
    if (busy || scultaBusyRef.current || activeProject === null) {
      return;
    }
    setExportDialogOpen(true);
  }, [busy, activeProject]);

  const handleSelectToolByIndex = useCallback((index: 0 | 1 | 2 | 3) => {
    const toolIds: RightTool[] = ["properties", "model", "assembly", "plugins"];
    setDetailsVisible(true);
    setRightTool(toolIds[index]);
    window.requestAnimationFrame(() => {
      document.getElementById(`tool-tab-${toolIds[index]}`)?.focus();
    });
  }, []);

  /** Global shortcut dispatch; modal dialogs and text fields keep native behavior. */
  useEffect(() => {
    if (snapshot === null) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      // Modal dialogs own their own keyboard handling (Esc, Tab, Enter).
      if (draftSettings !== null || newProjectOpen || exportDialogOpen) {
        return;
      }
      const target = event.target;
      const isTextField =
        target instanceof HTMLInputElement ||
        target instanceof HTMLTextAreaElement ||
        target instanceof HTMLSelectElement ||
        (target instanceof HTMLElement && target.isContentEditable);
      const modifier = event.ctrlKey || event.metaKey;

      // Escape: close the open menu or cancel constraint picking.
      if (
        event.key === "Escape" &&
        !modifier &&
        !event.altKey &&
        !event.shiftKey
      ) {
        if (constraintDraft !== null && !isTextField) {
          event.preventDefault();
          setConstraintDraft(null);
          setConstraintFeedback(null);
          setOpenMenu(null);
          return;
        }
        return;
      }

      const accelerator = acceleratorFromEvent(event);
      if (accelerator === null) {
        return;
      }
      const action = actionForAccelerator(accelerator, settings.shortcutOverrides);
      if (action === null) {
        return;
      }
      // Text fields keep native copy/undo/typing behavior. Only the settings
      // shortcut is allowed to fire while a field is focused.
      if (isTextField && action !== "settings") {
        return;
      }
      event.preventDefault();
      switch (action) {
        case "settings":
          setOpenMenu(null);
          setDraftSettings((previous) => previous ?? settingsRef.current);
          break;
        case "save":
          setOpenMenu(null);
          void handleRefreshWorkspace();
          break;
        case "undo":
          setOpenMenu(null);
          void runHistoryCommand("undo");
          break;
        case "redo":
          setOpenMenu(null);
          void runHistoryCommand("redo");
          break;
        case "newProject":
          requestCreate("project");
          break;
        case "openProject":
          handleOpenProject();
          break;
        case "newPart":
          requestCreate("part");
          break;
        case "newAssembly":
          requestCreate("assembly");
          break;
        case "closeTab":
          closeActiveTab();
          break;
        case "toolProperties":
          setOpenMenu(null);
          handleSelectToolByIndex(0);
          break;
        case "toolModel":
          setOpenMenu(null);
          handleSelectToolByIndex(1);
          break;
        case "toolAssembly":
          setOpenMenu(null);
          handleSelectToolByIndex(2);
          break;
        case "toolPlugins":
          setOpenMenu(null);
          handleSelectToolByIndex(3);
          break;
        case "hideSelected": {
          setOpenMenu(null);
          const instanceId = selectedInstanceRef.current;
          if (instanceId === null || activeTabId === null) {
            break;
          }
          const hiddenIds =
            hiddenInstancesByTab[activeTabId] ?? EMPTY_HIDDEN_INSTANCES;
          if (!hiddenIds.includes(instanceId)) {
            updateActiveHiddenInstances([...hiddenIds, instanceId]);
          }
          break;
        }
        case "showHidden":
          setOpenMenu(null);
          updateActiveHiddenInstances([]);
          break;
        case "viewFit":
          setOpenMenu(null);
          viewportControllerRef.current?.execute({ type: "fitAll" });
          break;
        case "viewFocusSelected":
          setOpenMenu(null);
          viewportControllerRef.current?.execute({ type: "focusSelected" });
          break;
        case "viewIsometric":
          setOpenMenu(null);
          viewportControllerRef.current?.execute({
            type: "preset",
            preset: "isometric",
          });
          break;
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => {
      window.removeEventListener("keydown", handleKeyDown);
    };
  }, [
    snapshot,
    draftSettings,
    newProjectOpen,
    exportDialogOpen,
    openMenu,
    constraintDraft,
    settings.shortcutOverrides,
    handleRefreshWorkspace,
    runHistoryCommand,
    requestCreate,
    handleOpenProject,
    closeActiveTab,
    handleSelectToolByIndex,
    activeTabId,
    hiddenInstancesByTab,
    updateActiveHiddenInstances,
  ]);

  const retryBootstrap = () => {
    setBooting(true);
    setLoadError(null);
    setReloadToken((token) => token + 1);
  };

  // ---------------------------------------------------- startup / error screens

  if (snapshot === null) {
    return booting ? (
      <StartupLoading />
    ) : (
      <StartupError
        message={loadError ?? "无法读取工作台状态，请重试。"}
        onRetry={retryBootstrap}
      />
    );
  }

  // ------------------------------------------------------ derived view of tabs

  const activeTab = tabs.find((tab) => tab.id === activeTabId) ?? null;
  const parts = activeProject?.parts ?? [];
  const assemblies = activeProject?.assemblies ?? [];
  // Snapshots from hosts that predate the Sculta contract may omit the field.
  const geometries = snapshot.geometries ?? [];

  let activeItem: SelectedItemInfo | null = null;
  if (activeTab && activeProject && activeTab.projectId === activeProject.id) {
    if (activeTab.kind === "part") {
      const part = parts.find((entry) => entry.id === activeTab.itemId);
      if (part) {
        activeItem = {
          kind: "part",
          id: part.id,
          name: part.name,
          description: part.description,
          assembly: null,
        };
      }
    } else {
      const assembly = assemblies.find((entry) => entry.id === activeTab.itemId);
      if (assembly) {
        activeItem = {
          kind: "assembly",
          id: assembly.id,
          name: assembly.name,
          description: assembly.description,
          assembly,
        };
      }
    }
  }

  // Only honour the stored selection while it still belongs to the visible
  // assembly tab; the effect above then drops the stale value from state.
  const activeAssembly =
    activeItem !== null && activeItem.kind === "assembly" ? activeItem.assembly : null;
  const constraintPickOnTab =
    constraintDraft !== null &&
    activeTab !== null &&
    constraintDraft.tabId === activeTab.id &&
    activeAssembly !== null
      ? constraintDraft.draft
      : null;
  const selectedInstanceId =
    activeTab !== null &&
    activeAssembly !== null &&
    instanceSelection !== null &&
    instanceSelection.tabId === activeTab.id &&
    activeAssembly.instances.some((instance) => instance.id === instanceSelection.instanceId)
      ? instanceSelection.instanceId
      : null;
  const activeHiddenInstanceIds =
    activeTab !== null && activeAssembly !== null
      ? (hiddenInstancesByTab[activeTab.id] ?? EMPTY_HIDDEN_INSTANCES)
      : EMPTY_HIDDEN_INSTANCES;
  selectedInstanceRef.current = selectedInstanceId;

  const openTabViews: OpenTabView[] = tabs.map((tab) => {
    if (activeProject && tab.projectId === activeProject.id) {
      if (tab.kind === "part") {
        const part = parts.find((entry) => entry.id === tab.itemId);
        if (part) {
          return { id: tab.id, kind: tab.kind, name: part.name, exists: true };
        }
      } else {
        const assembly = assemblies.find((entry) => entry.id === tab.itemId);
        if (assembly) {
          return { id: tab.id, kind: tab.kind, name: assembly.name, exists: true };
        }
      }
    }
    return { id: tab.id, kind: tab.kind, name: "不可用的文件", exists: false };
  });

  const activeGeometry =
    activeItem?.kind === "part"
      ? (geometries.find((entry) => entry.partId === activeItem.id) ?? null)
      : null;
  const activePartForExport =
    activeItem?.kind === "part"
      ? (parts.find((entry) => entry.id === activeItem.id) ?? null)
      : null;
  const assemblyRealGeometryCount =
    activeItem?.kind === "assembly" && activeItem.assembly !== null
      ? activeItem.assembly.instances.filter((instance) =>
          geometries.some((entry) => entry.partId === instance.partId),
        ).length
      : 0;
  const activeGeometryStatus =
    activeItem === null
      ? null
      : activeItem.kind === "part"
        ? activeGeometry !== null
          ? "Sculta 真实几何"
          : "占位预览"
        : assemblyRealGeometryCount > 0
          ? `${assemblyRealGeometryCount} 个真实实例`
          : "占位预览";

  return (
    <div className="app-shell">
      <TopChrome
        openMenu={openMenu}
        onOpenMenu={setOpenMenu}
        projectName={activeProject ? activeProject.name : null}
        busy={busy}
        canCreateAsset={activeProject !== null}
        canExport={activeProject !== null}
        canCloseTab={activeTab !== null}
        explorerVisible={explorerVisible}
        detailsVisible={detailsVisible}
        settings={settings}
        onCreate={requestCreate}
        onUndo={() => void runHistoryCommand("undo")}
        onRedo={() => void runHistoryCommand("redo")}
        onRefresh={() => void handleRefreshWorkspace()}
        onOpenExport={handleOpenExport}
        onOpenProject={handleOpenProject}
        onCloseActiveTab={closeActiveTab}
        onToggleView={toggleViewSetting}
        onToggleExplorer={handleToggleExplorer}
        onToggleDetails={handleToggleDetails}
        onSelectTool={handleSelectToolByIndex}
        onOpenSettings={openSettings}
      />

      <div className="workbench">
        {explorerVisible ? (
          <div className="explorer-sidebar">
            <Explorer
              snapshot={snapshot}
              busy={busy}
              changingRoot={changingRoot}
              refreshing={refreshing}
              switchingTo={switchingTo}
              creatingAsset={creatingAsset}
        switchError={switchError}
        assetError={assetError}
        refreshError={refreshError}
        refreshNotice={refreshNotice}
              createRequest={createRequest}
              activeTab={activeTab}
              onConsumeCreateRequest={handleConsumeCreateRequest}
              onOpenAsset={(kind, itemId) => {
                if (activeProject) {
                  openAsset(kind, itemId, activeProject.id);
                }
              }}
              onRefresh={handleRefreshWorkspace}
              onChangeProjectsRoot={handleChangeProjectsRoot}
              onOpenNewProject={() => requestCreate("project")}
              onSwitchProject={handleSwitchProject}
              onCreateAsset={handleCreateAsset}
              onCreateFolder={handleCreateFolder}
              onRenameEntry={handleRenameEntry}
              onDeleteEntry={handleDeleteEntry}
              onRenamePart={handleRenamePart}
              onDeletePart={handleDeletePart}
              onRenameAssembly={handleRenameAssembly}
              onDeleteAssembly={handleDeleteAssembly}
              onRevealEntry={handleRevealEntry}
              onNotify={setRefreshNotice}
              onDismissAssetError={dismissAssetError}
              onDismissRefreshError={dismissRefreshError}
            />
          </div>
        ) : null}

        <VerificationPane
          parts={parts}
          plugins={snapshot.plugins}
          geometries={geometries}
          projectId={activeProject ? activeProject.id : null}
          sculta={scultaHandlers}
          tabs={openTabViews}
          activeTabId={activeTabId}
          activeItem={activeItem}
          selectedInstanceId={selectedInstanceId}
          hiddenInstanceIds={activeHiddenInstanceIds}
          assemblyBusy={assemblyBusy}
          viewportControllerRef={viewportControllerRef}
          settings={effectiveSettings}
          tone={resolvedTheme}
          tool={rightTool}
          detailsVisible={detailsVisible}
          onSelectTool={setRightTool}
          onToggleDetails={handleToggleDetails}
          onToggleView={toggleViewSetting}
          onActivateTab={handleActivateTab}
          onCloseTab={closeTab}
          onSelectInstance={selectInstance}
          onHiddenInstanceIdsChange={updateActiveHiddenInstances}
          onCommitTransform={commitInstanceTransform}
          runAssemblyMutation={runAssemblyMutation}
          constraintPick={constraintPickOnTab}
          constraintFeedback={
            constraintDraft?.tabId === activeTabId ? constraintFeedback : null
          }
          onStartConstraintPick={(kind: ConstraintKind) => {
            const offset = parseFiniteNumber(constraintOffsetText);
            if (offset === null) {
              setConstraintFeedback("请输入有效的偏移数值。");
              return;
            }
            if (activeTab === null || activeAssembly === null) {
              return;
            }
            if (activeAssembly.instances.length < 2) {
              setConstraintFeedback("至少需要两个实例才能添加约束。");
              return;
            }
            setConstraintFeedback(null);
            setConstraintDraft({
              tabId: activeTab.id,
              draft: { kind, a: null, offset, assemblyId: activeAssembly.id },
            });
          }}
          onPickAnchor={handlePickAnchor}
          onCancelConstraintPick={cancelConstraintPick}
        />
      </div>

      <footer className="statusbar" aria-label="状态栏">
        <div className="status-group status-group--left">
          {activeProject ? (
            <>
              <span className="status-item status-item--truncate" title={`当前项目：${activeProject.name}`}>
                <FolderIcon aria-hidden="true" />
                <span className="status-text">{activeProject.name}</span>
              </span>
            </>
          ) : null}
        </div>
        <div className="status-group status-group--right">
          <span
            className={`status-item dsh-status${dshStatus.connected ? " is-connected" : " is-offline"}`}
            role="status"
            aria-live="polite"
            title={`DSH 插件 · 最近心跳：${formatDshLastSeen(dshStatus.lastSeenAgoMs)}`}
          >
            <span
              className={`live-dot${dshStatus.connected ? "" : " is-offline"}`}
              aria-hidden="true"
            />
            {dshStatus.connected ? "DSH 在线" : "DSH 离线"}
          </span>
          {activeItem ? (
            <>
              <span className="status-item status-item--truncate" title={activeGeometryStatus ?? undefined}>
                {activeGeometryStatus}
              </span>
            </>
          ) : null}
          <span className="status-item" title={`${snapshot.app.name} v${snapshot.app.version}`}>
            v{snapshot.app.version}
          </span>
        </div>
      </footer>

      {draftSettings !== null ? (
        <SettingsDialog
          draft={draftSettings}
          applied={settings}
          category={settingsCategory}
          app={snapshot.app}
          plugins={snapshot.plugins}
          tabCount={tabs.length}
          onSelectCategory={setSettingsCategory}
          onPreview={handleSettingsPreview}
          onApply={handleSettingsApply}
          onOk={handleSettingsOk}
          onCancel={handleSettingsCancel}
          onCloseAllTabs={closeAllTabs}
        />
      ) : null}

      {newProjectOpen ? (
        <NewProjectDialog
          projectsRoot={snapshot.projectsRoot}
          busy={busy}
          creating={creatingProject}
          error={projectError}
          onDismissError={dismissProjectError}
          onCancel={handleCancelNewProject}
          onCreate={handleCreateProject}
        />
      ) : null}

      {exportDialogOpen && activeProject !== null ? (
        <ExportDialog
          project={activeProject}
          geometries={geometries}
          activePart={activePartForExport}
          activePartGeometry={activeGeometry}
          busy={busy || refreshing}
          onCancel={() => setExportDialogOpen(false)}
          onExportPart={exportGeometryForPart}
          onExportProject={exportProjectForDialog}
        />
      ) : null}
    </div>
  );
}

function StartupLoading() {
  return (
    <div className="startup-screen" role="status" aria-live="polite">
      <div className="boot-scene" aria-hidden="true">
        <div className="boot-halo" />
        <div className="boot-orbit boot-orbit--a" />
        <div className="boot-orbit boot-orbit--b" />
        <div className="boot-core">
          <BrandMark />
        </div>
        <div className="boot-ring boot-ring--outer" />
        <div className="boot-ring boot-ring--inner" />
      </div>
      <div className="boot-wordmark">
        <span className="boot-name">3D2EVERYTHING</span>
        <span className="boot-track">
          <span className="boot-track-fill" />
        </span>
      </div>
    </div>
  );
}

function StartupError({ message, onRetry }: { message: string; onRetry: () => void }) {
  return (
    <div className="startup-screen">
      <div className="startup-box" role="alert">
        <div className="startup-brand">
          <span className="startup-glyph" aria-hidden="true">
            <BrandMark />
          </span>
          <div>
            <p className="startup-name">3D2Everything</p>
            <p className="startup-sub">桌面工作台</p>
          </div>
        </div>
        <div className="startup-error-title">
          <AlertIcon aria-hidden="true" />
          <h1>无法连接桌面后端</h1>
        </div>
        <p className="startup-copy">{message}</p>
        <div className="startup-actions">
          <button type="button" className="primary-button" onClick={onRetry}>
            <RefreshIcon aria-hidden="true" />
            重试
          </button>
        </div>
        <p className="startup-hint">请通过 Tauri 桌面窗口运行：pnpm desktop:dev</p>
      </div>
    </div>
  );
}
