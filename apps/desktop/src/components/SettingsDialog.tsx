import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import {
  DEFAULT_SETTINGS,
  SETTINGS_STORAGE_KEY,
  settingsEqual,
  type AppSettings,
  type DensityPreference,
  type ThemePreference,
} from "../lib/settings";
import type { AppInfo, RegisteredPlugin } from "../lib/types";
import type { SettingsCategoryId } from "../lib/workbench";
import {
  SHORTCUT_ACTIONS,
  acceleratorFromEvent,
  bindingFor,
  conflictingShortcutAction,
  isModifierKey,
  setShortcutOverride,
  shortcutTokens,
  type ShortcutActionId,
} from "../lib/shortcuts";
import { PluginSnapshotList } from "./DetailDock";
import {
  BrandMark,
  ChevronRightIcon,
  CloseIcon,
  CubeIcon,
  InfoIcon,
  LayoutIcon,
  PaletteIcon,
  PluginIcon,
  RefreshIcon,
  SearchIcon,
  SettingsIcon,
} from "./icons";

interface SettingsDialogProps {
  draft: AppSettings;
  applied: AppSettings;
  category: SettingsCategoryId;
  app: AppInfo;
  plugins: RegisteredPlugin[];
  tabCount: number;
  onSelectCategory: (category: SettingsCategoryId) => void;
  onPreview: (next: AppSettings) => void;
  onApply: (next: AppSettings) => void;
  onOk: (next: AppSettings) => void;
  onCancel: () => void;
  onCloseAllTabs: () => void;
}

interface CategoryMeta {
  id: SettingsCategoryId;
  label: string;
  icon: ReactNode;
  description: string;
  keywords: string;
  entries: string[];
}

const CATEGORY_META: CategoryMeta[] = [
  {
    id: "appearance",
    label: "外观与行为",
    icon: <PaletteIcon aria-hidden="true" />,
    description: "调整工作台的主题与界面密度，修改会立即预览。",
    keywords:
      "外观 行为 主题 颜色 深色 浅色 跟随系统 系统 界面 密度 紧凑 舒适 默认值 恢复默认 theme density appearance dark light",
    entries: ["主题", "界面密度", "恢复默认设置"],
  },
  {
    id: "editor",
    label: "编辑器",
    icon: <LayoutIcon aria-hidden="true" />,
    description: "管理编辑器标签页，并自定义工作区快捷键。",
    keywords:
      "编辑器 标签页 标签 关闭 全部关闭 快捷键 自定义 录制 绑定 快捷键冲突 打开文件 editor tabs shortcuts keybindings",
    entries: ["标签页", "从项目树打开", "全部关闭", "快捷键", "自定义快捷键", "恢复默认"],
  },
  {
    id: "viewport",
    label: "3D 视口",
    icon: <CubeIcon aria-hidden="true" />,
    description: "控制三维占位预览中的参考元素与旋转方式。",
    keywords:
      "3D 视口 预览 显示 参考网格 网格 坐标轴 原点 自动旋转 旋转 模型 grid axes rotate viewport",
    entries: ["参考网格", "坐标轴", "自动旋转"],
  },
  {
    id: "plugins",
    label: "插件",
    icon: <PluginIcon aria-hidden="true" />,
    description: "查看桌面后端报告的已注册插件与贡献。",
    keywords: "插件 扩展 贡献 快照 注册 plugin plugins contributions",
    entries: ["已注册插件"],
  },
  {
    id: "about",
    label: "关于",
    icon: <InfoIcon aria-hidden="true" />,
    description: "应用版本与运行环境信息。",
    keywords: "关于 版本 信息 应用 运行环境 存储 about version info",
    entries: ["应用版本", "界面", "渲染与外壳", "数据存储", "设置存储"],
  },
];

const THEME_OPTIONS: Array<{ value: ThemePreference; label: string }> = [
  { value: "dark", label: "深色" },
  { value: "light", label: "浅色" },
  { value: "system", label: "跟随系统" },
];

const DENSITY_OPTIONS: Array<{ value: DensityPreference; label: string }> = [
  { value: "compact", label: "紧凑" },
  { value: "comfortable", label: "舒适" },
];

function ToggleSwitch({
  label,
  checked,
  onChange,
}: {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      className={`toggle${checked ? " is-on" : ""}`}
      onClick={() => onChange(!checked)}
    >
      <span className="toggle-knob" aria-hidden="true" />
    </button>
  );
}

function SegmentedControl<T extends string>({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: T;
  options: Array<{ value: T; label: string }>;
  onChange: (value: T) => void;
}) {
  return (
    <div className="segmented" role="group" aria-label={label}>
      {options.map((option) => {
        const selected = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            className={`segmented-option${selected ? " is-selected" : ""}`}
            aria-pressed={selected}
            onClick={() => onChange(option.value)}
          >
            {option.label}
          </button>
        );
      })}
    </div>
  );
}

function AppearancePane({
  draft,
  isDefault,
  onChange,
  onReset,
}: {
  draft: AppSettings;
  isDefault: boolean;
  onChange: (changes: Partial<AppSettings>) => void;
  onReset: () => void;
}) {
  return (
    <>
      <section className="settings-section" aria-label="主题与密度">
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">主题</span>
            <p className="setting-desc">
              选择工作台配色。“跟随系统”会随操作系统的浅色 / 深色外观实时切换。
            </p>
          </div>
          <div className="setting-control">
            <SegmentedControl
              label="主题"
              value={draft.theme}
              options={THEME_OPTIONS}
              onChange={(theme) => onChange({ theme })}
            />
          </div>
        </div>
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">界面密度</span>
            <p className="setting-desc">
              “紧凑”使用较小的行高与控件间距；“舒适”增加树行、标签页与控件的尺寸。
            </p>
          </div>
          <div className="setting-control">
            <SegmentedControl
              label="界面密度"
              value={draft.density}
              options={DENSITY_OPTIONS}
              onChange={(density) => onChange({ density })}
            />
          </div>
        </div>
      </section>

      <section className="settings-section" aria-label="默认值">
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">恢复默认设置</span>
            <p className="setting-desc">
              深色主题、紧凑密度、显示参考网格与坐标轴、关闭自动旋转。恢复后会先预览，点击「应用」或「确定」才会保存。
            </p>
          </div>
          <div className="setting-control">
            <button
              type="button"
              className="secondary-button"
              disabled={isDefault}
              onClick={onReset}
            >
              <RefreshIcon aria-hidden="true" />
              恢复默认
            </button>
          </div>
        </div>
      </section>

      <p className="settings-note">
        <InfoIcon aria-hidden="true" />
        <span>
          「应用」会立即保存当前更改并保持对话框打开；「取消」会还原为打开对话框时的设置。
        </span>
      </p>
    </>
  );
}

function EditorPane({
  draft,
  onChange,
  tabCount,
  onCloseAllTabs,
  mod,
  shift,
}: {
  draft: AppSettings;
  onChange: (changes: Partial<AppSettings>) => void;
  tabCount: number;
  onCloseAllTabs: () => void;
  mod: string;
  shift: string;
}) {
  const [recordingId, setRecordingId] = useState<ShortcutActionId | null>(null);
  const [recordError, setRecordError] = useState<string | null>(null);
  const overrides = draft.shortcutOverrides;
  const hasOverrides = Object.keys(overrides).length > 0;

  useEffect(() => {
    if (recordingId === null) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      // Swallow every key while recording so the dialog's Esc/Tab and the
      // workbench shortcuts never act on a combination being typed.
      event.preventDefault();
      event.stopPropagation();
      if (
        event.key === "Escape" &&
        !event.ctrlKey &&
        !event.altKey &&
        !event.shiftKey &&
        !event.metaKey
      ) {
        setRecordingId(null);
        setRecordError(null);
        return;
      }
      if (isModifierKey(event.key)) {
        return;
      }
      const accelerator = acceleratorFromEvent(event);
      if (accelerator === null) {
        setRecordError("请按下包含 Ctrl / Alt 的组合键，或 F1–F12 / Home 键。");
        return;
      }
      const next = setShortcutOverride(overrides, recordingId, accelerator);
      const conflict = conflictingShortcutAction(recordingId, accelerator, next);
      if (conflict !== null) {
        const other = SHORTCUT_ACTIONS.find((action) => action.id === conflict);
        setRecordError(`与「${other?.label ?? conflict}」冲突，请换一个组合键。`);
        return;
      }
      onChange({ shortcutOverrides: next });
      setRecordingId(null);
      setRecordError(null);
    };
    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [recordingId, overrides, onChange]);

  const cancelRecording = () => {
    setRecordingId(null);
    setRecordError(null);
  };

  return (
    <>
      <section className="settings-section" aria-label="标签页">
        <h4 className="settings-section-title">标签页</h4>
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">已打开的标签页</span>
            <p className="setting-desc">
              当前编辑器中共有 {tabCount} 个标签页；新建或切换项目时标签页会自动清空。
            </p>
          </div>
          <div className="setting-control">
            <button
              type="button"
              className="secondary-button"
              disabled={tabCount === 0}
              onClick={onCloseAllTabs}
            >
              全部关闭
            </button>
          </div>
        </div>
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">从项目树打开</span>
            <p className="setting-desc">
              在「资源管理器」中单击零件或装配体即可打开标签页；再次单击已打开的文件只会激活已有标签页。
            </p>
          </div>
        </div>
      </section>

      <section className="settings-section" aria-label="快捷键">
        <div className="shortcut-head">
          <h4 className="settings-section-title">快捷键</h4>
          <button
            type="button"
            className="link-button shortcut-reset-all"
            disabled={!hasOverrides}
            onClick={() => {
              cancelRecording();
              onChange({ shortcutOverrides: {} });
            }}
          >
            全部恢复默认
          </button>
        </div>
        <p className="shortcut-caption">
          点击某一项的按键开始录制新组合，按 Esc 取消；冲突的组合不会被保存。
        </p>
        <ul className="shortcut-list">
          {SHORTCUT_ACTIONS.map((action) => {
            const binding = bindingFor(action.id, overrides);
            const isRecording = recordingId === action.id;
            const isModified = overrides[action.id] !== undefined;
            return (
              <li
                key={action.id}
                className={`shortcut-row${isModified ? " is-modified" : ""}${
                  isRecording ? " is-recording" : ""
                }`}
              >
                <button
                  type="button"
                  className="shortcut-keys"
                  aria-label={`更改「${action.label}」的快捷键`}
                  aria-pressed={isRecording}
                  title="点击后按下新的组合键"
                  onClick={() => {
                    setRecordError(null);
                    setRecordingId(isRecording ? null : action.id);
                  }}
                >
                  {isRecording ? (
                    <span className="shortcut-recording">按下新组合键…</span>
                  ) : (
                    shortcutTokens(binding, mod, shift).map((token, index) => (
                      <kbd key={`${action.id}-${index}`} className="kbd">
                        {token}
                      </kbd>
                    ))
                  )}
                </button>
                <span className="shortcut-desc">
                  {action.label}
                  <span className="shortcut-sub">
                    {action.description}
                    {action.id === "redo" && binding === "Ctrl+Y"
                      ? "；默认同时支持 " + mod + "+" + shift + "+Z"
                      : ""}
                  </span>
                </span>
                <span className="shortcut-actions">
                  {isRecording ? (
                    <button
                      type="button"
                      className="link-button shortcut-action-button"
                      onClick={cancelRecording}
                    >
                      取消
                    </button>
                  ) : isModified ? (
                    <button
                      type="button"
                      className="link-button shortcut-action-button"
                      title={`恢复为 ${bindingFor(action.id, {})}`}
                      onClick={() => {
                        setRecordError(null);
                        setRecordingId(null);
                        onChange({
                          shortcutOverrides: setShortcutOverride(
                            overrides,
                            action.id,
                            action.defaultBinding,
                          ),
                        });
                      }}
                    >
                      恢复默认
                    </button>
                  ) : null}
                </span>
              </li>
            );
          })}
        </ul>
        {recordError !== null ? (
          <p className="shortcut-error" role="alert">
            {recordError}
          </p>
        ) : null}
        <p className="settings-note">
          <InfoIcon aria-hidden="true" />
          <span>
            快捷键在文本框、代码编辑器与下拉框内不会触发，以免覆盖系统原生输入与撤销；「打开设置」除此以外仍可用。
          </span>
        </p>
      </section>

      <p className="settings-note">
        <InfoIcon aria-hidden="true" />
        <span>标签页的打开状态只保留在本次运行中；项目、零件和装配以普通文件和文件夹保存在本机项目根目录，重启后仍保留。</span>
      </p>
    </>
  );
}

function ViewportPane({
  draft,
  onChange,
}: {
  draft: AppSettings;
  onChange: (changes: Partial<AppSettings>) => void;
}) {
  return (
    <>
      <section className="settings-section" aria-label="视口显示">
        <h4 className="settings-section-title">显示</h4>
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">参考网格</span>
            <p className="setting-desc">在模型下方显示地面参考网格。</p>
          </div>
          <div className="setting-control">
            <ToggleSwitch
              label="参考网格"
              checked={draft.showGrid}
              onChange={(showGrid) => onChange({ showGrid })}
            />
          </div>
        </div>
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">坐标轴</span>
            <p className="setting-desc">在原点显示三条参考坐标轴。</p>
          </div>
          <div className="setting-control">
            <ToggleSwitch
              label="坐标轴"
              checked={draft.showAxes}
              onChange={(showAxes) => onChange({ showAxes })}
            />
          </div>
        </div>
        <div className="setting-row">
          <div className="setting-copy">
            <span className="setting-label">自动旋转</span>
            <p className="setting-desc">
              让当前占位模型缓慢旋转。系统启用“减少动态效果”时会自动暂停。
            </p>
          </div>
          <div className="setting-control">
            <ToggleSwitch
              label="自动旋转"
              checked={draft.autoRotate}
              onChange={(autoRotate) => onChange({ autoRotate })}
            />
          </div>
        </div>
      </section>

    </>
  );
}

function AboutPane({
  app,
  plugins,
}: {
  app: AppInfo;
  plugins: RegisteredPlugin[];
}) {
  return (
    <>
      <div className="about-head">
        <span className="about-mark" aria-hidden="true">
          <BrandMark />
        </span>
        <div>
          <strong className="about-name">{app.name}</strong>
          <span className="about-version">v{app.version} · 桌面工作台</span>
        </div>
      </div>

      <section className="settings-section" aria-label="版本与运行环境">
        <h4 className="settings-section-title">版本与运行环境</h4>
        <dl className="info-grid">
          <div className="info-row">
            <dt className="info-key">应用版本</dt>
            <dd className="info-value">
              {app.name} v{app.version}
            </dd>
          </div>
          <div className="info-row">
            <dt className="info-key">界面</dt>
            <dd className="info-value">原生 IDE 风格工作台 · 迭代 1</dd>
          </div>
          <div className="info-row">
            <dt className="info-key">外壳与渲染</dt>
            <dd className="info-value">Tauri 2 · React 19 · Three.js</dd>
          </div>
          <div className="info-row">
            <dt className="info-key">数据存储</dt>
            <dd className="info-value">本机项目文件夹 · 每个项目一个目录</dd>
          </div>
          <div className="info-row">
            <dt className="info-key">设置存储</dt>
            <dd className="info-value info-value--mono">
              localStorage · {SETTINGS_STORAGE_KEY}
            </dd>
          </div>
          <div className="info-row">
            <dt className="info-key">3D 预览</dt>
                  <dd className="info-value">
                    有 Sculta 几何时显示真实 GLB；其余零件显示明确标注的占位预览
                  </dd>
          </div>
          <div className="info-row">
            <dt className="info-key">已注册插件</dt>
            <dd className="info-value">{plugins.length} 个</dd>
          </div>
        </dl>
      </section>

      <p className="settings-note">
        <InfoIcon aria-hidden="true" />
        <span>
          应用版本来自桌面后端快照；项目与资产数据不会被此界面写入磁盘，设置仅保存在本机。
        </span>
      </p>
    </>
  );
}

/**
 * OpenIDEA-style two-pane Settings dialog. `draft` is previewed live by the
 * parent; Apply / OK persist, Cancel / Esc / close discard the draft.
 */
export default function SettingsDialog({
  draft,
  applied,
  category,
  app,
  plugins,
  tabCount,
  onSelectCategory,
  onPreview,
  onApply,
  onOk,
  onCancel,
  onCloseAllTabs,
}: SettingsDialogProps) {
  const [query, setQuery] = useState("");
  const dialogRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const isMac =
    typeof navigator !== "undefined" && /Mac|iPhone|iPad|iPod/i.test(navigator.platform);
  const mod = isMac ? "⌘" : "Ctrl";

  const normalizedQuery = query.trim().toLowerCase();
  const visibleCategories = useMemo(() => {
    if (normalizedQuery === "") {
      return CATEGORY_META;
    }
    const tokens = normalizedQuery.split(/\s+/).filter(Boolean);
    return CATEGORY_META.filter((meta) => {
      const haystack = [
        meta.label,
        meta.description,
        meta.keywords,
        ...meta.entries,
      ]
        .join(" ")
        .toLowerCase();
      return tokens.every((token) => haystack.includes(token));
    });
  }, [normalizedQuery]);

  const activeVisible = visibleCategories.find((meta) => meta.id === category) ?? null;
  const effectiveCategory = activeVisible ?? visibleCategories[0] ?? null;

  // Keep the selected category inside the current search results.
  useEffect(() => {
    if (visibleCategories.length > 0 && activeVisible === null) {
      onSelectCategory(visibleCategories[0].id);
    }
  }, [visibleCategories, activeVisible, onSelectCategory]);

  // Initial focus, focus trap, Esc-to-cancel and focus restoration.
  useEffect(() => {
    const previousFocus =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    searchRef.current?.focus();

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
        onCancel();
        return;
      }
      if (event.key !== "Tab") {
        return;
      }
      const focusable = getFocusable();
      if (focusable.length === 0) {
        return;
      }
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      const inside = active !== null && dialogRef.current?.contains(active) === true;
      if (event.shiftKey) {
        if (!inside || active === first) {
          event.preventDefault();
          last.focus();
        }
      } else if (!inside || active === last) {
        event.preventDefault();
        first.focus();
      }
    };

    document.addEventListener("keydown", handleKeyDown, true);
    return () => {
      document.removeEventListener("keydown", handleKeyDown, true);
      previousFocus?.focus();
    };
  }, [onCancel]);

  const isDefaultDraft = settingsEqual(draft, DEFAULT_SETTINGS);
  const hasPendingChanges = !settingsEqual(draft, applied);

  const patchDraft = (changes: Partial<AppSettings>) => {
    onPreview({ ...draft, ...changes });
  };

  const clearSearch = () => {
    setQuery("");
    window.requestAnimationFrame(() => searchRef.current?.focus());
  };

  const handleCategoryKeyDown = (
    event: ReactKeyboardEvent<HTMLButtonElement>,
    currentId: SettingsCategoryId,
  ) => {
    if (visibleCategories.length === 0) {
      return;
    }
    let nextIndex: number | null = null;
    const currentIndex = Math.max(
      0,
      visibleCategories.findIndex((meta) => meta.id === currentId),
    );
    if (event.key === "ArrowDown") {
      nextIndex = (currentIndex + 1) % visibleCategories.length;
    } else if (event.key === "ArrowUp") {
      nextIndex = (currentIndex - 1 + visibleCategories.length) % visibleCategories.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = visibleCategories.length - 1;
    }
    if (nextIndex === null) {
      return;
    }
    event.preventDefault();
    const next = visibleCategories[nextIndex];
    onSelectCategory(next.id);
    window.requestAnimationFrame(() => {
      document.getElementById(`settings-cat-${next.id}`)?.focus();
    });
  };

  const renderPane = (id: SettingsCategoryId) => {
    switch (id) {
      case "appearance":
        return (
          <AppearancePane
            draft={draft}
            isDefault={isDefaultDraft}
            onChange={patchDraft}
            onReset={() => onPreview({ ...DEFAULT_SETTINGS })}
          />
        );
      case "editor":
        return (
          <EditorPane
            draft={draft}
            onChange={patchDraft}
            tabCount={tabCount}
            onCloseAllTabs={onCloseAllTabs}
            mod={mod}
            shift={isMac ? "⇧" : "Shift"}
          />
        );
      case "viewport":
        return <ViewportPane draft={draft} onChange={patchDraft} />;
      case "plugins":
        return (
          <>
            <section className="settings-section" aria-label="已注册插件">
              <h4 className="settings-section-title">
                已注册插件
                <span className="settings-count">{plugins.length}</span>
              </h4>
              <p className="settings-section-desc">
                来自桌面后端启动快照的只读插件与贡献列表。
              </p>
              <PluginSnapshotList plugins={plugins} />
            </section>
            <p className="settings-note">
              <InfoIcon aria-hidden="true" />
              <span>本版本不会加载或执行插件贡献；此列表仅用于确认宿主已注册的插件清单。</span>
            </p>
          </>
        );
      case "about":
        return <AboutPane app={app} plugins={plugins} />;
    }
  };

  return (
    <div
      className="dialog-layer"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) {
          onCancel();
        }
      }}
    >
      <div
        ref={dialogRef}
        className="settings-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="settings-title"
      >
        <header className="settings-header">
          <div className="settings-heading">
            <SettingsIcon className="settings-heading-icon" aria-hidden="true" />
            <h2 id="settings-title" className="settings-title">
              设置
            </h2>
            <span className="settings-heading-app">{app.name}</span>
          </div>
          <button
            type="button"
            className="icon-button settings-close"
            aria-label="关闭设置"
            title="关闭（Esc）"
            onClick={onCancel}
          >
            <CloseIcon aria-hidden="true" />
          </button>
        </header>

        <div className="settings-body">
          <aside className="settings-nav" aria-label="设置分类与搜索">
            <div className="settings-search">
              <div className="search-field">
                <SearchIcon className="search-icon" aria-hidden="true" />
                <input
                  ref={searchRef}
                  id="settings-search-input"
                  className="search-input"
                  type="text"
                  role="searchbox"
                  aria-label="搜索设置"
                  placeholder="搜索设置…"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                  autoComplete="off"
                  spellCheck={false}
                />
                {query !== "" ? (
                  <button
                    type="button"
                    className="search-clear"
                    aria-label="清除搜索"
                    title="清除搜索"
                    onClick={clearSearch}
                  >
                    <CloseIcon aria-hidden="true" />
                  </button>
                ) : null}
              </div>
            </div>

            {visibleCategories.length === 0 ? (
              <p className="settings-cats-empty">没有匹配的分类</p>
            ) : (
              <div
                className="settings-cats"
                role="tablist"
                aria-orientation="vertical"
                aria-label="设置分类"
              >
                {visibleCategories.map((meta) => {
                  const selected = effectiveCategory?.id === meta.id;
                  return (
                    <button
                      key={meta.id}
                      type="button"
                      role="tab"
                      id={`settings-cat-${meta.id}`}
                      className={`settings-cat${selected ? " is-active" : ""}`}
                      aria-selected={selected}
                      aria-controls="settings-panel"
                      tabIndex={selected ? 0 : -1}
                      onClick={() => onSelectCategory(meta.id)}
                      onKeyDown={(event) => handleCategoryKeyDown(event, meta.id)}
                    >
                      <span className="settings-cat-icon" aria-hidden="true">
                        {meta.icon}
                      </span>
                      <span className="settings-cat-label">{meta.label}</span>
                      <ChevronRightIcon
                        className="settings-cat-chevron"
                        aria-hidden="true"
                      />
                    </button>
                  );
                })}
              </div>
            )}

            <div className="settings-nav-foot">
              {normalizedQuery === ""
                ? "设置仅保存在本机"
                : `找到 ${visibleCategories.length} 个分类`}
            </div>
          </aside>

          <div
            className="settings-content"
            id="settings-panel"
            role="tabpanel"
            aria-labelledby={
              effectiveCategory !== null ? `settings-cat-${effectiveCategory.id}` : undefined
            }
          >
            <div className="settings-content-inner">
              {effectiveCategory === null ? (
                <div className="settings-empty" role="status">
                  <span className="settings-empty-icon" aria-hidden="true">
                    <SearchIcon />
                  </span>
                  <strong>没有找到匹配的设置</strong>
                  <p>
                    没有与“{query.trim()}”匹配的分类或设置名称。可以试试“主题”“网格”“插件”等关键词。
                  </p>
                  <button type="button" className="secondary-button" onClick={clearSearch}>
                    清除搜索
                  </button>
                </div>
              ) : (
                <>
                  <header className="settings-pane-head">
                    <h3 className="settings-pane-title">{effectiveCategory.label}</h3>
                    <p className="settings-pane-desc">{effectiveCategory.description}</p>
                  </header>
                  {renderPane(effectiveCategory.id)}
                </>
              )}
            </div>
          </div>
        </div>

        <footer className="settings-footer">
          <span
            className="settings-footer-hint"
            aria-live="polite"
          >
            {hasPendingChanges ? "即时预览中 · 点击「应用」保存" : "更改已保存"}
          </span>
          <div className="settings-footer-actions">
            <button type="button" className="primary-button" onClick={() => onOk(draft)}>
              确定
            </button>
            <button type="button" className="secondary-button" onClick={onCancel}>
              取消
            </button>
            <button
              type="button"
              className="secondary-button"
              disabled={!hasPendingChanges}
              onClick={() => onApply(draft)}
            >
              应用
            </button>
          </div>
        </footer>
      </div>
    </div>
  );
}
