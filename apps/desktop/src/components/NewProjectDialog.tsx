import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import { describeBackendError, pickProjectsRoot } from "../lib/backend";
import type { ProjectTemplate } from "../lib/types";
import {
  AlertIcon,
  AssemblyIcon,
  BrandMark,
  CheckIcon,
  CloseIcon,
  FolderIcon,
  SearchIcon,
  TemplateIcon,
} from "./icons";

interface NewProjectDialogProps {
  /** Current projects root reported by the backend snapshot. */
  projectsRoot: string;
  /** True while any workbench operation is in flight. */
  busy: boolean;
  /** True while the project is being created. */
  creating: boolean;
  /** Backend error from the last creation attempt. */
  error: string | null;
  onDismissError: () => void;
  onCancel: () => void;
  /**
   * Creates the project. Resolves to true when the parent installed the new
   * snapshot and closed the dialog, or to false on failure (the user-facing
   * message then arrives through `error`).
   */
  onCreate: (
    name: string,
    template: ProjectTemplate,
    openExample: boolean,
    projectsRoot: string,
  ) => Promise<boolean>;
}

type TemplateGroupId = "blank" | "sample";

interface TemplateMeta {
  id: ProjectTemplate;
  group: TemplateGroupId;
  label: string;
  description: string;
  keywords: string;
  icon: ReactNode;
  summary: string;
  stats: Array<{ value: string; unit: string }>;
}

const TEMPLATE_GROUPS: Array<{ id: TemplateGroupId; label: string }> = [
  { id: "blank", label: "空白" },
  { id: "sample", label: "示例" },
];

const TEMPLATES: TemplateMeta[] = [
  {
    id: "empty",
    group: "blank",
    label: "空白项目",
    description: "从空白骨架开始，不含零件与装配体。",
    keywords: "空白 空项目 骨架 从零 empty blank project",
    icon: <TemplateIcon aria-hidden="true" />,
    summary:
      "创建一个空项目骨架。创建后可在资源管理器中新建零件与装配体，或运行 Sculta 生成几何。",
    stats: [],
  },
  {
    id: "sampleAssembly",
    group: "sample",
    label: "示例装配",
    description: "「遥控车底盘」示例：5 个零件、1 个装配体与 1 个约束。",
    keywords: "示例 装配 遥控车 底盘 零件 约束 sample assembly",
    icon: <AssemblyIcon aria-hidden="true" />,
    summary:
      "内置「遥控车底盘」示例：5 个零件装配为 1 个底盘总成，并带有 1 个装配约束，创建后即可查看装配效果。",
    stats: [
      { value: "5", unit: "个零件" },
      { value: "1", unit: "个装配体" },
      { value: "1", unit: "个约束" },
    ],
  },
];

const TITLE_ID = "new-project-title";
const MAIN_DESC_ID = "new-project-main-desc";
const NAME_INPUT_ID = "new-project-name";
const NAME_ERROR_ID = "new-project-name-error";
const LOCATION_INPUT_ID = "new-project-location";
const LOCATION_HELP_ID = "new-project-location-help";
const LOCATION_ERROR_ID = "new-project-location-error";
const PATH_PREVIEW_ID = "new-project-path-preview";
const SEARCH_INPUT_ID = "new-project-template-search";
const ERROR_ID = "new-project-error";

function templateButtonId(id: ProjectTemplate): string {
  return `new-project-template-${id}`;
}

/**
 * Display path prefix for the project folder. This only formats the preview
 * and never touches the filesystem. The separator style follows the root the
 * user selected (or the backend reported).
 */
function displayPathPrefix(root: string): string {
  const trimmed = root.trim();
  if (trimmed === "") {
    return "";
  }
  if (/[\\/]$/.test(trimmed)) {
    return trimmed;
  }
  const separator =
    trimmed.lastIndexOf("/") > trimmed.lastIndexOf("\\") ? "/" : "\\";
  return `${trimmed}${separator}`;
}

/**
 * IDE-style New Project dialog: searchable template list on the left, project
 * details on the right, footer actions. Creation is owned by App; this
 * component validates the name and location and reports the chosen template
 * and projects root.
 */
export default function NewProjectDialog({
  projectsRoot,
  busy,
  creating,
  error,
  onDismissError,
  onCancel,
  onCreate,
}: NewProjectDialogProps) {
  const [query, setQuery] = useState("");
  const [selectedTemplateId, setSelectedTemplateId] =
    useState<ProjectTemplate>("empty");
  const [name, setName] = useState("");
  const [location, setLocation] = useState(projectsRoot.trim());
  const [locationError, setLocationError] = useState<string | null>(null);
  const [browsing, setBrowsing] = useState(false);
  const [openExample, setOpenExample] = useState(true);
  const [localError, setLocalError] = useState<string | null>(null);

  const dialogRef = useRef<HTMLDivElement>(null);
  const nameRef = useRef<HTMLInputElement>(null);
  const locationRef = useRef<HTMLInputElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const submitLockRef = useRef(false);

  const disabled = busy || creating || browsing;

  // The focus trap and key handlers are installed once; refs keep them
  // reading the latest props without re-running focus restoration.
  const onCancelRef = useRef(onCancel);
  onCancelRef.current = onCancel;
  const disabledRef = useRef(disabled);
  disabledRef.current = disabled;

  const normalizedQuery = query.trim().toLowerCase();
  const visibleTemplates = useMemo(() => {
    if (normalizedQuery === "") {
      return TEMPLATES;
    }
    const tokens = normalizedQuery.split(/\s+/).filter(Boolean);
    return TEMPLATES.filter((template) => {
      const haystack = `${template.label} ${template.description} ${template.keywords}`.toLowerCase();
      return tokens.every((token) => haystack.includes(token));
    });
  }, [normalizedQuery]);

  const selectedTemplate =
    TEMPLATES.find((template) => template.id === selectedTemplateId) ?? TEMPLATES[0];

  // Keep the selection inside the filtered results.
  useEffect(() => {
    if (visibleTemplates.length === 0) {
      return;
    }
    if (visibleTemplates.some((template) => template.id === selectedTemplateId)) {
      return;
    }
    setSelectedTemplateId(visibleTemplates[0].id);
  }, [visibleTemplates, selectedTemplateId]);

  // Initial focus (Name), Tab trap, Esc-to-cancel and focus restoration.
  useEffect(() => {
    const previousFocus =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    nameRef.current?.focus();

    const getFocusable = (): HTMLElement[] => {
      const root = dialogRef.current;
      if (!root) {
        return [];
      }
      return Array.from(
        root.querySelectorAll<HTMLElement>(
          'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [href], [tabindex]:not([tabindex="-1"])',
        ),
      ).filter((element) => element.tabIndex !== -1 && element.getClientRects().length > 0);
    };

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (!disabledRef.current) {
          onCancelRef.current();
        }
        return;
      }
      if (event.key !== "Tab") {
        return;
      }
      const focusable = getFocusable();
      if (focusable.length === 0) {
        // Every control is disabled while creating: keep focus on the dialog.
        event.preventDefault();
        dialogRef.current?.focus();
        return;
      }
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      const inside = active !== null && dialogRef.current?.contains(active) === true;
      const index = active === null ? -1 : focusable.indexOf(active);
      if (event.shiftKey) {
        if (!inside || index <= 0) {
          event.preventDefault();
          last.focus();
        }
      } else if (!inside || index === -1 || active === last) {
        event.preventDefault();
        first.focus();
      }
    };

    document.addEventListener("keydown", handleKeyDown, true);
    return () => {
      document.removeEventListener("keydown", handleKeyDown, true);
      if (previousFocus !== null && previousFocus.isConnected) {
        previousFocus.focus();
      }
    };
  }, []);

  const trimmedName = name.trim();
  const trimmedLocation = location.trim();
  const hasProjectsRoot = trimmedLocation !== "";
  const pathPrefix = displayPathPrefix(trimmedLocation);
  const locationDisplay = hasProjectsRoot ? trimmedLocation : "（尚未选择项目位置）";
  const locationChanged =
    trimmedLocation.replace(/[\\/]+$/, "").toLowerCase() !==
    projectsRoot.trim().replace(/[\\/]+$/, "").toLowerCase();
  const previewTitle = hasProjectsRoot
    ? `${pathPrefix}${trimmedName !== "" ? trimmedName : "项目名称"}`
    : undefined;
  const nameDescribedBy =
    [localError !== null ? NAME_ERROR_ID : null, error !== null ? ERROR_ID : null]
      .filter((value): value is string => value !== null)
      .join(" ") || undefined;
  const locationDescribedBy =
    [PATH_PREVIEW_ID, LOCATION_HELP_ID, locationError !== null ? LOCATION_ERROR_ID : null]
      .filter((value): value is string => value !== null)
      .join(" ");

  const selectTemplate = (id: ProjectTemplate) => {
    setSelectedTemplateId(id);
    if (error !== null) {
      onDismissError();
    }
  };

  const clearSearch = () => {
    setQuery("");
    window.requestAnimationFrame(() => searchRef.current?.focus());
  };

  const handleBrowse = async () => {
    if (disabled) {
      return;
    }
    setBrowsing(true);
    setLocationError(null);
    if (error !== null) {
      onDismissError();
    }
    try {
      const picked = await pickProjectsRoot(trimmedLocation || projectsRoot.trim());
      if (picked !== null) {
        setLocation(picked);
        window.requestAnimationFrame(() => locationRef.current?.focus());
      }
    } catch (browseError) {
      setLocationError(describeBackendError(browseError));
    } finally {
      setBrowsing(false);
    }
  };

  const handleTemplateKeyDown = (
    event: ReactKeyboardEvent<HTMLButtonElement>,
    currentId: ProjectTemplate,
  ) => {
    if (visibleTemplates.length === 0) {
      return;
    }
    const currentIndex = Math.max(
      0,
      visibleTemplates.findIndex((template) => template.id === currentId),
    );
    let nextIndex: number | null = null;
    if (event.key === "ArrowDown") {
      nextIndex = (currentIndex + 1) % visibleTemplates.length;
    } else if (event.key === "ArrowUp") {
      nextIndex = (currentIndex - 1 + visibleTemplates.length) % visibleTemplates.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = visibleTemplates.length - 1;
    }
    if (nextIndex === null) {
      return;
    }
    event.preventDefault();
    const next = visibleTemplates[nextIndex];
    selectTemplate(next.id);
    window.requestAnimationFrame(() => {
      document.getElementById(templateButtonId(next.id))?.focus();
    });
  };

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (disabled || submitLockRef.current) {
      return;
    }
    const trimmed = name.trim();
    if (trimmed === "") {
      setLocalError("请输入项目名称。");
      nameRef.current?.focus();
      return;
    }
    if (trimmedLocation === "") {
      setLocationError("请选择或输入项目位置。");
      locationRef.current?.focus();
      return;
    }
    setLocalError(null);
    setLocationError(null);
    submitLockRef.current = true;
    try {
      await onCreate(
        trimmed,
        selectedTemplateId,
        selectedTemplateId === "sampleAssembly" && openExample,
        trimmedLocation,
      );
    } finally {
      submitLockRef.current = false;
    }
  };

  return (
    <div
      className="dialog-layer"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !disabled) {
          onCancelRef.current();
        }
      }}
    >
      <div
        ref={dialogRef}
        className="new-project-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={TITLE_ID}
        aria-describedby={MAIN_DESC_ID}
        aria-busy={creating || undefined}
        tabIndex={-1}
      >
        <header className="new-project-header">
          <div className="new-project-heading">
            <BrandMark className="new-project-heading-icon" aria-hidden="true" />
            <h2 id={TITLE_ID} className="new-project-title">
              新建项目
            </h2>
            <span className="new-project-heading-app">3D2Everything</span>
          </div>
          <button
            type="button"
            className="icon-button new-project-close"
            aria-label="关闭新建项目对话框"
            title="关闭（Esc）"
            disabled={disabled}
            onClick={onCancel}
          >
            <CloseIcon aria-hidden="true" />
          </button>
        </header>

        <form
          className="new-project-form"
          aria-label="创建新项目"
          onSubmit={handleSubmit}
          noValidate
        >
          <div className="new-project-body">
            <aside className="new-project-nav" aria-label="项目模板">
              <div className="new-project-nav-head">
                <h3 className="new-project-nav-title">模板</h3>
              </div>
              <div className="new-project-search">
                <div className="search-field">
                  <SearchIcon className="search-icon" aria-hidden="true" />
                  <input
                    ref={searchRef}
                    id={SEARCH_INPUT_ID}
                    className="search-input"
                    type="text"
                    role="searchbox"
                    aria-label="搜索模板"
                    placeholder="搜索模板…"
                    value={query}
                    onChange={(event) => setQuery(event.target.value)}
                    autoComplete="off"
                    spellCheck={false}
                    disabled={disabled}
                  />
                  {query !== "" ? (
                    <button
                      type="button"
                      className="search-clear"
                      aria-label="清除模板搜索"
                      title="清除搜索"
                      disabled={disabled}
                      onClick={clearSearch}
                    >
                      <CloseIcon aria-hidden="true" />
                    </button>
                  ) : null}
                </div>
              </div>

              <div className="new-project-templates">
                {visibleTemplates.length === 0 ? (
                  <div className="new-project-templates-empty" role="status">
                    <SearchIcon aria-hidden="true" />
                    <strong>没有匹配的模板</strong>
                    <p>没有与“{query.trim()}”匹配的模板，试试“空白”或“示例”。</p>
                    <button
                      type="button"
                      className="secondary-button"
                      disabled={disabled}
                      onClick={clearSearch}
                    >
                      清除搜索
                    </button>
                  </div>
                ) : (
                  TEMPLATE_GROUPS.map((group) => {
                    const groupTemplates = visibleTemplates.filter(
                      (template) => template.group === group.id,
                    );
                    if (groupTemplates.length === 0) {
                      return null;
                    }
                    const headingId = `new-project-group-${group.id}`;
                    return (
                      <div
                        key={group.id}
                        className="new-project-group"
                        role="group"
                        aria-labelledby={headingId}
                      >
                        <h4 id={headingId} className="new-project-group-title">
                          {group.label}
                        </h4>
                        {groupTemplates.map((template) => {
                          const selected = template.id === selectedTemplateId;
                          return (
                            <button
                              key={template.id}
                              id={templateButtonId(template.id)}
                              type="button"
                              className={`new-project-template${selected ? " is-selected" : ""}`}
                              aria-pressed={selected}
                              disabled={disabled}
                              onClick={() => selectTemplate(template.id)}
                              onKeyDown={(event) => handleTemplateKeyDown(event, template.id)}
                            >
                              <span className="new-project-template-icon" aria-hidden="true">
                                {template.icon}
                              </span>
                              <span className="new-project-template-copy">
                                <span className="new-project-template-label">
                                  {template.label}
                                </span>
                                <span className="new-project-template-desc">
                                  {template.description}
                                </span>
                              </span>
                              {selected ? (
                                <CheckIcon
                                  className="new-project-template-check"
                                  aria-hidden="true"
                                />
                              ) : null}
                            </button>
                          );
                        })}
                      </div>
                    );
                  })
                )}
              </div>

              <div className="new-project-nav-foot">
                {normalizedQuery === ""
                  ? `共 ${TEMPLATES.length} 个模板`
                  : `找到 ${visibleTemplates.length} 个模板`}
              </div>
            </aside>

            <section className="new-project-main" aria-label="项目详情">
              <header className="new-project-main-head">
                <h3 className="new-project-main-title">创建新项目</h3>
                <p className="new-project-main-desc" id={MAIN_DESC_ID}>
                  从左侧选择模板，填写项目名称后创建。
                </p>
              </header>

              <div className="new-project-field">
                <label className="new-project-label" htmlFor={NAME_INPUT_ID}>
                  名称
                </label>
                <input
                  ref={nameRef}
                  id={NAME_INPUT_ID}
                  className="new-project-input"
                  type="text"
                  value={name}
                  placeholder="例如：遥控车底盘"
                  autoComplete="off"
                  spellCheck={false}
                  disabled={disabled}
                  aria-invalid={localError !== null ? true : undefined}
                  aria-describedby={nameDescribedBy}
                  onChange={(event) => {
                    setName(event.target.value);
                    if (localError !== null) {
                      setLocalError(null);
                    }
                    if (error !== null) {
                      onDismissError();
                    }
                  }}
                />
                {localError !== null ? (
                  <p id={NAME_ERROR_ID} className="new-project-field-error" role="alert">
                    <AlertIcon aria-hidden="true" />
                    <span>{localError}</span>
                  </p>
                ) : null}
              </div>

              <div className="new-project-field">
                <label className="new-project-label" htmlFor={LOCATION_INPUT_ID}>
                  保存位置
                </label>
                <div className="new-project-location">
                  <FolderIcon className="new-project-location-icon" aria-hidden="true" />
                  <input
                    ref={locationRef}
                    id={LOCATION_INPUT_ID}
                    className="new-project-input new-project-location-input"
                    type="text"
                    value={location}
                    placeholder="选择或输入项目根目录的绝对路径"
                    autoComplete="off"
                    spellCheck={false}
                    disabled={disabled}
                    aria-invalid={locationError !== null ? true : undefined}
                    aria-describedby={locationDescribedBy}
                    title={locationDisplay}
                    onChange={(event) => {
                      setLocation(event.target.value);
                      if (locationError !== null) {
                        setLocationError(null);
                      }
                      if (error !== null) {
                        onDismissError();
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="secondary-button new-project-browse"
                    disabled={disabled}
                    onClick={() => {
                      void handleBrowse();
                    }}
                  >
                    {browsing ? <span className="mini-spinner" aria-hidden="true" /> : null}
                    {browsing ? "选择中…" : "浏览…"}
                  </button>
                </div>
                <p className="new-project-path" id={PATH_PREVIEW_ID}>
                  <span className="new-project-path-label">项目将创建在：</span>
                  <code className="new-project-path-value" title={previewTitle}>
                    {pathPrefix}
                    {trimmedName !== "" ? (
                      trimmedName
                    ) : (
                      <span className="new-project-path-placeholder">项目名称</span>
                    )}
                  </code>
                </p>
                <p className="new-project-location-help" id={LOCATION_HELP_ID}>
                  该文件夹作为项目根目录。选择其他位置后，项目列表会切换到那里；原位置的文件不会被移动或删除。
                </p>
                {locationError !== null ? (
                  <p id={LOCATION_ERROR_ID} className="new-project-field-error" role="alert">
                    <AlertIcon aria-hidden="true" />
                    <span>{locationError}</span>
                  </p>
                ) : null}
              </div>

              <div className="new-project-summary">
                <div className="new-project-summary-head">
                  <span className="new-project-summary-icon" aria-hidden="true">
                    {selectedTemplate.icon}
                  </span>
                  <div className="new-project-summary-heading">
                    <span className="new-project-summary-kicker">已选模板</span>
                    <span className="new-project-summary-name">{selectedTemplate.label}</span>
                  </div>
                </div>
                <p className="new-project-summary-desc">{selectedTemplate.summary}</p>
                {selectedTemplate.stats.length > 0 ? (
                  <ul className="new-project-summary-stats" aria-label="模板内容">
                    {selectedTemplate.stats.map((stat) => (
                      <li key={stat.unit} className="new-project-stat">
                        <strong>{stat.value}</strong>
                        <span>{stat.unit}</span>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="new-project-summary-empty">空白骨架，不含零件、装配体或约束。</p>
                )}
              </div>

              {selectedTemplateId === "sampleAssembly" ? (
                <label className={`new-project-check${disabled ? " is-disabled" : ""}`}>
                  <input
                    type="checkbox"
                    checked={openExample}
                    disabled={disabled}
                    onChange={(event) => setOpenExample(event.target.checked)}
                  />
                  <span className="new-project-check-box" aria-hidden="true">
                    <CheckIcon aria-hidden="true" />
                  </span>
                  <span className="new-project-check-copy">
                    <span className="new-project-check-label">创建后打开示例装配</span>
                    <span className="new-project-check-desc">
                      自动打开新项目中名为「底盘总成」的装配体标签页。
                    </span>
                  </span>
                </label>
              ) : null}

              {error !== null ? (
                <div className="new-project-error" id={ERROR_ID} role="alert">
                  <AlertIcon aria-hidden="true" />
                  <span>{error}</span>
                </div>
              ) : null}
            </section>
          </div>

          <footer className="new-project-footer">
            <span className="new-project-footer-hint" aria-live="polite">
              {creating
                ? "正在创建项目，请稍候…"
                : !hasProjectsRoot
                  ? "请选择项目位置"
                  : locationChanged
                    ? "创建后将切换到所选项目位置"
                    : "项目将保存在当前项目根目录"}
            </span>
            <div className="new-project-footer-actions">
              <button
                type="button"
                className="secondary-button"
                disabled={disabled}
                onClick={onCancel}
              >
                取消
              </button>
              <button
                type="submit"
                className="primary-button"
                disabled={disabled}
                aria-busy={creating || undefined}
              >
                {creating ? (
                  <>
                    <span className="mini-spinner" aria-hidden="true" />
                    正在创建…
                  </>
                ) : (
                  "创建项目"
                )}
              </button>
            </div>
          </footer>
        </form>
      </div>
    </div>
  );
}
