import type { ReactElement } from "react";
import { anchorKindLabel } from "../lib/assembly";
import type { ShortcutOverrides } from "../lib/shortcuts";
import type {
  ContributionKind,
  Part,
  PartGeometryView,
  RegisteredPlugin,
} from "../lib/types";
import type {
  RightTool,
  RunAssemblyMutation,
  ScultaHandlers,
  SelectedItemInfo,
} from "../lib/workbench";
import type { ViewportControllerRef } from "../lib/viewControl";
import AssemblyPanel from "./AssemblyPanel";
import ModelingPanel from "./ModelingPanel";
import {
  AssemblyIcon,
  CubeIcon,
  PanelRightIcon,
  PluginIcon,
  PropertiesIcon,
  TemplateIcon,
} from "./icons";

const TOOL_TABS: Array<{ id: RightTool; label: string; icon: ReactElement }> = [
  { id: "properties", label: "属性", icon: <PropertiesIcon aria-hidden="true" /> },
  { id: "model", label: "建模", icon: <CubeIcon aria-hidden="true" /> },
  { id: "assembly", label: "装配", icon: <AssemblyIcon aria-hidden="true" /> },
  { id: "plugins", label: "插件", icon: <PluginIcon aria-hidden="true" /> },
];

function contributionMeta(kind: ContributionKind): {
  label: string;
  icon: ReactElement;
} {
  switch (kind) {
    case "template":
      return { label: "模板", icon: <TemplateIcon aria-hidden="true" /> };
    default:
      // Defensive fallback if a newer host registers a kind this UI predates.
      return { label: "其他贡献", icon: <PluginIcon aria-hidden="true" /> };
  }
}

/**
 * Read-only, dense rendering of the plugins and contributions reported by the
 * Rust host. It only shows descriptors and never runs plugin code.
 */
export function PluginSnapshotList({ plugins }: { plugins: RegisteredPlugin[] }) {
  if (plugins.length === 0) {
    return <p className="panel-empty-inline">桌面后端没有报告任何已注册插件。</p>;
  }

  return (
    <ul className="plugin-list" aria-label="已注册插件">
      {plugins.map((plugin) => (
        <li key={plugin.manifest.id} className="plugin-item">
          <div className="plugin-head">
            <span className="plugin-icon" aria-hidden="true">
              <PluginIcon />
            </span>
            <div className="plugin-title-block">
              <div className="plugin-name-row">
                <strong className="plugin-name">{plugin.manifest.name}</strong>
                <span className="plugin-version">v{plugin.manifest.version}</span>
              </div>
              <code className="plugin-id">{plugin.manifest.id}</code>
            </div>
          </div>
          <p className="plugin-desc">{plugin.manifest.description || "（无描述）"}</p>
          {plugin.contributions.length === 0 ? (
            <p className="panel-empty-inline">此插件未注册贡献。</p>
          ) : (
            <ul
              className="contribution-list"
              aria-label={`${plugin.manifest.name} 的贡献`}
            >
              {plugin.contributions.map((contribution) => {
                const meta = contributionMeta(contribution.kind);
                return (
                  <li key={contribution.id} className="contribution-row">
                    <span className="contribution-icon" aria-hidden="true">
                      {meta.icon}
                    </span>
                    <div className="contribution-body">
                      <div className="contribution-top">
                        <span className="contribution-name">{contribution.name}</span>
                        <span className="contribution-kind">{meta.label}</span>
                      </div>
                      <p className="contribution-desc">{contribution.description}</p>
                      <code className="contribution-id">{contribution.id}</code>
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </li>
      ))}
    </ul>
  );
}

interface DetailDockProps {
  activeTool: RightTool;
  onSelectTool: (tool: RightTool) => void;
  selected: SelectedItemInfo | null;
  parts: Part[];
  plugins: RegisteredPlugin[];
  geometries: PartGeometryView[];
  projectId: string | null;
  sculta: ScultaHandlers;
  selectedInstanceId: string | null;
  hiddenInstanceIds: readonly string[];
  assemblyBusy: boolean;
  onSelectInstance: (instanceId: string | null) => void;
  onHiddenInstanceIdsChange: (hiddenIds: string[]) => void;
  viewportControllerRef: ViewportControllerRef;
  shortcutOverrides: ShortcutOverrides | undefined;
  runAssemblyMutation: RunAssemblyMutation;
  onCollapse: () => void;
}

/**
 * Detail dock underneath the model viewport: real snapshot properties of the
 * active object, the manual assembly editor, the Sculta modeler, and
 * registered plugin descriptors.
 */
export default function DetailDock({
  activeTool,
  onSelectTool,
  selected,
  parts,
  plugins,
  geometries,
  projectId,
  sculta,
  selectedInstanceId,
  hiddenInstanceIds,
  assemblyBusy,
  onSelectInstance,
  onHiddenInstanceIdsChange,
  viewportControllerRef,
  shortcutOverrides,
  runAssemblyMutation,
  onCollapse,
}: DetailDockProps) {
  const contributionCount = plugins.reduce(
    (total, plugin) => total + plugin.contributions.length,
    0,
  );

  const partMap = new Map(parts.map((part) => [part.id, part]));
  const selectedAssembly =
    selected?.kind === "assembly" ? selected.assembly : null;
  const selectedPart =
    selected?.kind === "part" ? partMap.get(selected.id) : undefined;
  const selectedPartGeometry =
    selected?.kind === "part"
      ? (geometries.find((entry) => entry.partId === selected.id) ?? null)
      : null;
  const assemblyInstances = selectedAssembly
    ? selectedAssembly.instances.map((instance) => ({
        instance,
        part: partMap.get(instance.partId),
      }))
    : [];
  const fixedInstanceCount = selectedAssembly
    ? selectedAssembly.instances.filter((instance) => instance.fixed).length
    : 0;
  const realInstanceCount = assemblyInstances.filter(
    ({ part }) =>
      part !== undefined && geometries.some((entry) => entry.partId === part.id),
  ).length;

  return (
    <div className="tool-window" aria-label="对象细节面板">
      <div className="tool-window-head">
        <div className="tool-tabs" role="tablist" aria-label="对象细节">
          {TOOL_TABS.map((tab) => {
            const isActive = activeTool === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                id={`tool-tab-${tab.id}`}
                className={`tool-tab${isActive ? " is-active" : ""}`}
                aria-selected={isActive}
                aria-controls={`tool-panel-${tab.id}`}
                tabIndex={isActive ? 0 : -1}
                onClick={() => onSelectTool(tab.id)}
                onKeyDown={(event) => {
                  if (
                    event.key !== "ArrowLeft" &&
                    event.key !== "ArrowRight" &&
                    event.key !== "Home" &&
                    event.key !== "End"
                  ) {
                    return;
                  }
                  event.preventDefault();
                  const currentIndex = TOOL_TABS.findIndex((entry) => entry.id === tab.id);
                  let nextIndex = currentIndex;
                  if (event.key === "ArrowLeft") {
                    nextIndex = (currentIndex - 1 + TOOL_TABS.length) % TOOL_TABS.length;
                  } else if (event.key === "ArrowRight") {
                    nextIndex = (currentIndex + 1) % TOOL_TABS.length;
                  } else if (event.key === "Home") {
                    nextIndex = 0;
                  } else if (event.key === "End") {
                    nextIndex = TOOL_TABS.length - 1;
                  }
                  const nextTool = TOOL_TABS[nextIndex];
                  onSelectTool(nextTool.id);
                  window.requestAnimationFrame(() => {
                    document.getElementById(`tool-tab-${nextTool.id}`)?.focus();
                  });
                }}
              >
                {tab.icon}
                <span>{tab.label}</span>
              </button>
            );
          })}
        </div>
        <button
          type="button"
          className="icon-button tool-collapse"
          aria-label="折叠对象细节"
          title="折叠对象细节"
          onClick={onCollapse}
        >
          <PanelRightIcon aria-hidden="true" />
        </button>
      </div>

      <div className="tool-window-body">
        {activeTool === "properties" ? (
          <div
            className="tool-panel properties-panel"
            id="tool-panel-properties"
            role="tabpanel"
            aria-labelledby="tool-tab-properties"
          >
            {selected === null ? (
              <div className="panel-empty">
                <span className="panel-empty-icon" aria-hidden="true">
                  <PropertiesIcon />
                </span>
                <strong>未选择对象</strong>
                <p>
                  在上方「工作对象」中选择零件或装配体，这里会显示后端返回的真实字段。
                </p>
              </div>
            ) : (
              <>
                <div className="prop-identity">
                  <span className="prop-icon" aria-hidden="true">
                    {selected.kind === "part" ? <CubeIcon /> : <AssemblyIcon />}
                  </span>
                  <div className="prop-identity-text">
                    <strong className="prop-name" title={selected.name}>
                      {selected.name}
                    </strong>
                    <span className="prop-type">
                      {selected.kind === "part"
                        ? selectedPartGeometry
                          ? "零件 · Sculta 真实几何"
                          : "零件 · 尚未生成几何"
                        : `装配体 · ${realInstanceCount}/${assemblyInstances.length} 个实例有真实几何`}
                    </span>
                  </div>
                </div>

                <section className="prop-section" aria-label="基本字段">
                  <h3 className="prop-section-title">基本字段</h3>
                  <dl className="prop-table">
                    <div className="prop-row">
                      <dt className="prop-key">名称</dt>
                      <dd className="prop-value">{selected.name}</dd>
                    </div>
                    <div className="prop-row">
                      <dt className="prop-key">ID</dt>
                      <dd className="prop-value prop-value--mono">{selected.id}</dd>
                    </div>
                    <div className="prop-row">
                      <dt className="prop-key">类型</dt>
                      <dd className="prop-value">
                        {selected.kind === "part" ? "零件" : "装配体"}
                      </dd>
                    </div>
                    {selected.kind === "part" ? (
                      <div className="prop-row">
                        <dt className="prop-key">几何</dt>
                        <dd className="prop-value">
                          {selectedPartGeometry
                            ? `Sculta 真实几何 · ${selectedPartGeometry.triangles} 三角面`
                            : "尚未生成（显示占位预览）"}
                        </dd>
                      </div>
                    ) : null}
                    <div className="prop-row">
                      <dt className="prop-key">描述</dt>
                      <dd
                        className={`prop-value${
                          selected.description.trim() === "" ? " prop-value--empty" : ""
                        }`}
                      >
                        {selected.description.trim() === "" ? "（无描述）" : selected.description}
                      </dd>
                    </div>
                    {selected.kind === "part" ? (
                      <div className="prop-row">
                        <dt className="prop-key">锚点</dt>
                        <dd className="prop-value">{selectedPart?.anchors.length ?? 0} 个</dd>
                      </div>
                    ) : null}
                  </dl>
                </section>

                {selected.kind === "assembly" && selectedAssembly ? (
                  <>
                    <section className="prop-section" aria-label="装配概况">
                      <h3 className="prop-section-title">装配概况</h3>
                      <dl className="prop-table">
                        <div className="prop-row">
                          <dt className="prop-key">实例</dt>
                          <dd className="prop-value">{selectedAssembly.instances.length} 个</dd>
                        </div>
                        <div className="prop-row">
                          <dt className="prop-key">约束</dt>
                          <dd className="prop-value">{selectedAssembly.constraints.length} 个</dd>
                        </div>
                        <div className="prop-row">
                          <dt className="prop-key">固定实例</dt>
                          <dd className="prop-value">{fixedInstanceCount} 个</dd>
                        </div>
                      </dl>
                    </section>
                    <section className="prop-section" aria-label="实例列表">
                      <h3 className="prop-section-title">
                        实例
                        <span className="prop-count">{assemblyInstances.length}</span>
                      </h3>
                      {assemblyInstances.length === 0 ? (
                        <p className="panel-empty-inline">从「装配」工具添加零件开始装配</p>
                      ) : (
                        <ul className="linked-list">
                          {assemblyInstances.map(({ instance, part }) => (
                            <li
                              key={instance.id}
                              className={`linked-row${part ? "" : " linked-row--missing"}`}
                              title={instance.id}
                            >
                              <CubeIcon aria-hidden="true" />
                              <span className="linked-name">
                                {instance.name.trim() === "" ? instance.id : instance.name}
                              </span>
                              {instance.fixed ? <span className="tag-muted">固定</span> : null}
                              <code className="linked-id">
                                {part ? part.name || part.id : "零件引用缺失"}
                              </code>
                            </li>
                          ))}
                        </ul>
                      )}
                    </section>
                  </>
                ) : null}

                {selected.kind === "part" ? (
                  <section className="prop-section" aria-label="锚点">
                    <h3 className="prop-section-title">
                      锚点
                      <span className="prop-count">{selectedPart?.anchors.length ?? 0}</span>
                    </h3>
                    {selectedPart === undefined ? (
                      <p className="panel-empty-inline">零件不在当前项目快照中。</p>
                    ) : selectedPart.anchors.length === 0 ? (
                      <p className="panel-empty-inline">该零件没有预定义锚点。</p>
                    ) : (
                      <ul className="linked-list">
                        {selectedPart.anchors.map((anchor) => (
                          <li key={anchor.id} className="linked-row" title={anchor.id}>
                            <span className="linked-name">
                              {anchor.name.trim() === "" ? anchor.id : anchor.name}
                            </span>
                            <code className="linked-id">{anchorKindLabel(anchor.kind)}</code>
                          </li>
                        ))}
                      </ul>
                    )}
                   </section>
                 ) : null}
              </>
            )}
          </div>
        ) : null}

        {activeTool === "assembly" ? (
          <AssemblyPanel
            key={selectedAssembly?.id ?? "no-assembly"}
            assembly={selectedAssembly}
            parts={parts}
            selectedInstanceId={selectedInstanceId}
            hiddenInstanceIds={hiddenInstanceIds}
            busy={assemblyBusy}
            onSelectInstance={onSelectInstance}
            onHiddenInstanceIdsChange={onHiddenInstanceIdsChange}
            viewportControllerRef={viewportControllerRef}
            shortcutOverrides={shortcutOverrides}
            runAssemblyMutation={runAssemblyMutation}
          />
        ) : null}

        {/*
          The modeling panel stays mounted while hidden so unsaved scripts
          survive switching between the dock tabs. Its key resets drafts when
          the active project changes.
        */}
        <ModelingPanel
          key={projectId ?? "no-project"}
          projectId={projectId}
          selected={selected}
          part={selectedPart ?? null}
          geometry={selectedPartGeometry}
          handlers={sculta}
          hidden={activeTool !== "model"}
        />

        {activeTool === "plugins" ? (
          <div
            className="tool-panel plugins-panel"
            id="tool-panel-plugins"
            role="tabpanel"
            aria-labelledby="tool-tab-plugins"
          >
            <div className="panel-meta-row">
              <span>
                {plugins.length} 个插件 · {contributionCount} 项贡献
              </span>
              <span className="tag-muted">只读快照</span>
            </div>
            <PluginSnapshotList plugins={plugins} />
          </div>
        ) : null}
      </div>
    </div>
  );
}
