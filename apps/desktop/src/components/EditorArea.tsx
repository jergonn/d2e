import { lazy, Suspense, useRef, type KeyboardEvent as ReactKeyboardEvent } from "react";
import type { ConstraintPickState, PickedAnchor } from "../lib/anchorPick";
import type { AppSettings } from "../lib/settings";
import type { Part, PartGeometryView } from "../lib/types";
import type { ViewportControllerRef } from "../lib/viewControl";
import type {
  CommitInstanceTransform,
  OpenTabView,
  SelectedItemInfo,
} from "../lib/workbench";
import {
  AssemblyIcon,
  CloseIcon,
  CubeIcon,
} from "./icons";

const Viewport = lazy(() => import("./Viewport"));

interface EditorAreaProps {
  tabs: OpenTabView[];
  activeTabId: string | null;
  activeItem: SelectedItemInfo | null;
  parts: Part[];
  geometries: PartGeometryView[];
  selectedInstanceId: string | null;
  hiddenInstanceIds: readonly string[];
  assemblyBusy: boolean;
  viewportControllerRef: ViewportControllerRef;
  constraintPick: ConstraintPickState | null;
  settings: AppSettings;
  tone: "dark" | "light";
  onActivateTab: (tabId: string) => void;
  onCloseTab: (tabId: string) => void;
  onPickAnchor: (pick: PickedAnchor) => void;
  onCancelConstraintPick: () => void;
  onSelectInstance: (instanceId: string | null) => void;
  onHiddenInstanceIdsChange: (hiddenIds: string[]) => void;
  onCommitTransform: CommitInstanceTransform;
}

/**
 * Model preview: a compact strip of open objects above either the Three.js
 * viewport for the active target or a quiet empty state.
 */
export default function EditorArea({
  tabs,
  activeTabId,
  activeItem,
  parts,
  geometries,
  selectedInstanceId,
  hiddenInstanceIds,
  assemblyBusy,
  viewportControllerRef,
  constraintPick,
  settings,
  tone,
  onActivateTab,
  onCloseTab,
  onPickAnchor,
  onCancelConstraintPick,
  onSelectInstance,
  onHiddenInstanceIdsChange,
  onCommitTransform,
}: EditorAreaProps) {
  const tabRefs = useRef<Record<string, HTMLButtonElement | null>>({});
  const activeTab = tabs.find((tab) => tab.id === activeTabId) ?? null;

  const focusTab = (tabId: string | null) => {
    if (tabId === null) {
      return;
    }
    window.requestAnimationFrame(() => tabRefs.current[tabId]?.focus());
  };

  const closeTab = (tabId: string, index: number) => {
    const remaining = tabs.filter((tab) => tab.id !== tabId);
    const nextActiveId =
      tabId === activeTabId
        ? (remaining[Math.min(index, remaining.length - 1)]?.id ?? null)
        : activeTabId;
    onCloseTab(tabId);
    focusTab(nextActiveId);
  };

  const handleTabKeyDown = (
    event: ReactKeyboardEvent<HTMLButtonElement>,
    tab: OpenTabView,
    index: number,
  ) => {
    if (event.key === "Delete") {
      event.preventDefault();
      closeTab(tab.id, index);
      return;
    }
    let nextIndex: number | null = null;
    if (event.key === "ArrowRight") {
      nextIndex = (index + 1) % tabs.length;
    } else if (event.key === "ArrowLeft") {
      nextIndex = (index - 1 + tabs.length) % tabs.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = tabs.length - 1;
    }
    if (nextIndex === null) {
      return;
    }
    event.preventDefault();
    const target = tabs[nextIndex];
    onActivateTab(target.id);
    focusTab(target.id);
  };

  return (
    <section className="editor" aria-label="模型预览">
      <div className="editor-tabs" role="tablist" aria-label="打开的对象">
        {tabs.length === 0 ? (
          <span className="editor-tabs-empty" />
        ) : (
          tabs.map((tab, index) => {
            const isActive = tab.id === activeTabId;
            return (
              <div key={tab.id} className={`editor-tab${isActive ? " is-active" : ""}`}>
                <button
                  ref={(node) => {
                    tabRefs.current[tab.id] = node;
                  }}
                  type="button"
                  role="tab"
                  id={`editor-tab-${index}`}
                  className="editor-tab-main"
                  aria-selected={isActive}
                  aria-controls="editor-panel"
                  tabIndex={isActive ? 0 : -1}
                  title={tab.name}
                  onClick={() => onActivateTab(tab.id)}
                  onKeyDown={(event) => handleTabKeyDown(event, tab, index)}
                >
                  {tab.kind === "part" ? (
                    <CubeIcon aria-hidden="true" />
                  ) : (
                    <AssemblyIcon aria-hidden="true" />
                  )}
                  <span className="editor-tab-label">{tab.name}</span>
                </button>
                <button
                  type="button"
                  className="editor-tab-close"
                  aria-label={`关闭 ${tab.name}`}
                  title="关闭标签页"
                  tabIndex={isActive ? 0 : -1}
                  onClick={() => closeTab(tab.id, index)}
                >
                  <CloseIcon aria-hidden="true" />
                </button>
              </div>
            );
          })
        )}
      </div>

      <div
        className="editor-body"
        id="editor-panel"
        role={activeTab !== null ? "tabpanel" : undefined}
        aria-labelledby={
          activeTab !== null ? `editor-tab-${tabs.findIndex((tab) => tab.id === activeTab.id)}` : undefined
        }
      >
        {activeTab === null ? (
          <div className="editor-empty">
            <CubeIcon className="editor-empty-icon" aria-hidden="true" />
            <p className="editor-empty-title">未选择模型</p>
          </div>
        ) : activeItem === null ? (
          <div className="editor-empty" role="status">
            <p className="editor-empty-title">文件不可用</p>
          </div>
        ) : (
          <div
            className="editor-surface"
            role="region"
            aria-label={`${activeItem.name} 三维预览`}
          >
            <Suspense fallback={<div className="viewport-boot" aria-hidden="true" />}>
              <Viewport
                key={activeTab.id}
                item={{ kind: activeItem.kind, id: activeItem.id, name: activeItem.name }}
                assembly={activeItem.kind === "assembly" ? activeItem.assembly : null}
                parts={parts}
                geometries={geometries}
                selectedInstanceId={selectedInstanceId}
                hiddenInstanceIds={hiddenInstanceIds}
                busy={assemblyBusy}
                viewportControllerRef={viewportControllerRef}
                constraintPick={constraintPick}
                onPickAnchor={onPickAnchor}
                onCancelConstraintPick={onCancelConstraintPick}
                onSelectInstance={onSelectInstance}
                onHiddenInstanceIdsChange={onHiddenInstanceIdsChange}
                onCommitTransform={onCommitTransform}
                settings={settings}
                tone={tone}
              />
            </Suspense>
          </div>
        )}
      </div>
    </section>
  );
}
