import type { ReactNode } from "react";
import type { ConstraintPickState, PickedAnchor } from "../lib/anchorPick";
import { CONSTRAINT_KIND_LABELS, CONSTRAINT_KINDS } from "../lib/assembly";
import type { AppSettings } from "../lib/settings";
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
  CoaxialIcon,
  FaceCoincidentIcon,
  GridIcon,
  PanelRightIcon,
  PointCoincidentIcon,
  RotateIcon,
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
  assemblyBusy: boolean;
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
  assemblyBusy,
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
  onCommitTransform,
  runAssemblyMutation,
}: VerificationPaneProps) {
  const activeAssembly =
    activeItem?.kind === "assembly" ? activeItem.assembly : null;
  const constraintsEnabled = activeAssembly !== null && !assemblyBusy;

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
            assemblyBusy={assemblyBusy}
            constraintPick={constraintPick}
            settings={settings}
            tone={tone}
            onActivateTab={onActivateTab}
            onCloseTab={onCloseTab}
            onPickAnchor={onPickAnchor}
            onCancelConstraintPick={onCancelConstraintPick}
            onSelectInstance={onSelectInstance}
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
            assemblyBusy={assemblyBusy}
            onSelectInstance={onSelectInstance}
            runAssemblyMutation={runAssemblyMutation}
            onCollapse={onToggleDetails}
          />
        </aside>
      ) : null}
    </div>
  );
}
