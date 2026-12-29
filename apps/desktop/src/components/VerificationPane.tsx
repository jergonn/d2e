import type { ReactNode } from "react";
import type { ConstraintPickState, PickedAnchor } from "../lib/anchorPick";
import { CONSTRAINT_KIND_LABELS, CONSTRAINT_KINDS } from "../lib/assembly";
import type { AppSettings } from "../lib/settings";
import { shortcutLabel } from "../lib/shortcuts";
import type {
  ViewCommand,
  ViewportControllerRef,
} from "../lib/viewControl";
import type {
  ConstraintKind,
  Part,
  PartGeometryView,
  RegisteredPlugin,
} from "../lib/types";
import type {
  CommitInstanceTransform,
  OpenTabView,
  RightTool,
  RunAssemblyMutation,
  ScultaHandlers,
  SelectedItemInfo,
  ViewSettingKey,
} from "../lib/workbench";
import DetailDock from "./DetailDock";
import EditorArea from "./EditorArea";
import {
  AxesIcon,
  BottomViewIcon,
  CoaxialIcon,
  FaceCoincidentIcon,
  FitViewIcon,
  FocusSelectedIcon,
  GridIcon,
  IsoViewIcon,
  PanelRightIcon,
  PointCoincidentIcon,
  RotateIcon,
  TopViewIcon,
} from "./icons";

interface VerificationPaneProps {
  parts: Part[];
  plugins: RegisteredPlugin[];
  geometries: PartGeometryView[];
  projectId: string | null;
  sculta: ScultaHandlers;
  tabs: OpenTabView[];
  activeTabId: string | null;
  activeItem: SelectedItemInfo | null;
  selectedInstanceId: string | null;
  hiddenInstanceIds: readonly string[];
  assemblyBusy: boolean;
  viewportControllerRef: ViewportControllerRef;
  constraintPick: ConstraintPickState | null;
  constraintFeedback: string | null;
  settings: AppSettings;
  tone: "dark" | "light";
  tool: RightTool;
  detailsVisible: boolean;
  onSelectTool: (tool: RightTool) => void;
  onToggleDetails: () => void;
  onToggleView: (key: ViewSettingKey) => void;
  onActivateTab: (tabId: string) => void;
  onCloseTab: (tabId: string) => void;
  onPickAnchor: (pick: PickedAnchor) => void;
  onCancelConstraintPick: () => void;
  onStartConstraintPick: (kind: ConstraintKind) => void;
  onSelectInstance: (instanceId: string | null) => void;
  onHiddenInstanceIdsChange: (hiddenIds: string[]) => void;
  onCommitTransform: CommitInstanceTransform;
  runAssemblyMutation: RunAssemblyMutation;
}

const CONSTRAINT_ICONS: Record<ConstraintKind, ReactNode> = {
  faceCoincident: <FaceCoincidentIcon aria-hidden="true" />,
  coaxial: <CoaxialIcon aria-hidden="true" />,
  pointCoincident: <PointCoincidentIcon aria-hidden="true" />,
};

/**
 * Primary workbench surface. The centre column owns its compact grouped tool
 * ribbon (constraints, view, panels) above the editor tabs and viewport, while
 * the project explorer and the collapsible detail inspector span the full
 * workspace height on either side.
 */
export default function VerificationPane({
  parts,
  plugins,
  geometries,
  projectId,
  sculta,
  tabs,
  activeTabId,
  activeItem,
  selectedInstanceId,
  hiddenInstanceIds,
  assemblyBusy,
  viewportControllerRef,
  constraintPick,
  constraintFeedback,
  settings,
  tone,
  tool,
  detailsVisible,
  onSelectTool,
  onToggleDetails,
  onToggleView,
  onActivateTab,
  onCloseTab,
  onPickAnchor,
  onCancelConstraintPick,
  onStartConstraintPick,
  onSelectInstance,
  onHiddenInstanceIdsChange,
  onCommitTransform,
  runAssemblyMutation,
}: VerificationPaneProps) {
  const activeAssembly =
    activeItem?.kind === "assembly" ? activeItem.assembly : null;
  const constraintsEnabled = activeAssembly !== null && !assemblyBusy;
  const canView = activeItem !== null;
  const canFocusSelected =
    activeItem?.kind === "assembly" && selectedInstanceId !== null;
  const runViewCommand = (command: ViewCommand) => {
    viewportControllerRef.current?.execute(command);
  };
  const shortcut = (actionId: Parameters<typeof shortcutLabel>[1]) =>
    shortcutLabel(settings.shortcutOverrides, actionId);

  return (
    <div className="verify-pane" aria-label="模型工作台">
      <div className="verify-center">
        <div className="ribbon" role="toolbar" aria-label="模型工作台工具栏">
          <div className="ribbon-group">
            <span className="ribbon-label">约束</span>
            <div className="ribbon-tools" role="group" aria-label="装配约束">
              {CONSTRAINT_KINDS.map((kind) => {
                const active = constraintPick?.kind === kind;
                const label = CONSTRAINT_KIND_LABELS[kind];
                return (
                  <button
                    key={kind}
                    type="button"
                    className={`ribbon-tool${active ? " is-active" : ""}${
                      constraintsEnabled ? "" : " is-disabled"
                    }`}
                    aria-pressed={active}
                    aria-disabled={!constraintsEnabled}
                    aria-label={label}
                    data-tooltip={constraintsEnabled ? label : `${label} · 需打开装配体`}
                    onClick={() => {
                      if (constraintsEnabled) {
                        onStartConstraintPick(kind);
                      }
                    }}
                  >
                    {CONSTRAINT_ICONS[kind]}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="ribbon-group">
            <span className="ribbon-label">视图</span>
            <div className="ribbon-tools" role="group" aria-label="视图显示">
              <button
                type="button"
                className={`ribbon-tool${settings.showGrid ? " is-active" : ""}`}
                aria-pressed={settings.showGrid}
                aria-label="显示参考网格"
                data-tooltip="参考网格"
                onClick={() => onToggleView("showGrid")}
              >
                <GridIcon aria-hidden="true" />
              </button>
              <button
                type="button"
                className={`ribbon-tool${settings.showAxes ? " is-active" : ""}`}
                aria-pressed={settings.showAxes}
                aria-label="显示坐标轴"
                data-tooltip="坐标轴"
                onClick={() => onToggleView("showAxes")}
              >
                <AxesIcon aria-hidden="true" />
              </button>
              <button
                type="button"
                className={`ribbon-tool${settings.autoRotate ? " is-active" : ""}`}
                aria-pressed={settings.autoRotate}
                aria-label="自动旋转预览"
                data-tooltip="自动旋转"
                onClick={() => onToggleView("autoRotate")}
              >
                <RotateIcon aria-hidden="true" />
              </button>
            </div>
          </div>

          <div className="ribbon-group">
            <span className="ribbon-label">面板</span>
            <div className="ribbon-tools" role="group" aria-label="面板显示">
              <button
                type="button"
                className={`ribbon-tool${detailsVisible ? " is-active" : ""}`}
                aria-pressed={detailsVisible}
                aria-label={detailsVisible ? "折叠对象细节" : "展开对象细节"}
                data-tooltip="对象细节"
                onClick={onToggleDetails}
              >
                <PanelRightIcon aria-hidden="true" />
              </button>
            </div>
          </div>

          <div className="ribbon-group">
            <span className="ribbon-label">居中 / 视角</span>
            <div
              className="ribbon-tools"
              role="group"
              aria-label="模型居中与标准视角"
            >
              <button
                type="button"
                className={`ribbon-tool${canView ? "" : " is-disabled"}`}
                aria-disabled={!canView}
                aria-label="居中并适配窗口"
                data-tooltip={`适配窗口 · 居中全部 (${shortcut("viewFit")})`}
                onClick={() => {
                  if (canView) {
                    runViewCommand({ type: "fitAll" });
                  }
                }}
              >
                <FitViewIcon aria-hidden="true" />
              </button>
              <button
                type="button"
                className={`ribbon-tool${canFocusSelected ? "" : " is-disabled"}`}
                aria-disabled={!canFocusSelected}
                aria-label="居中到选中零件"
                data-tooltip={`居中选中 (${shortcut("viewFocusSelected")})`}
                onClick={() => {
                  if (canFocusSelected) {
                    runViewCommand({ type: "focusSelected" });
                  }
                }}
              >
                <FocusSelectedIcon aria-hidden="true" />
              </button>
              <span className="ribbon-divider" aria-hidden="true" />
              <button
                type="button"
                className={`ribbon-tool${canView ? "" : " is-disabled"}`}
                aria-disabled={!canView}
                aria-label="等轴测视图"
                data-tooltip={`等轴测 · 重置视角 (${shortcut("viewIsometric")})`}
                onClick={() => {
                  if (canView) {
                    runViewCommand({ type: "preset", preset: "isometric" });
                  }
                }}
              >
                <IsoViewIcon aria-hidden="true" />
              </button>
              <button
                type="button"
                className={`ribbon-tool${canView ? "" : " is-disabled"}`}
                aria-disabled={!canView}
                aria-label="俯视图"
                data-tooltip="俯视图 · 从上方观察"
                onClick={() => {
                  if (canView) {
                    runViewCommand({ type: "preset", preset: "top" });
                  }
                }}
              >
                <TopViewIcon aria-hidden="true" />
              </button>
              <button
                type="button"
                className={`ribbon-tool${canView ? "" : " is-disabled"}`}
                aria-disabled={!canView}
                aria-label="仰视图 · 从下往上看"
                data-tooltip="仰视图 · 从下往上看"
                onClick={() => {
                  if (canView) {
                    runViewCommand({ type: "preset", preset: "bottom" });
                  }
                }}
              >
                <BottomViewIcon aria-hidden="true" />
              </button>
            </div>
          </div>

          {constraintFeedback !== null ? (
            <span className="ribbon-feedback" role="alert" title={constraintFeedback}>
              {constraintFeedback}
            </span>
          ) : null}
        </div>

        <div className="verify-editor">
          <EditorArea
            tabs={tabs}
            activeTabId={activeTabId}
            activeItem={activeItem}
            parts={parts}
            geometries={geometries}
            selectedInstanceId={selectedInstanceId}
            hiddenInstanceIds={hiddenInstanceIds}
            assemblyBusy={assemblyBusy}
            viewportControllerRef={viewportControllerRef}
            constraintPick={constraintPick}
            settings={settings}
            tone={tone}
            onActivateTab={onActivateTab}
            onCloseTab={onCloseTab}
            onPickAnchor={onPickAnchor}
            onCancelConstraintPick={onCancelConstraintPick}
            onSelectInstance={onSelectInstance}
            onHiddenInstanceIdsChange={onHiddenInstanceIdsChange}
            onCommitTransform={onCommitTransform}
          />
        </div>
      </div>

      {detailsVisible ? (
        <aside className="verify-details" aria-label="对象细节">
          <DetailDock
            activeTool={tool}
            onSelectTool={onSelectTool}
            selected={activeItem}
            parts={parts}
            plugins={plugins}
            geometries={geometries}
            projectId={projectId}
            sculta={sculta}
            selectedInstanceId={selectedInstanceId}
            hiddenInstanceIds={hiddenInstanceIds}
            assemblyBusy={assemblyBusy}
            onSelectInstance={onSelectInstance}
            onHiddenInstanceIdsChange={onHiddenInstanceIdsChange}
            viewportControllerRef={viewportControllerRef}
            shortcutOverrides={settings.shortcutOverrides}
            runAssemblyMutation={runAssemblyMutation}
            onCollapse={onToggleDetails}
          />
        </aside>
      ) : null}
    </div>
  );
}
