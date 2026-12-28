import { useCallback, useEffect, useRef, useState } from "react";
import { describeBackendError } from "../lib/backend";
import type {
  ExportFormat,
  ExportResult,
  Part,
  PartGeometryView,
} from "../lib/types";
import type { ScultaHandlers, SelectedItemInfo } from "../lib/workbench";
import { AlertIcon, CheckIcon, CubeIcon } from "./icons";

/**
 * Sculta modeling panel (DetailDock `建模` tab).
 *
 * The panel keeps one draft per part for the lifetime of the mounted app
 * (it stays mounted while hidden so switching dock tabs keeps unsaved text).
 * A draft is only ever overwritten from disk when it is not dirty; a failed
 * run or export never discards the textarea contents. Nothing here invents
 * geometry or stats — they always come from the Rust snapshot.
 */

/** Mirrors the host's 64 KiB recipe bound (UTF-8 bytes). */
const SCULTA_SCRIPT_MAX_BYTES = 64 * 1024;

/**
 * Built-in known-valid example: the Sculta v0.5.0 chassis fixture
 * (`fixtures/sculta/chassis.sculta`) — a 96 × 58 × 4 mm mounting plate with
 * R8 corners and two Ø6.4 mm through holes.
 */
export const SCULTA_EXAMPLE_SCRIPT = [
  "# chassis.sculta — hard-surface mounting plate for a small controller enclosure.",
  "# Sculta-Pipe (Z-up). Model units are millimetres; glTF export converts to metres.",
  'units("mm")',
  "",
  "# 96 x 58 mm plate with R8 corners and 4 mm thickness.",
  "outline = rect2d(96, 58, r=8, segs=10)",
  "",
  "# Two Ø6.4 mm mounting holes, centres 68 mm apart on the X axis.",
  "# Hole extremes (±37.2 mm) stay on the flat part of the long edges (which run",
  "# to ±40 mm), leaving 10.8 mm to the outer edges and 25.8 mm to the side edges.",
  "chassis = outline",
  "  | cut2d(circle2d(3.2, at=(-34, 0), segs=24))",
  "  | cut2d(circle2d(3.2, at=(34, 0), segs=24))",
  "  | extrude2d(0, 4)",
  "",
].join("\n");

const textEncoder = new TextEncoder();

function utf8ByteLength(text: string): number {
  return textEncoder.encode(text).length;
}

function formatCount(value: number): string {
  return Number.isFinite(value) ? Math.max(0, Math.round(value)).toLocaleString("en-US") : "—";
}

function formatMeasure(value: number): string {
  if (!Number.isFinite(value)) {
    return "—";
  }
  return Number(value.toFixed(2)).toLocaleString("en-US", { maximumFractionDigits: 2 });
}

function formatSize(size: [number, number, number] | null): string {
  if (!size) {
    return "—";
  }
  return `${size.map(formatMeasure).join(" × ")} mm`;
}

function formatVolume(volume: number | null): string {
  return volume === null ? "—" : `${formatMeasure(volume)} mm³`;
}

function formatBytes(bytes: number): string {
  return Number.isFinite(bytes) ? `${Math.round(bytes).toLocaleString("en-US")} 字节` : "字节数未知";
}

function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message.trim() !== "") {
    return error.message;
  }
  return describeBackendError(error);
}

interface ScriptDraft {
  text: string;
  /** True after a local edit or 「载入示例」 until a run saves that exact text. */
  dirty: boolean;
  /** True once the persisted script (or "" for a new part) has been loaded. */
  loaded: boolean;
}

interface ModelingPanelProps {
  projectId: string | null;
  selected: SelectedItemInfo | null;
  part: Part | null;
  geometry: PartGeometryView | null;
  handlers: ScultaHandlers;
  /** True while the dock shows another tab; the panel stays mounted to keep drafts. */
  hidden: boolean;
}

export default function ModelingPanel({
  projectId,
  selected,
  part,
  geometry,
  handlers,
  hidden,
}: ModelingPanelProps) {
  const { loadScript, generate, exportGeometry } = handlers;
  const partId = selected?.kind === "part" && part !== null ? selected.id : null;

  // ------------------------------------------------------------- script drafts
  const [drafts, setDrafts] = useState<Record<string, ScriptDraft>>({});
  const draftsRef = useRef<Record<string, ScriptDraft>>({});
  const applyDrafts = useCallback(
    (updater: (previous: Record<string, ScriptDraft>) => Record<string, ScriptDraft>) => {
      const next = updater(draftsRef.current);
      draftsRef.current = next;
      setDrafts(next);
    },
    [],
  );

  const [loadStatus, setLoadStatus] = useState<Record<string, "loading">>({});
  const [loadErrors, setLoadErrors] = useState<Record<string, string>>({});
  const [loadToken, setLoadToken] = useState(0);
  const loadSeqRef = useRef(0);

  // ------------------------------------------------------------- run / export
  const [runningPartId, setRunningPartId] = useState<string | null>(null);
  const runningPartIdRef = useRef<string | null>(null);
  const [exporting, setExporting] = useState<ExportFormat | null>(null);
  const exportingRef = useRef<ExportFormat | null>(null);
  const [runError, setRunError] = useState<string | null>(null);
  const [runNotice, setRunNotice] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exportResult, setExportResult] = useState<ExportResult | null>(null);
  const currentPartIdRef = useRef<string | null>(partId);
  currentPartIdRef.current = partId;

  const clearLoadState = useCallback((targetId: string) => {
    setLoadStatus((previous) => {
      if (!(targetId in previous)) {
        return previous;
      }
      const next = { ...previous };
      delete next[targetId];
      return next;
    });
    setLoadErrors((previous) => {
      if (!(targetId in previous)) {
        return previous;
      }
      const next = { ...previous };
      delete next[targetId];
      return next;
    });
  }, []);

  // Load the persisted script whenever the active part changes. Snapshot
  // refreshes do not re-run this effect, so a draft survives geometry runs,
  // assembly changes and file-tree refreshes.
  useEffect(() => {
    if (partId === null) {
      return;
    }
    const existing = draftsRef.current[partId];
    if (existing?.dirty) {
      // Never overwrite an unsaved draft with disk contents.
      return;
    }
    const seq = loadSeqRef.current + 1;
    loadSeqRef.current = seq;
    let cancelled = false;
    if (existing?.loaded !== true) {
      setLoadStatus((previous) => ({ ...previous, [partId]: "loading" }));
    }
    setLoadErrors((previous) => {
      if (!(partId in previous)) {
        return previous;
      }
      const next = { ...previous };
      delete next[partId];
      return next;
    });
    void (async () => {
      try {
        const text = await loadScript(partId);
        if (cancelled || loadSeqRef.current !== seq) {
          return;
        }
        const normalized = typeof text === "string" ? text : "";
        applyDrafts((previous) => {
          const current = previous[partId];
          if (current?.dirty) {
            return previous;
          }
          if (current?.loaded && current.text === normalized) {
            return previous;
          }
          return { ...previous, [partId]: { text: normalized, dirty: false, loaded: true } };
        });
        clearLoadState(partId);
      } catch (error) {
        if (cancelled || loadSeqRef.current !== seq) {
          return;
        }
        setLoadStatus((previous) => {
          if (!(partId in previous)) {
            return previous;
          }
          const next = { ...previous };
          delete next[partId];
          return next;
        });
        setLoadErrors((previous) => ({ ...previous, [partId]: errorMessage(error) }));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [partId, loadToken, loadScript, applyDrafts, clearLoadState]);

  // Inline run/export feedback belongs to the part it was produced for.
  useEffect(() => {
    setRunError(null);
    setRunNotice(null);
    setExportError(null);
    setExportResult(null);
  }, [partId]);

  // --------------------------------------------------------------- interactions

  const handleScriptChange = (value: string) => {
    if (partId === null) {
      return;
    }
    // A background reload must not clobber what the user just typed.
    loadSeqRef.current += 1;
    applyDrafts((previous) => {
      const current = previous[partId] ?? { text: "", dirty: false, loaded: true };
      return { ...previous, [partId]: { ...current, text: value, dirty: true, loaded: true } };
    });
    clearLoadState(partId);
    setRunError(null);
    setRunNotice(null);
    setExportError(null);
  };

  const handleLoadExample = () => {
    if (partId === null) {
      return;
    }
    loadSeqRef.current += 1;
    applyDrafts((previous) => ({
      ...previous,
      [partId]: { text: SCULTA_EXAMPLE_SCRIPT, dirty: true, loaded: true },
    }));
    clearLoadState(partId);
    setRunError(null);
    setRunNotice(null);
    setExportError(null);
    setExportResult(null);
  };

  const handleRun = async () => {
    if (
      partId === null ||
      runningPartIdRef.current !== null ||
      exportingRef.current !== null
    ) {
      return;
    }
    const draft = draftsRef.current[partId];
    if (!draft || !draft.loaded) {
      setRunError("脚本尚未读取完成，请稍候再试。");
      return;
    }
    const scriptText = draft.text;
    if (scriptText.trim() === "") {
      setRunError("脚本为空，请先输入 Sculta 脚本，或点击「载入示例」。");
      return;
    }
    const scriptBytes = utf8ByteLength(scriptText);
    if (scriptBytes > SCULTA_SCRIPT_MAX_BYTES) {
      setRunError(
        `脚本为 ${formatCount(scriptBytes)} 字节，超过 64 KiB（65,536 字节）上限，请精简后再运行。`,
      );
      return;
    }
    const targetPartId = partId;
    runningPartIdRef.current = targetPartId;
    setRunningPartId(targetPartId);
    setRunError(null);
    setRunNotice(null);
    setExportError(null);
    setExportResult(null);
    try {
      // App replaces its snapshot with the fresh one returned by Rust; the
      // viewport then reloads the GLB. No geometry is faked optimistically.
      await generate(targetPartId, scriptText);
      // The backend saved this exact recipe before evaluating it. If the user
      // typed more while the run was in flight, keep the newer draft dirty.
      applyDrafts((previous) => {
        const current = previous[targetPartId];
        if (!current || current.text !== scriptText) {
          return previous;
        }
        return { ...previous, [targetPartId]: { ...current, dirty: false, loaded: true } };
      });
      if (currentPartIdRef.current === targetPartId) {
        setRunNotice(`已生成真实几何并保存脚本（${formatCount(scriptBytes)} 字节）。`);
      }
    } catch (error) {
      if (currentPartIdRef.current === targetPartId) {
        setRunError(errorMessage(error));
      }
    } finally {
      if (runningPartIdRef.current === targetPartId) {
        runningPartIdRef.current = null;
        setRunningPartId(null);
      }
    }
  };

  const handleExport = async (format: ExportFormat) => {
    if (
      partId === null ||
      geometry === null ||
      runningPartIdRef.current !== null ||
      exportingRef.current !== null
    ) {
      return;
    }
    const targetPartId = partId;
    exportingRef.current = format;
    setExporting(format);
    setExportError(null);
    setExportResult(null);
    try {
      const result = await exportGeometry(targetPartId, format);
      if (currentPartIdRef.current === targetPartId) {
        setExportResult(result);
      }
    } catch (error) {
      if (currentPartIdRef.current === targetPartId) {
        setExportError(errorMessage(error));
      }
    } finally {
      if (exportingRef.current === format) {
        exportingRef.current = null;
      }
      setExporting((current) => (current === format ? null : current));
    }
  };

  // ------------------------------------------------------------------- derived

  const draft = partId !== null ? drafts[partId] : undefined;
  const loading = partId !== null && loadStatus[partId] === "loading";
  const loadError = partId !== null ? (loadErrors[partId] ?? null) : null;
  const scriptText = draft?.text ?? "";
  const scriptBytes = utf8ByteLength(scriptText);
  const overLimit = scriptBytes > SCULTA_SCRIPT_MAX_BYTES;
  const dirty = draft?.dirty === true;
  const draftLoaded = draft?.loaded === true;
  const runningHere = runningPartId !== null && runningPartId === partId;
  const runningElsewhere = runningPartId !== null && runningPartId !== partId;
  const canRun = partId !== null && draftLoaded && runningPartId === null && exporting === null;
  const canExport = partId !== null && geometry !== null && runningPartId === null && exporting === null;
  const partName = part?.name ?? selected?.name ?? partId ?? "";

  return (
    <div
      className="tool-panel sculta-panel"
      id="tool-panel-model"
      role="tabpanel"
      aria-labelledby="tool-tab-model"
      hidden={hidden}
      data-project={projectId ?? ""}
    >
      {partId === null ? (
        <div className="panel-empty">
          <span className="panel-empty-icon" aria-hidden="true">
            <CubeIcon />
          </span>
          <strong>{selected?.kind === "part" ? "零件不可用" : "未选择零件"}</strong>
          <p>
            {selected?.kind === "part"
              ? "该零件已不在当前项目快照中，请关闭标签页后重新打开。"
              : "打开一个零件后运行 Sculta 脚本。"}
          </p>
        </div>
      ) : (
        <>
          <div className="sculta-head">
            <div className="sculta-head-text">
              <strong className="sculta-part-name" title={partName}>
                {partName}
              </strong>
              <span className="sculta-sub">Sculta 脚本建模</span>
            </div>
            <span className={`sculta-badge${geometry ? " is-ready" : ""}`}>
              {geometry ? "已生成几何" : "未生成几何"}
            </span>
          </div>

          {geometry === null ? (
            <div className="sculta-status sculta-status--empty" role="status">
              <strong>尚未生成几何</strong>
              <span>
                该零件还没有真实几何。编辑或载入示例脚本后点击「运行 Sculta」生成。
              </span>
            </div>
          ) : (
            <div className="sculta-status sculta-status--ready" role="status">
              <CheckIcon aria-hidden="true" />
              <div>
                <strong>真实几何已就绪</strong>
                <code className="sculta-script-path" title={geometry.scriptPath}>
                  {geometry.scriptPath}
                </code>
              </div>
            </div>
          )}

          {dirty && geometry !== null ? (
            <p className="sculta-hint sculta-hint--warn">
              脚本已修改但尚未重新运行；下方统计与视口显示的是上次成功生成的几何。
            </p>
          ) : null}

          <section className="sculta-section" aria-label="Sculta 脚本">
            <div className="sculta-section-head">
              <h3 className="prop-section-title">
                脚本 <code className="sculta-ext">model.sculta</code>
              </h3>
              <span className={`sculta-byte-count${overLimit ? " is-over" : ""}`}>
                {formatCount(scriptBytes)} / 65,536 字节
                {dirty ? " · 未保存运行" : draftLoaded ? " · 已保存" : ""}
              </span>
            </div>

            {loadError !== null ? (
              <div className="sculta-error" role="alert">
                <AlertIcon aria-hidden="true" />
                <span className="sculta-error-text">无法读取已保存的脚本：{loadError}</span>
                <button
                  type="button"
                  className="link-button sculta-retry"
                  onClick={() => setLoadToken((token) => token + 1)}
                >
                  重试
                </button>
              </div>
            ) : null}

            {loading && !draftLoaded ? (
              <div className="sculta-loading" role="status">
                <span className="spinner" aria-hidden="true" />
                <span>正在读取 model.sculta…</span>
              </div>
            ) : (
              <textarea
                className="sculta-editor"
                aria-label={`${partName} 的 Sculta 脚本`}
                value={scriptText}
                onChange={(event) => handleScriptChange(event.target.value)}
                spellCheck={false}
                autoCapitalize="off"
                autoCorrect="off"
                wrap="off"
                placeholder={
                  loadError !== null
                    ? "无法读取已保存的脚本，可直接输入新脚本或点击「重试」。"
                    : "输入 Sculta 脚本，或点击「载入示例」使用 96×58×4 mm 安装板示例。"
                }
              />
            )}

            {overLimit ? (
              <p className="sculta-hint sculta-hint--warn">
                脚本超过 64 KiB 上限，请精简后再运行。
              </p>
            ) : null}

            <div className="sculta-actions">
              <button
                type="button"
                className="primary-button sculta-run"
                onClick={() => void handleRun()}
                disabled={!canRun}
              >
                {runningHere ? (
                  <>
                    <span className="mini-spinner" aria-hidden="true" />
                    <span>运行中…</span>
                  </>
                ) : (
                  <>
                    <CubeIcon aria-hidden="true" />
                    <span>运行 Sculta</span>
                  </>
                )}
              </button>
              <button
                type="button"
                className="secondary-button sculta-example"
                onClick={handleLoadExample}
                disabled={runningPartId !== null || exporting !== null}
                title="载入内置的底盘安装板示例（96 × 58 × 4 mm，R8 圆角，两个 Ø6.4 mm 通孔）"
              >
                载入示例
              </button>
            </div>

            {runningHere ? (
              <div className="sculta-busy" role="status">
                <span className="mini-spinner" aria-hidden="true" />
                <span>Sculta 正在求值并生成真实几何（最长约 30 秒），请稍候…</span>
              </div>
            ) : null}
            {runningElsewhere ? (
              <p className="sculta-hint">另一个零件的 Sculta 正在运行，完成后可继续操作。</p>
            ) : null}
            {runError !== null ? (
              <div className="sculta-error" role="alert">
                <AlertIcon aria-hidden="true" />
                <span className="sculta-error-text">{runError}</span>
              </div>
            ) : null}
            {runNotice !== null ? (
              <div className="sculta-success" role="status">
                <CheckIcon aria-hidden="true" />
                <span>{runNotice}</span>
              </div>
            ) : null}
          </section>

          <section className="sculta-section" aria-label="几何状态">
            <h3 className="prop-section-title">几何状态</h3>
            {geometry === null ? (
              <p className="panel-empty-inline">
                尚未生成几何。点击「运行 Sculta」后会先保存 model.sculta，再生成真实 GLB。
              </p>
            ) : (
              <>
                <dl className="prop-table sculta-stats">
                  <div className="prop-row">
                    <dt className="prop-key">水密</dt>
                    <dd className="prop-value">
                      {geometry.watertight ? "是（水密）" : "否（非水密）"}
                    </dd>
                  </div>
                  <div className="prop-row">
                    <dt className="prop-key">三角面</dt>
                    <dd className="prop-value">{formatCount(geometry.triangles)}</dd>
                  </div>
                  <div className="prop-row">
                    <dt className="prop-key">顶点</dt>
                    <dd className="prop-value">{formatCount(geometry.vertices)}</dd>
                  </div>
                  <div className="prop-row">
                    <dt className="prop-key">面</dt>
                    <dd className="prop-value">{formatCount(geometry.faces)}</dd>
                  </div>
                  <div className="prop-row">
                    <dt className="prop-key">尺寸</dt>
                    <dd className="prop-value">{formatSize(geometry.size)}</dd>
                  </div>
                  <div className="prop-row">
                    <dt className="prop-key">体积</dt>
                    <dd className="prop-value">{formatVolume(geometry.volume)}</dd>
                  </div>
                  <div className="prop-row">
                    <dt className="prop-key">Sculta</dt>
                    <dd className="prop-value">v{geometry.scultaVersion || "—"}</dd>
                  </div>
                </dl>
                <div className="sculta-paths">
                  <div className="sculta-path-row">
                    <span>脚本</span>
                    <code title={geometry.scriptPath}>{geometry.scriptPath}</code>
                  </div>
                  <div className="sculta-path-row">
                    <span>GLB</span>
                    <code title={geometry.glb}>{geometry.glb}</code>
                  </div>
                  {geometry.preview !== null ? (
                    <div className="sculta-path-row">
                      <span>预览</span>
                      <code title={geometry.preview}>{geometry.preview}</code>
                    </div>
                  ) : null}
                </div>
                {geometry.warnings.length > 0 ? (
                  <ul className="sculta-warnings" aria-label="Sculta 警告">
                    {geometry.warnings.map((warning, index) => (
                      <li key={index} className="sculta-warning">
                        {warning}
                      </li>
                    ))}
                  </ul>
                ) : null}
              </>
            )}
          </section>

          <section className="sculta-section" aria-label="导出几何">
            <h3 className="prop-section-title">导出</h3>
            <div className="sculta-actions">
              <button
                type="button"
                className="secondary-button sculta-export"
                onClick={() => void handleExport("stl")}
                disabled={!canExport}
              >
                {exporting === "stl" ? (
                  <>
                    <span className="mini-spinner" aria-hidden="true" />
                    <span>导出中…</span>
                  </>
                ) : (
                  "导出 STL"
                )}
              </button>
              <button
                type="button"
                className="secondary-button sculta-export"
                onClick={() => void handleExport("3mf")}
                disabled={!canExport}
              >
                {exporting === "3mf" ? (
                  <>
                    <span className="mini-spinner" aria-hidden="true" />
                    <span>导出中…</span>
                  </>
                ) : (
                  "导出 3MF"
                )}
              </button>
            </div>
            <p className="sculta-hint">
              导出使用已保存的 model.sculta（不是编辑器中尚未运行的文本），文件写入项目 exports/ 目录。
            </p>
            {exportError !== null ? (
              <div className="sculta-error" role="alert">
                <AlertIcon aria-hidden="true" />
                <span className="sculta-error-text">导出失败：{exportError}</span>
              </div>
            ) : null}
            {exportResult !== null ? (
              <div className="sculta-success sculta-export-result" role="status">
                <CheckIcon aria-hidden="true" />
                <div>
                  <strong>
                    已导出 {exportResult.format.toUpperCase()} · {formatBytes(exportResult.bytes)}
                  </strong>
                  <code
                    className="sculta-export-path"
                    title={`${exportResult.relativePath}\n${exportResult.path}`}
                  >
                    {exportResult.path}
                  </code>
                  <span className="sculta-export-rel">
                    项目相对路径：{exportResult.relativePath}
                  </span>
                </div>
              </div>
            ) : null}
          </section>

        </>
      )}
    </div>
  );
}
