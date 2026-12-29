import { useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  shortcutLabel,
  type ShortcutOverrides,
} from "../lib/shortcuts";
import {
  VIEW_PRESET_LABELS,
  VIEW_PRESET_ORDER,
  type ViewCommand,
} from "../lib/viewControl";
import {
  EyeIcon,
  EyeOffIcon,
  FitViewIcon,
  FocusSelectedIcon,
} from "./icons";

export interface SceneMenuItemInstance {
  name: string;
  hidden: boolean;
}

interface SceneContextMenuProps {
  x: number;
  y: number;
  title: string;
  instance: SceneMenuItemInstance | null;
  visibleInstanceCount: number;
  hiddenCount: number;
  shortcutOverrides: ShortcutOverrides | undefined;
  onClose: () => void;
  onHideInstance?: () => void;
  onShowInstance?: () => void;
  onIsolateInstance?: () => void;
  onFocusInstance?: () => void;
  onShowAllHidden?: () => void;
  onViewCommand: (command: ViewCommand) => void;
}

function MenuAction({
  icon,
  label,
  shortcut,
  disabled,
  onClick,
}: {
  icon?: ReactNode;
  label: string;
  shortcut?: string;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      role="menuitem"
      className="tree-menu-item scene-menu-item"
      disabled={disabled}
      onClick={onClick}
    >
      {icon ? <span className="tree-menu-icon">{icon}</span> : <span className="tree-menu-icon" />}
      <span className="scene-menu-label">{label}</span>
      {shortcut ? <span className="scene-menu-shortcut">{shortcut}</span> : null}
    </button>
  );
}

/**
 * Shared assembly / viewport right-click menu. It is rendered in a portal so
 * it can escape the clipped viewport and inspector panes; closing on outside
 * input, Escape, scrolling and resizing mirrors the project tree's menu.
 */
export default function SceneContextMenu({
  x,
  y,
  title,
  instance,
  visibleInstanceCount,
  hiddenCount,
  shortcutOverrides,
  onClose,
  onHideInstance,
  onShowInstance,
  onIsolateInstance,
  onFocusInstance,
  onShowAllHidden,
  onViewCommand,
}: SceneContextMenuProps) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState({ x, y });
  const hideShortcut = shortcutLabel(shortcutOverrides, "hideSelected");
  const showAllShortcut = shortcutLabel(shortcutOverrides, "showHidden");
  const fitShortcut = shortcutLabel(shortcutOverrides, "viewFit");
  const focusShortcut = shortcutLabel(shortcutOverrides, "viewFocusSelected");
  const isoShortcut = shortcutLabel(shortcutOverrides, "viewIsometric");

  useEffect(() => {
    setPosition({ x, y });
  }, [x, y]);

  useEffect(() => {
    const menu = menuRef.current;
    if (!menu) {
      return;
    }
    const rect = menu.getBoundingClientRect();
    const nextX = Math.max(8, Math.min(x, window.innerWidth - rect.width - 8));
    const nextY = Math.max(8, Math.min(y, window.innerHeight - rect.height - 8));
    setPosition((previous) =>
      previous.x === nextX && previous.y === nextY
        ? previous
        : { x: nextX, y: nextY },
    );
  }, [x, y]);

  useEffect(() => {
    const closeOutside = (event: PointerEvent) => {
      if (
        menuRef.current &&
        event.target instanceof Node &&
        !menuRef.current.contains(event.target)
      ) {
        onClose();
      }
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }
    };
    const closeOnViewportChange = () => onClose();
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
  }, [onClose]);

  useEffect(() => {
    const frame = window.requestAnimationFrame(() => {
      menuRef.current
        ?.querySelector<HTMLButtonElement>('[role="menuitem"]:not([disabled])')
        ?.focus();
    });
    return () => window.cancelAnimationFrame(frame);
  }, []);

  const run = (action: () => void) => {
    onClose();
    action();
  };

  const emitView = (command: ViewCommand) => {
    run(() => onViewCommand(command));
  };

  return createPortal(
    <div
      ref={menuRef}
      className="tree-context-menu scene-context-menu"
      role="menu"
      aria-label={instance ? `实例 ${instance.name} 操作` : "视图操作"}
      style={{ left: position.x, top: position.y }}
      onContextMenu={(event) => event.preventDefault()}
      onMouseDown={(event) => event.stopPropagation()}
    >
      <div className="tree-context-heading" title={title}>
        {title}
      </div>

      {instance ? (
        <>
          {instance.hidden ? (
            <MenuAction
              icon={<EyeIcon />}
              label="显示此零件"
              onClick={() => run(() => onShowInstance?.())}
            />
          ) : (
            <MenuAction
              icon={<EyeOffIcon />}
              label="隐藏此零件"
              shortcut={hideShortcut}
              onClick={() => run(() => onHideInstance?.())}
            />
          )}
          {!instance.hidden && visibleInstanceCount > 1 ? (
            <MenuAction
              icon={<FocusSelectedIcon />}
              label="只显示此零件"
              onClick={() => run(() => onIsolateInstance?.())}
            />
          ) : null}
          {!instance.hidden ? (
            <MenuAction
              icon={<FitViewIcon />}
              label="居中到此零件"
              shortcut={focusShortcut}
              onClick={() => run(() => onFocusInstance?.())}
            />
          ) : null}
          <div className="tree-menu-sep" role="separator" />
        </>
      ) : null}

      <MenuAction
        icon={<FitViewIcon />}
        label="适配窗口 · 居中全部"
        shortcut={fitShortcut}
        onClick={() => emitView({ type: "fitAll" })}
      />
      {instance === null || instance.hidden ? (
        <MenuAction
          icon={<FocusSelectedIcon />}
          label="居中到选中零件"
          shortcut={focusShortcut}
          disabled={!instance && visibleInstanceCount === 0}
          onClick={() => emitView({ type: "focusSelected" })}
        />
      ) : null}

      <div className="scene-menu-section-label">标准视角</div>
      <div className="scene-menu-view-grid" role="group" aria-label="标准视角">
        {VIEW_PRESET_ORDER.map((preset) => (
          <button
            key={preset}
            type="button"
            role="menuitem"
            className="scene-menu-view-item"
            title={
              preset === "isometric"
                ? `等轴测视图（${isoShortcut}）`
                : preset === "bottom"
                  ? "仰视图 · 从下往上看"
                  : VIEW_PRESET_LABELS[preset]
            }
            onClick={() => emitView({ type: "preset", preset })}
          >
            {VIEW_PRESET_LABELS[preset]}
          </button>
        ))}
      </div>

      {hiddenCount > 0 ? (
        <>
          <div className="tree-menu-sep" role="separator" />
          <MenuAction
            icon={<EyeIcon />}
            label={`显示全部隐藏（${hiddenCount}）`}
            shortcut={showAllShortcut}
            onClick={() => run(() => onShowAllHidden?.())}
          />
        </>
      ) : null}
    </div>,
    document.body,
  );
}
