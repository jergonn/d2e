import { useEffect, useState, type FormEvent } from "react";
import {
  addAssemblyInstance,
  removeAssemblyConstraint,
  removeAssemblyInstance,
  setInstanceFixed,
  setInstanceTransform,
} from "../lib/backend";
import {
  CONSTRAINED_INSTANCE_NOTE,
  constraintKindLabel,
  eulerDegreesToQuaternion,
  formatNumber,
  instanceConstraintCount,
  isInstanceDriven,
  parseFiniteNumber,
  quaternionToEulerDegrees,
} from "../lib/assembly";
import type { ShortcutOverrides } from "../lib/shortcuts";
import type {
  Assembly,
  AssemblyInstance,
  Part,
  Transform,
} from "../lib/types";
import type { ViewportControllerRef } from "../lib/viewControl";
import type { RunAssemblyMutation } from "../lib/workbench";
import {
  AlertIcon,
  AssemblyIcon,
  CloseIcon,
  CubeIcon,
  EyeIcon,
  EyeOffIcon,
  InfoIcon,
} from "./icons";
import SceneContextMenu from "./SceneContextMenu";

/**
 * Manual assembly tool window. Every button / form submit calls one of the
 * six typed backend wrappers through `runAssemblyMutation`, which installs the
 * snapshot returned by Rust. Nothing here edits domain data optimistically.
 */

export interface AssemblyPanelProps {
  assembly: Assembly | null;
  parts: Part[];
  selectedInstanceId: string | null;
  hiddenInstanceIds: readonly string[];
  busy: boolean;
  onSelectInstance: (instanceId: string | null) => void;
  onHiddenInstanceIdsChange: (hiddenIds: string[]) => void;
  viewportControllerRef: ViewportControllerRef;
  shortcutOverrides: ShortcutOverrides | undefined;
  runAssemblyMutation: RunAssemblyMutation;
}

function ErrorLine({ message }: { message: string | null }) {
  if (message === null) {
    return null;
  }
  return (
    <p className="inline-error" role="alert">
      <AlertIcon aria-hidden="true" />
      <span>{message}</span>
    </p>
  );
}

function displayInstanceName(instance: AssemblyInstance | undefined): string {
  if (!instance) {
    return "未知实例";
  }
  return instance.name.trim() === "" ? instance.id : instance.name;
}

export default function AssemblyPanel({
  assembly,
  parts,
  selectedInstanceId,
  hiddenInstanceIds,
  busy,
  onSelectInstance,
  onHiddenInstanceIdsChange,
  viewportControllerRef,
  shortcutOverrides,
  runAssemblyMutation,
}: AssemblyPanelProps) {
  const [partChoice, setPartChoice] = useState("");
  const [instanceError, setInstanceError] = useState<string | null>(null);
  const [constraintListError, setConstraintListError] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
    instanceId: string;
  } | null>(null);

  if (assembly === null) {
    return (
      <div
        className="tool-panel assembly-panel"
        id="tool-panel-assembly"
        role="tabpanel"
        aria-labelledby="tool-tab-assembly"
      >
        <div className="panel-empty">
          <span className="panel-empty-icon" aria-hidden="true">
            <AssemblyIcon />
          </span>
          <strong>未打开装配体</strong>
          <p>在「资源管理器」中打开一个装配体，这里会显示实例、约束与手动装配控件。</p>
        </div>
      </div>
    );
  }

  const partMap = new Map(parts.map((part) => [part.id, part]));
  const instances = assembly.instances;
  const addPartId = parts.some((part) => part.id === partChoice)
    ? partChoice
    : (parts[0]?.id ?? "");
  const selectedInstance =
    instances.find((instance) => instance.id === selectedInstanceId) ?? null;
  const hiddenSet = new Set(hiddenInstanceIds);
  const hiddenInstanceCount = instances.filter((instance) =>
    hiddenSet.has(instance.id),
  ).length;
  const visibleInstanceCount = instances.length - hiddenInstanceCount;
  const contextMenuInstance =
    contextMenu === null
      ? null
      : (instances.find((instance) => instance.id === contextMenu.instanceId) ?? null);

  const setInstanceHidden = (instanceId: string, hidden: boolean) => {
    if (hidden) {
      if (!hiddenSet.has(instanceId)) {
        onHiddenInstanceIdsChange([...hiddenInstanceIds, instanceId]);
      }
      return;
    }
    onHiddenInstanceIdsChange(
      hiddenInstanceIds.filter((entry) => entry !== instanceId),
    );
  };

  const showAllInstances = () => {
    onHiddenInstanceIdsChange([]);
  };

  const isolateInstance = (instanceId: string) => {
    onHiddenInstanceIdsChange(
      instances
        .filter((instance) => instance.id !== instanceId)
        .map((instance) => instance.id),
    );
    viewportControllerRef.current?.execute({
      type: "focusInstance",
      instanceId,
    });
  };

  const focusInstance = (instanceId: string) => {
    viewportControllerRef.current?.execute({
      type: "focusInstance",
      instanceId,
    });
  };

  const handleAddInstance = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) {
      return;
    }
    if (addPartId === "") {
      setInstanceError("当前项目没有可用零件：请先在资源管理器中创建零件。");
      return;
    }
    setInstanceError(null);
    const message = await runAssemblyMutation(() =>
      addAssemblyInstance(assembly.id, addPartId),
    );
    if (message !== null) {
      setInstanceError(message);
    }
  };

  const handleToggleFixed = async (instance: AssemblyInstance) => {
    if (busy) {
      return;
    }
    setInstanceError(null);
    const message = await runAssemblyMutation(() =>
      setInstanceFixed(assembly.id, instance.id, !instance.fixed),
    );
    if (message !== null) {
      setInstanceError(message);
    }
  };

  const handleRemoveInstance = async (instance: AssemblyInstance) => {
    if (busy) {
      return;
    }
    setInstanceError(null);
    setConstraintListError(null);
    const message = await runAssemblyMutation(() =>
      removeAssemblyInstance(assembly.id, instance.id),
    );
    if (message !== null) {
      setInstanceError(message);
    }
  };

  const handleRemoveConstraint = async (constraintId: string) => {
    if (busy) {
      return;
    }
    setConstraintListError(null);
    const message = await runAssemblyMutation(() =>
      removeAssemblyConstraint(assembly.id, constraintId),
    );
    if (message !== null) {
      setConstraintListError(message);
    }
  };

  return (
    <div
      className="tool-panel assembly-panel"
      id="tool-panel-assembly"
      role="tabpanel"
      aria-labelledby="tool-tab-assembly"
    >
      <div className="panel-meta-row">
        <span>
          {instances.length} 个实例 · {assembly.constraints.length} 个约束
        </span>
        <span className="tag-muted">占位几何</span>
      </div>

      <form className="asm-add-row" onSubmit={handleAddInstance} noValidate>
        <label className="visually-hidden" htmlFor="asm-add-part">
          选择要添加的零件
        </label>
        <select
          id="asm-add-part"
          className="asm-select"
          value={addPartId}
          disabled={busy || parts.length === 0}
          onChange={(event) => {
            setPartChoice(event.target.value);
            setInstanceError(null);
          }}
        >
          {parts.length === 0 ? (
            <option value="">当前项目没有零件</option>
          ) : (
            parts.map((part) => (
              <option key={part.id} value={part.id}>
                {part.name.trim() === "" ? part.id : part.name}
              </option>
            ))
          )}
        </select>
        <button
          type="submit"
          className="secondary-button asm-button"
          disabled={busy || parts.length === 0 || addPartId === ""}
        >
          添加实例
        </button>
      </form>
      {parts.length === 0 ? (
        <p className="asm-hint">当前项目还没有零件，请先在资源管理器中创建零件。</p>
      ) : null}

      <section className="asm-section" aria-label="实例列表">
        <h3 className="prop-section-title">
          实例
          <span className="prop-count">{instances.length}</span>
          {hiddenInstanceCount > 0 ? (
            <button
              type="button"
              className="link-button prop-section-action"
              title="显示全部隐藏实例"
              onClick={showAllInstances}
            >
              显示全部（{hiddenInstanceCount}）
            </button>
          ) : null}
        </h3>
        {instances.length === 0 ? (
          <p className="panel-empty-inline">从上方添加零件开始装配</p>
        ) : (
          <ul className="asm-instance-list">
            {instances.map((instance) => {
              const part = partMap.get(instance.partId);
              const constraintCount = instanceConstraintCount(assembly, instance.id);
              const selected = instance.id === selectedInstanceId;
              const isHidden = hiddenSet.has(instance.id);
              const instanceName = displayInstanceName(instance);
              return (
                <li
                  key={instance.id}
                  className={`asm-instance-row${selected ? " is-selected" : ""}${
                    isHidden ? " is-hidden" : ""
                  }`}
                  onContextMenu={(event) => {
                    event.preventDefault();
                    if (!isHidden) {
                      onSelectInstance(instance.id);
                    }
                    setContextMenu({
                      x: event.clientX,
                      y: event.clientY,
                      instanceId: instance.id,
                    });
                  }}
                >
                  <button
                    type="button"
                    className="asm-instance-select"
                    aria-pressed={selected}
                    disabled={isHidden}
                    title={
                      isHidden
                        ? "实例已隐藏，请先点击眼睛按钮或右键菜单显示"
                        : `选择实例 ${instanceName}`
                    }
                    onClick={() => {
                      if (!isHidden) {
                        onSelectInstance(selected ? null : instance.id);
                      }
                    }}
                  >
                    <CubeIcon aria-hidden="true" />
                    <span className="asm-instance-text">
                      <span className="asm-instance-name">{instanceName}</span>
                      <span
                        className={`asm-instance-sub${
                          part ? "" : " asm-instance-sub--missing"
                        }`}
                      >
                        {part
                          ? part.name.trim() === ""
                            ? part.id
                            : part.name
                          : "零件引用未解析"}
                        {constraintCount > 0 ? ` · ${constraintCount} 个约束` : ""}
                        {isHidden ? " · 已隐藏" : ""}
                      </span>
                    </span>
                  </button>
                  <div className="asm-instance-actions">
                    <button
                      type="button"
                      className={`icon-button asm-visibility-toggle${
                        isHidden ? " is-off" : ""
                      }`}
                      aria-label={`${isHidden ? "显示" : "隐藏"}实例 ${instanceName}`}
                      title={isHidden ? "显示实例" : "隐藏实例"}
                      onClick={() => setInstanceHidden(instance.id, !isHidden)}
                    >
                      {isHidden ? (
                        <EyeOffIcon aria-hidden="true" />
                      ) : (
                        <EyeIcon aria-hidden="true" />
                      )}
                    </button>
                    <button
                      type="button"
                      className="asm-chip"
                      aria-pressed={instance.fixed}
                      aria-label={`${instance.fixed ? "取消固定" : "固定"} ${instanceName}`}
                      title={
                        instance.fixed ? "已固定，点击取消固定" : "未固定，点击设为固定"
                      }
                      disabled={busy}
                      onClick={() => void handleToggleFixed(instance)}
                    >
                      固定
                    </button>
                    <button
                      type="button"
                      className="icon-button"
                      aria-label={`移除实例 ${instanceName}`}
                      title="移除实例（其约束也会被移除）"
                      disabled={busy}
                      onClick={() => void handleRemoveInstance(instance)}
                    >
                      <CloseIcon aria-hidden="true" />
                    </button>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
        {instances.length > 0 ? (
          <p className="asm-hint">
            点击眼睛按钮或右键实例，可隐藏、单独显示、居中或切换观察视角。
          </p>
        ) : null}
        <ErrorLine message={instanceError} />
      </section>

      <section className="asm-section" aria-label="实例变换">
        <h3 className="prop-section-title">实例变换</h3>
        {selectedInstance === null ? (
          <p className="panel-empty-inline">
            在列表或三维视图中选择一个实例，即可编辑它的平移与旋转。
          </p>
        ) : (
          <TransformEditor
            key={selectedInstance.id}
            assembly={assembly}
            instance={selectedInstance}
            busy={busy}
            runAssemblyMutation={runAssemblyMutation}
          />
        )}
      </section>

      <section className="asm-section" aria-label="约束列表">
        <h3 className="prop-section-title">
          约束
          <span className="prop-count">{assembly.constraints.length}</span>
        </h3>
        {assembly.constraints.length === 0 ? (
          <p className="panel-empty-inline">
            还没有约束。请在顶部约束工具中选择「面贴合」或「同轴」，再在模型上依次选取 A、B 锚点。
          </p>
        ) : (
          <ul className="asm-constraint-list">
            {assembly.constraints.map((constraint) => {
              const aInstance = instances.find(
                (instance) => instance.id === constraint.aInstanceId,
              );
              const bInstance = instances.find(
                (instance) => instance.id === constraint.bInstanceId,
              );
              const aAnchor = aInstance
                ? partMap
                    .get(aInstance.partId)
                    ?.anchors.find((anchor) => anchor.id === constraint.aAnchorId)
                : undefined;
              const bAnchor = bInstance
                ? partMap
                    .get(bInstance.partId)
                    ?.anchors.find((anchor) => anchor.id === constraint.bAnchorId)
                : undefined;
              const kindLabel = constraintKindLabel(constraint.kind);
              return (
                <li key={constraint.id} className="asm-constraint-row">
                  <div className="asm-constraint-main">
                    <div className="asm-constraint-head">
                      <span className="asm-constraint-kind">{kindLabel}</span>
                      <span className="asm-constraint-offset">
                        偏移 {formatNumber(constraint.offset)}
                      </span>
                    </div>
                    <span
                      className="asm-constraint-ref"
                      title={`${constraint.aInstanceId} / ${constraint.aAnchorId}`}
                    >
                      A {displayInstanceName(aInstance)} ·{" "}
                      {aAnchor
                        ? aAnchor.name.trim() === ""
                          ? aAnchor.id
                          : aAnchor.name
                        : "未知锚点"}
                    </span>
                    <span
                      className="asm-constraint-ref"
                      title={`${constraint.bInstanceId} / ${constraint.bAnchorId}`}
                    >
                      B {displayInstanceName(bInstance)} ·{" "}
                      {bAnchor
                        ? bAnchor.name.trim() === ""
                          ? bAnchor.id
                          : bAnchor.name
                        : "未知锚点"}
                    </span>
                  </div>
                  <button
                    type="button"
                    className="icon-button"
                    aria-label={`移除约束 ${kindLabel}`}
                    title="移除约束（当前变换保留）"
                    disabled={busy}
                    onClick={() => void handleRemoveConstraint(constraint.id)}
                  >
                    <CloseIcon aria-hidden="true" />
                  </button>
                </li>
              );
            })}
          </ul>
        )}
        <ErrorLine message={constraintListError} />
      </section>

      {contextMenu !== null && contextMenuInstance !== null ? (
        <SceneContextMenu
          x={contextMenu.x}
          y={contextMenu.y}
          title={displayInstanceName(contextMenuInstance)}
          instance={{
            name: displayInstanceName(contextMenuInstance),
            hidden: hiddenSet.has(contextMenuInstance.id),
          }}
          visibleInstanceCount={visibleInstanceCount}
          hiddenCount={hiddenInstanceCount}
          shortcutOverrides={shortcutOverrides}
          onClose={() => setContextMenu(null)}
          onHideInstance={() => setInstanceHidden(contextMenuInstance.id, true)}
          onShowInstance={() => setInstanceHidden(contextMenuInstance.id, false)}
          onIsolateInstance={() => isolateInstance(contextMenuInstance.id)}
          onFocusInstance={() => focusInstance(contextMenuInstance.id)}
          onShowAllHidden={showAllInstances}
          onViewCommand={(command) => {
            viewportControllerRef.current?.execute(command);
          }}
        />
      ) : null}
    </div>
  );
}

// ------------------------------------------------------------ instance transform

const TRANSLATION_FIELDS: Array<{ key: keyof TransformDraft; axis: string }> = [
  { key: "tx", axis: "X" },
  { key: "ty", axis: "Y" },
  { key: "tz", axis: "Z" },
];
const ROTATION_FIELDS: Array<{ key: keyof TransformDraft; axis: string }> = [
  { key: "rx", axis: "X" },
  { key: "ry", axis: "Y" },
  { key: "rz", axis: "Z" },
];

interface TransformDraft {
  tx: string;
  ty: string;
  tz: string;
  rx: string;
  ry: string;
  rz: string;
}

function draftFromTransform(transform: Transform): TransformDraft {
  const [tx, ty, tz] = transform.translation;
  const euler = quaternionToEulerDegrees(transform.rotation);
  return {
    tx: formatNumber(tx),
    ty: formatNumber(ty),
    tz: formatNumber(tz),
    rx: formatNumber(euler.x),
    ry: formatNumber(euler.y),
    rz: formatNumber(euler.z),
  };
}

interface TransformEditorProps {
  assembly: Assembly;
  instance: AssemblyInstance;
  busy: boolean;
  runAssemblyMutation: RunAssemblyMutation;
}

function TransformEditor({
  assembly,
  instance,
  busy,
  runAssemblyMutation,
}: TransformEditorProps) {
  const [draft, setDraft] = useState<TransformDraft>(() =>
    draftFromTransform(instance.transform),
  );
  const [error, setError] = useState<string | null>(null);

  // Reset the fields whenever Rust returns a different stored transform for
  // this instance (Apply, a solver re-placement, or a fixed-flag change). Any
  // remaining UI-only edits are discarded so the fields never lie about state.
  const [storedTx, storedTy, storedTz] = instance.transform.translation;
  const [storedQx, storedQy, storedQz, storedQw] = instance.transform.rotation;
  useEffect(() => {
    setDraft(draftFromTransform(instance.transform));
    setError(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [storedTx, storedTy, storedTz, storedQx, storedQy, storedQz, storedQw]);

  const driven = isInstanceDriven(assembly, instance);
  const disabled = driven || busy;
  const constraintCount = instanceConstraintCount(assembly, instance.id);
  const hasConstraints = constraintCount > 0;

  const updateField = (key: keyof TransformDraft, value: string) => {
    setDraft((previous) => ({ ...previous, [key]: value }));
    setError(null);
  };

  const resetDraft = () => {
    setDraft(draftFromTransform(instance.transform));
    setError(null);
  };

  const handleApply = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (disabled) {
      return;
    }
    const tx = parseFiniteNumber(draft.tx);
    const ty = parseFiniteNumber(draft.ty);
    const tz = parseFiniteNumber(draft.tz);
    const rx = parseFiniteNumber(draft.rx);
    const ry = parseFiniteNumber(draft.ry);
    const rz = parseFiniteNumber(draft.rz);
    if (
      tx === null ||
      ty === null ||
      tz === null ||
      rx === null ||
      ry === null ||
      rz === null
    ) {
      setError("请输入有效的数值：平移与旋转的六个字段都必须是有限数字。");
      return;
    }
    const translation: [number, number, number] = [tx, ty, tz];
    const rotation = eulerDegreesToQuaternion({ x: rx, y: ry, z: rz });
    setError(null);
    const message = await runAssemblyMutation(() =>
      setInstanceTransform(assembly.id, instance.id, translation, rotation),
    );
    if (message !== null) {
      setError(message);
    }
  };

  return (
    <form className="asm-transform" onSubmit={handleApply} noValidate>
      {driven ? (
        <p className="asm-note asm-note--warn" role="note">
          <InfoIcon aria-hidden="true" />
          <span>{CONSTRAINED_INSTANCE_NOTE}</span>
        </p>
      ) : instance.fixed && hasConstraints ? (
        <p className="asm-note" role="note">
          <InfoIcon aria-hidden="true" />
          <span>固定实例是求解根；应用后，受约束的零件会由求解器重新定位。</span>
        </p>
      ) : null}

      <div className="asm-vector" role="group" aria-label="平移（模型单位）">
        <span className="asm-vector-title" aria-hidden="true">
          平移
        </span>
        <div className="asm-vector-grid">
          {TRANSLATION_FIELDS.map(({ key, axis }) => (
            <label key={key} className="asm-axis">
              <span className="asm-axis-tag" aria-hidden="true">
                {axis}
              </span>
              <input
                className="asm-number"
                type="number"
                step="any"
                inputMode="decimal"
                aria-label={`平移 ${axis}`}
                value={draft[key]}
                disabled={disabled}
                onChange={(event) => updateField(key, event.target.value)}
              />
            </label>
          ))}
        </div>
      </div>

      <div
        className="asm-vector"
        role="group"
        aria-label="旋转（XYZ 欧拉角，单位度）"
      >
        <span className="asm-vector-title" aria-hidden="true">
          旋转（度）
        </span>
        <div className="asm-vector-grid">
          {ROTATION_FIELDS.map(({ key, axis }) => (
            <label key={key} className="asm-axis">
              <span className="asm-axis-tag" aria-hidden="true">
                {axis}
              </span>
              <input
                className="asm-number"
                type="number"
                step="any"
                inputMode="decimal"
                aria-label={`旋转 ${axis}（度）`}
                value={draft[key]}
                disabled={disabled}
                onChange={(event) => updateField(key, event.target.value)}
              />
            </label>
          ))}
        </div>
      </div>

      {driven ? null : (
        <div className="asm-transform-actions">
          <button type="submit" className="primary-button asm-button" disabled={disabled}>
            应用
          </button>
          <button
            type="button"
            className="link-button"
            disabled={disabled}
            onClick={resetDraft}
          >
            还原
          </button>
        </div>
      )}

      <p className="asm-hint">
        旋转以 XYZ 欧拉角（度）显示，后端保存为四元数；应用后以求解器返回的快照为准。
      </p>
      <ErrorLine message={error} />
    </form>
  );
}
