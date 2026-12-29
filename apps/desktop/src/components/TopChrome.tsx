import { useEffect, useRef, type ReactNode } from "react";
import type { AppSettings } from "../lib/settings";
import { shortcutLabel } from "../lib/shortcuts";
import type { ConstraintKind } from "../lib/types";
import type {
  CreateKind,
  SettingsCategoryId,
  ViewSettingKey,
} from "../lib/workbench";
import {
  AssemblyIcon,
  ArrowUpIcon,
  BrandMark,
  CheckIcon,
  CloseIcon,
  CubeIcon,
  FolderIcon,
  FolderPlusIcon,
  InfoIcon,
  LayoutIcon,
  PackageIcon,
  PaletteIcon,
  PanelRightIcon,
  PluginIcon,
  PropertiesIcon,
  RefreshIcon,
  SettingsIcon,
} from "./icons";

export type MenuId = "file" | "edit" | "view" | "help";

/** One anchor picked on a 3D model instance during constraint creation. */
export interface ConstraintAnchorPick {
  instanceId: string;
  anchorId: string;
}

/** Active constraint-creation draft, scoped to one assembly tab. */
export interface ConstraintPickDraft {
  kind: ConstraintKind;
  a: ConstraintAnchorPick | null;
  offset: number;
}

type MenuEntry =
  | { type: "separator" }
  | {
      type: "item";
      label: string;
      icon: ReactNode;
      shortcut?: string;
      disabled?: boolean;
      onSelect: () => void;
    }
  | {
      type: "toggle";
      label: string;
      checked: boolean;
      shortcut?: string;
      disabled?: boolean;
      onSelect: () => void;
    };

interface TopChromeProps {
  openMenu: MenuId | null;
  onOpenMenu: (menu: MenuId | null) => void;
  projectName: string | null;
  busy: boolean;
  canCreateAsset: boolean;
  canExport: boolean;
  canCloseTab: boolean;
  explorerVisible: boolean;
  detailsVisible: boolean;
  settings: AppSettings;
  onCreate: (kind: CreateKind) => void;
  onUndo: () => void;
  onRedo: () => void;
  onRefresh: () => void;
  onOpenExport: () => void;
  onOpenProject: () => void;
  onCloseActiveTab: () => void;
  onToggleView: (key: ViewSettingKey) => void;
  onToggleExplorer: () => void;
  onToggleDetails: () => void;
  onSelectTool: (index: 0 | 1 | 2 | 3) => void;
  onOpenSettings: (category: SettingsCategoryId) => void;
}

const MENU_DEFS: Array<{ id: MenuId; label: string }> = [
  { id: "file", label: "文件" },
  { id: "edit", label: "编辑" },
  { id: "view", label: "视图" },
  { id: "help", label: "帮助" },
];

/**
 * Slim application menu bar. The model viewport controls live in the
 * workbench pane beside the project explorer. Every entry below still
 * performs a real action.
 */
export default function TopChrome({
  openMenu,
  onOpenMenu,
  projectName,
  busy,
  canCreateAsset,
  canExport,
  canCloseTab,
  explorerVisible,
  detailsVisible,
  settings,
  onCreate,
  onUndo,
  onRedo,
  onRefresh,
  onOpenExport,
  onOpenProject,
  onCloseActiveTab,
  onToggleView,
  onToggleExplorer,
  onToggleDetails,
  onSelectTool,
  onOpenSettings,
}: TopChromeProps) {
  const menubarRef = useRef<HTMLElement>(null);
  const shortcut = (actionId: Parameters<typeof shortcutLabel>[1]) =>
    shortcutLabel(settings.shortcutOverrides, actionId);

  useEffect(() => {
    if (openMenu === null) {
      return;
    }
    const handlePointerDown = (event: PointerEvent) => {
      if (menubarRef.current && !menubarRef.current.contains(event.target as Node)) {
        onOpenMenu(null);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        const trigger = document.getElementById(`menubar-button-${openMenu}`);
        onOpenMenu(null);
        trigger?.focus();
      }
    };
    document.addEventListener("pointerdown", handlePointerDown, true);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown, true);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [openMenu, onOpenMenu]);

  const entriesFor = (menu: MenuId): MenuEntry[] => {
    if (menu === "file") {
      return [
        {
          type: "item",
          label: "新建项目…",
          icon: <FolderPlusIcon aria-hidden="true" />,
          disabled: busy,
          shortcut: shortcut("newProject"),
          onSelect: () => onCreate("project"),
        },
        {
          type: "item",
          label: "切换项目…",
          icon: <FolderIcon aria-hidden="true" />,
          disabled: busy,
          shortcut: shortcut("openProject"),
          onSelect: onOpenProject,
        },
        { type: "separator" },
        {
          type: "item",
          label: "新建零件…",
          icon: <CubeIcon aria-hidden="true" />,
          disabled: busy || !canCreateAsset,
          shortcut: shortcut("newPart"),
          onSelect: () => onCreate("part"),
        },
        {
          type: "item",
          label: "新建装配体…",
          icon: <AssemblyIcon aria-hidden="true" />,
          disabled: busy || !canCreateAsset,
          shortcut: shortcut("newAssembly"),
          onSelect: () => onCreate("assembly"),
        },
        { type: "separator" },
        {
          type: "item",
          label: "保存 / 刷新工作区",
          icon: <RefreshIcon aria-hidden="true" />,
          shortcut: shortcut("save"),
          onSelect: onRefresh,
        },
        {
          type: "item",
          label: "导出项目或零件…",
          icon: <PackageIcon aria-hidden="true" />,
          disabled: busy || !canExport,
          onSelect: onOpenExport,
        },
        { type: "separator" },
        {
          type: "item",
          label: "关闭当前对象",
          icon: <CloseIcon aria-hidden="true" />,
          disabled: !canCloseTab,
          shortcut: shortcut("closeTab"),
          onSelect: onCloseActiveTab,
        },
        { type: "separator" },
        {
          type: "item",
          label: "设置…",
          icon: <SettingsIcon aria-hidden="true" />,
          shortcut: shortcut("settings"),
          onSelect: () => onOpenSettings("appearance"),
        },
      ];
    }
    if (menu === "edit") {
      return [
        {
          type: "item",
          label: "撤销",
          icon: <ArrowUpIcon aria-hidden="true" />,
          shortcut: shortcut("undo"),
          onSelect: onUndo,
        },
        {
          type: "item",
          label: "重做",
          icon: <RefreshIcon aria-hidden="true" />,
          shortcut: shortcut("redo") === "Ctrl+Y"
            ? "Ctrl+Y / Ctrl+Shift+Z"
            : shortcut("redo"),
          onSelect: onRedo,
        },
        { type: "separator" },
        {
          type: "item",
          label: "首选项…",
          icon: <SettingsIcon aria-hidden="true" />,
          shortcut: shortcut("settings"),
          onSelect: () => onOpenSettings("editor"),
        },
      ];
    }
    if (menu === "view") {
      return [
        {
          type: "toggle",
          label: "项目文件",
          checked: explorerVisible,
          onSelect: onToggleExplorer,
        },
        {
          type: "toggle",
          label: "对象细节",
          checked: detailsVisible,
          onSelect: onToggleDetails,
        },
        { type: "separator" },
        {
          type: "toggle",
          label: "显示参考网格",
          checked: settings.showGrid,
          onSelect: () => onToggleView("showGrid"),
        },
        {
          type: "toggle",
          label: "显示坐标轴",
          checked: settings.showAxes,
          onSelect: () => onToggleView("showAxes"),
        },
        {
          type: "toggle",
          label: "自动旋转",
          checked: settings.autoRotate,
          onSelect: () => onToggleView("autoRotate"),
        },
        { type: "separator" },
        {
          type: "item",
          label: "属性面板",
          icon: <PropertiesIcon aria-hidden="true" />,
          shortcut: shortcut("toolProperties"),
          onSelect: () => onSelectTool(0),
        },
        {
          type: "item",
          label: "模型面板",
          icon: <CubeIcon aria-hidden="true" />,
          shortcut: shortcut("toolModel"),
          onSelect: () => onSelectTool(1),
        },
        {
          type: "item",
          label: "装配面板",
          icon: <AssemblyIcon aria-hidden="true" />,
          shortcut: shortcut("toolAssembly"),
          onSelect: () => onSelectTool(2),
        },
        {
          type: "item",
          label: "插件面板",
          icon: <PluginIcon aria-hidden="true" />,
          shortcut: shortcut("toolPlugins"),
          onSelect: () => onSelectTool(3),
        },
        { type: "separator" },
        {
          type: "item",
          label: "外观与行为设置…",
          icon: <PaletteIcon aria-hidden="true" />,
          shortcut: shortcut("settings"),
          onSelect: () => onOpenSettings("appearance"),
        },
        {
          type: "item",
          label: "3D 视口设置…",
          icon: <CubeIcon aria-hidden="true" />,
          onSelect: () => onOpenSettings("viewport"),
        },
      ];
    }
    return [
      {
        type: "item",
        label: "关于 3D2Everything",
        icon: <InfoIcon aria-hidden="true" />,
        onSelect: () => onOpenSettings("about"),
      },
      {
        type: "item",
        label: "编辑器与快捷键…",
        icon: <LayoutIcon aria-hidden="true" />,
        shortcut: shortcut("settings"),
        onSelect: () => onOpenSettings("editor"),
      },
    ];
  };

  return (
    <header className="menubar" ref={menubarRef} aria-label="应用菜单栏">
        <div className="menubar-brand" title="3D2Everything 桌面工作台">
          <BrandMark className="brand-glyph" aria-hidden="true" />
          <span className="brand-title">3D2Everything</span>
        </div>
        <nav className="menubar-menus" aria-label="主菜单">
          {MENU_DEFS.map((definition) => {
            const isOpen = openMenu === definition.id;
            return (
              <div className="menu-root" key={definition.id}>
                <button
                  type="button"
                  id={`menubar-button-${definition.id}`}
                  className={`menubar-button${isOpen ? " is-open" : ""}`}
                  aria-haspopup="menu"
                  aria-expanded={isOpen}
                  aria-controls={isOpen ? `menu-popup-${definition.id}` : undefined}
                  onClick={() => onOpenMenu(isOpen ? null : definition.id)}
                  onMouseEnter={() => {
                    if (openMenu !== null && openMenu !== definition.id) {
                      onOpenMenu(definition.id);
                    }
                  }}
                >
                  {definition.label}
                </button>
                {isOpen ? (
                  <div
                    className="menu-popup"
                    id={`menu-popup-${definition.id}`}
                    role="menu"
                    aria-labelledby={`menubar-button-${definition.id}`}
                  >
                    {entriesFor(definition.id).map((entry, index) => {
                      if (entry.type === "separator") {
                        return (
                          <div
                            key={`separator-${index}`}
                            className="menu-separator"
                            role="separator"
                          />
                        );
                      }
                      if (entry.type === "toggle") {
                        return (
                          <button
                            key={entry.label}
                            type="button"
                            className="menu-entry"
                            role="menuitemcheckbox"
                            aria-checked={entry.checked}
                            disabled={entry.disabled}
                            onClick={() => {
                              onOpenMenu(null);
                              entry.onSelect();
                            }}
                          >
                            <span className="menu-entry-icon" aria-hidden="true">
                              {entry.checked ? <CheckIcon /> : null}
                            </span>
                            <span className="menu-entry-label">{entry.label}</span>
                            {entry.shortcut ? (
                              <span className="menu-entry-shortcut">{entry.shortcut}</span>
                            ) : null}
                          </button>
                        );
                      }
                      return (
                        <button
                          key={entry.label}
                          type="button"
                          className="menu-entry"
                          role="menuitem"
                          disabled={entry.disabled}
                          onClick={() => {
                            onOpenMenu(null);
                            entry.onSelect();
                          }}
                        >
                          <span className="menu-entry-icon" aria-hidden="true">
                            {entry.icon}
                          </span>
                          <span className="menu-entry-label">{entry.label}</span>
                          {entry.shortcut ? (
                            <span className="menu-entry-shortcut">{entry.shortcut}</span>
                          ) : null}
                        </button>
                      );
                    })}
                  </div>
                ) : null}
              </div>
            );
          })}
        </nav>
        <div className="menubar-spacer" />
        <button
          type="button"
          className={`icon-button menubar-panel-toggle${detailsVisible ? " is-active" : ""}`}
          aria-label={detailsVisible ? "折叠对象细节" : "展开对象细节"}
          aria-pressed={detailsVisible}
          title={detailsVisible ? "折叠对象细节" : "展开对象细节"}
          onClick={onToggleDetails}
        >
          <PanelRightIcon aria-hidden="true" />
        </button>
        <div
          className="menubar-context"
          title={projectName !== null ? `当前项目：${projectName}` : "当前没有项目"}
        >
          <FolderIcon aria-hidden="true" />
          <span className="menubar-context-label">{projectName ?? "未选择项目"}</span>
        </div>
        <button
          type="button"
          className="icon-button menubar-settings"
          aria-label="打开设置"
          title="设置 (Ctrl+,)"
          onClick={() => onOpenSettings("appearance")}
        >
          <SettingsIcon aria-hidden="true" />
        </button>
    </header>
  );
}
