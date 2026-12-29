import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { describeBackendError, pickExportFolder } from "../lib/backend";
import { loadExportDestination, saveExportDestination } from "../lib/exportDestination";
import type {
  ExportFormat,
  ExportResult,
  Part,
  PartGeometryView,
  Project,
  ProjectExportResult,
} from "../lib/types";
import {
  AlertIcon,
  CheckIcon,
  CloseIcon,
  CubeIcon,
  FolderIcon,
  InfoIcon,
  PackageIcon,
} from "./icons";

interface ExportDialogProps {
  project: Project;
  geometries: PartGeometryView[];
  activePart: Part | null;
  activePartGeometry: PartGeometryView | null;
  busy: boolean;
  onCancel: () => void;
  onExportPart: (
    partId: string,
    format: ExportFormat,
    destination?: string | null,
  ) => Promise<ExportResult>;
  onExportProject: (
    formats: ExportFormat[],
    destination?: string | null,
  ) => Promise<ProjectExportResult>;
}

type ExportScope = "project" | "part";

type ExportResultView =
  | { scope: "project"; data: ProjectExportResult }
  | { scope: "part"; data: ExportResult };

interface FormatMeta {
  id: ExportFormat;
  label: string;
  extension: string;
  badge: string;
  description: string;
  projectDescription: string;
}

const FORMAT_META: FormatMeta[] = [
  {
    id: "step",
    label: "STEP",
    extension: ".step",
    badge: "AP214",
    description: "多面体参考实体，可在 SolidWorks / UG 中查看、测量与定位；不是原生参数化特征。",
    projectDescription: "装配体 STEP（已摆好位置）+ 每个零件一份 STEP，适合交付参考。",
  },
  {
    id: "glb",
    label: "GLB",
    extension: ".glb",
    badge: "3D",
    description: "通用 glTF 2.0 三维模型，带材质颜色，适合预览与展示。",
    projectDescription: "已装配的 GLB + 每个零件一份 GLB。",
  },
  {
    id: "stl",
    label: "STL",
    extension: ".stl",
    badge: "打印",
    description: "三角网格格式，适合切片软件和 3D 打印。",
    projectDescription: "每个零件导出一份 STL，适合逐件打印。",
  },
  {
    id: "3mf",
    label: "3MF",
    extension: ".3mf",
    badge: "打印",
    description: "现代打印交换格式，适合切片、测量和逐件生产。",
    projectDescription: "每个零件导出一份 3MF，适合逐件打印。",
  },
  {
    id: "pdf",
    label: "PDF",
    extension: ".pdf",
    badge: "图纸",
    description: "四视图机械参考图：正视图、右视图、俯视图、等轴测线框，带总体尺寸与标题栏。",
    projectDescription: "为每个装配体生成一份四视图 PDF 工程图（含总体尺寸与标题栏）。",
  },
  {
    id: "svg",
    label: "SVG",
    extension: ".svg",
    badge: "矢量",
    description: "可缩放的矢量工程图，可在浏览器、Inkscape 或矢量软件中查看与整理。",
    projectDescription: "为每个装配体生成一份四视图 SVG 矢量工程图。",
  },
  {
    id: "dxf",
    label: "DXF",
    extension: ".dxf",
    badge: "CAD线框",
    description: "四视图线框 DXF，可在 AutoCAD、UG、SolidWorks 等 CAD 中打开并继续整理。",
    projectDescription: "为每个装配体生成一份四视图 DXF 线框工程图。",
  },
];

const TITLE_ID = "export-dialog-title";
const DESC_ID = "export-dialog-desc";
const DRAWING_FORMATS: readonly ExportFormat[] = ["pdf", "svg", "dxf"];

function isDrawingFormat(format: ExportFormat): boolean {
  return DRAWING_FORMATS.includes(format);
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) {
    return "—";
  }
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(bytes < 10 * 1024 * 1024 ? 1 : 0)} MB`;
}

function orderedFormats(formats: ExportFormat[]): ExportFormat[] {
  return FORMAT_META.map((format) => format.id).filter((format) => formats.includes(format));
}

function summarizeProjectResult(result: ProjectExportResult): string {
  const groups = new Map<string, number>();
  for (const file of result.files) {
    if (file.kind === "readme") {
      continue;
    }
    const key =
      file.kind === "drawing"
        ? `${file.format.toUpperCase()} 工程图`
        : `${file.format.toUpperCase()} ${file.kind === "assembly" ? "装配体" : "零件"}`;
    groups.set(key, (groups.get(key) ?? 0) + 1);
  }
  return Array.from(groups.entries())
    .map(([label, count]) => `${label} × ${count}`)
    .join(" · ");
}

/**
 * File → 导出 dialog. One place to choose between a complete handoff package
 * for the project (one ZIP containing placed assembly files and per-part
 * files) and a single-part export. All geometry work stays in the Rust host.
 */
export default function ExportDialog({
  project,
  geometries,
  activePart,
  activePartGeometry,
  busy,
  onCancel,
  onExportPart,
  onExportProject,
}: ExportDialogProps) {
  const [scope, setScope] = useState<ExportScope>("project");
  const [projectFormats, setProjectFormats] = useState<ExportFormat[]>(["step", "glb"]);
  const [partFormat, setPartFormat] = useState<ExportFormat>("step");
  const [destination, setDestination] = useState<string | null>(() =>
    loadExportDestination(project.id),
  );
  const [pickingDestination, setPickingDestination] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<ExportResultView | null>(null);

  const dialogRef = useRef<HTMLDivElement>(null);
  const exportingRef = useRef(false);
  exportingRef.current = exporting;
  const blockedRef = useRef(false);
  blockedRef.current = busy || exporting || pickingDestination;
  const onCancelRef = useRef(onCancel);
  onCancelRef.current = onCancel;

  const partAvailable = activePart !== null && activePartGeometry !== null;
  const projectAvailable = project.parts.length > 0;
  const geometryPartIds = useMemo(
    () => new Set(geometries.map((geometry) => geometry.partId)),
    [geometries],
  );
  const readyPartCount = useMemo(
    () => project.parts.filter((part) => geometryPartIds.has(part.id)).length,
    [geometryPartIds, project.parts],
  );
  const missingPartCount = project.parts.length - readyPartCount;
  const instanceCount = project.assemblies.reduce(
    (total, assembly) => total + assembly.instances.length,
    0,
  );

  // A part-focused dialog is more useful when a part is already open, but the
  // project package remains the recommended default.
  useEffect(() => {
    if (!projectAvailable && partAvailable) {
      setScope("part");
    }
  }, [partAvailable, projectAvailable]);

  // Switching projects uses that project's remembered destination (if any).
  useEffect(() => {
    setDestination(loadExportDestination(project.id));
    setError(null);
    setResult(null);
  }, [project.id]);

  // Focus trap, Esc-to-cancel and focus restoration.
  useEffect(() => {
    const previousFocus =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const focusTimer = window.setTimeout(() => {
      const root = dialogRef.current;
      if (!root) {
        return;
      }
      const first = root.querySelector<HTMLElement>("[data-export-autofocus]");
      (first ?? root).focus();
    }, 0);
    const getFocusable = (): HTMLElement[] => {
      const root = dialogRef.current;
      if (!root) {
        return [];
      }
      return Array.from(
        root.querySelectorAll<HTMLElement>(
          'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [href], [tabindex]:not([tabindex="-1"])',
        ),
      ).filter((element) => element.getClientRects().length > 0);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (!blockedRef.current) {
          onCancelRef.current();
        }
        return;
      }
      if (event.key !== "Tab") {
        return;
      }
      const focusable = getFocusable();
      if (focusable.length === 0) {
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
      window.clearTimeout(focusTimer);
      document.removeEventListener("keydown", handleKeyDown, true);
      if (previousFocus !== null && previousFocus.isConnected) {
        previousFocus.focus();
      }
    };
  }, []);

  const locked = busy || exporting || pickingDestination;
  const selectedFormats: ExportFormat[] =
    scope === "project" ? projectFormats : partAvailable ? [partFormat] : [];
  const canExport =
    !locked &&
    selectedFormats.length > 0 &&
    ((scope === "project" && projectAvailable) || (scope === "part" && partAvailable));

  const clearFeedback = () => {
    setError(null);
    setResult(null);
  };

  const handlePickDestination = async () => {
    if (locked) {
      return;
    }
    setPickingDestination(true);
    clearFeedback();
    try {
      const picked = await pickExportFolder(project.id, destination);
      if (picked !== null) {
        setDestination(picked);
        saveExportDestination(project.id, picked);
      }
    } catch (caught) {
      setError(describeBackendError(caught));
    } finally {
      setPickingDestination(false);
    }
  };

  const resetDestination = () => {
    if (locked) {
      return;
    }
    setDestination(null);
    saveExportDestination(project.id, null);
    clearFeedback();
  };

  const selectScope = (next: ExportScope) => {
    if (locked || next === scope) {
      return;
    }
    if (next === "project" && !projectAvailable) {
      return;
    }
    if (next === "part" && !partAvailable) {
      return;
    }
    setScope(next);
    clearFeedback();
  };

  const toggleProjectFormat = (format: ExportFormat) => {
    if (locked) {
      return;
    }
    clearFeedback();
    setProjectFormats((previous) =>
      previous.includes(format)
        ? previous.filter((entry) => entry !== format)
        : orderedFormats([...previous, format]),
    );
  };

  const selectPartFormat = (format: ExportFormat) => {
    if (locked) {
      return;
    }
    setPartFormat(format);
    clearFeedback();
  };

  const handleExport = async () => {
    if (!canExport || exportingRef.current) {
      return;
    }
    setError(null);
    setResult(null);
    setExporting(true);
    try {
      if (scope === "project") {
        const data = await onExportProject(orderedFormats(projectFormats), destination);
        setResult({ scope: "project", data });
      } else if (activePart !== null) {
        const data = await onExportPart(activePart.id, partFormat, destination);
        setResult({ scope: "part", data });
      }
    } catch (caught) {
      setError(describeBackendError(caught));
    } finally {
      setExporting(false);
    }
  };

  const handleOverlayMouseDown = (event: ReactMouseEvent<HTMLDivElement>) => {
    if (event.target === event.currentTarget && !locked) {
      onCancel();
    }
  };

  const onFormKeyDown = (event: ReactKeyboardEvent<HTMLFormElement>) => {
    if (event.key === "Enter" && event.target instanceof HTMLButtonElement) {
      return;
    }
  };

  const projectDescription = result?.scope === "project" ? summarizeProjectResult(result.data) : "";

  return (
    <div className="dialog-layer export-layer" onMouseDown={handleOverlayMouseDown}>
      <div
        ref={dialogRef}
        className="export-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={TITLE_ID}
        aria-describedby={DESC_ID}
        aria-busy={exporting || undefined}
        tabIndex={-1}
      >
        <header className="export-header">
          <div className="export-heading">
            <PackageIcon className="export-heading-icon" aria-hidden="true" />
            <h2 id={TITLE_ID} className="export-title">
              导出
            </h2>
            <span className="export-heading-project" title={project.name}>
              {project.name}
            </span>
          </div>
          <button
            type="button"
            className="icon-button export-close"
            aria-label="关闭导出对话框"
            title={exporting ? "正在导出，请稍候…" : "关闭（Esc）"}
            disabled={exporting}
            onClick={onCancel}
          >
            <CloseIcon aria-hidden="true" />
          </button>
        </header>

        <form
          className="export-form"
          aria-label="导出设置"
          onSubmit={(event) => {
            event.preventDefault();
            void handleExport();
          }}
          onKeyDown={onFormKeyDown}
        >
          <div className="export-body">
            <p id={DESC_ID} className="export-lead">
              选择要导出的内容和格式。交付给同事时推荐使用「整个项目」，会生成一个可直接发送的 ZIP。
            </p>
            <div className="export-cad-note" role="note">
              <InfoIcon aria-hidden="true" />
              <div>
                <strong>可编辑性说明</strong>
                <span>
                  STEP / GLB / STL / 3MF 是交付与参考几何，不是原生的 SolidWorks / UG
                  参数化特征模型：导入后的 STEP 是多面体实体，可查看、测量和定位配合，不能像原生草图、拉伸或圆角那样直接改特征。需要继续改结构或配方时，请使用当前 3D2Everything 工程；需要原生 CAD 特征时只能在 SolidWorks / UG 中重新建模。
                  PDF / SVG / DXF 是四视图参考工程图（总体尺寸与标题栏），不含完整尺寸公差、形位公差、粗糙度或 BOM，正式生产用图还需在 CAD 中补充和审核。
                </span>
              </div>
            </div>

            <section className="export-section" aria-labelledby="export-scope-title">
              <div className="export-section-head">
                <h3 id="export-scope-title" className="export-section-title">
                  导出内容
                </h3>
                <span className="export-section-kicker">范围</span>
              </div>
              <div className="export-scope-grid" role="radiogroup" aria-label="导出内容">
                <button
                  type="button"
                  role="radio"
                  aria-checked={scope === "project"}
                  className={`export-scope-card${scope === "project" ? " is-selected" : ""}`}
                  disabled={locked || !projectAvailable}
                  data-export-autofocus={
                    projectAvailable && scope === "project" ? "true" : undefined
                  }
                  onClick={() => selectScope("project")}
                >
                  <span className="export-radio" aria-hidden="true">
                    {scope === "project" ? <span className="export-radio-dot" /> : null}
                  </span>
                  <span className="export-scope-copy">
                    <span className="export-scope-title-row">
                      <PackageIcon aria-hidden="true" />
                      <strong>整个项目</strong>
                      <span className="export-recommended">推荐交付</span>
                    </span>
                    <span className="export-scope-desc">
                      生成一个 ZIP：包含已摆好位置的装配体、全部零件的所选三维格式；勾选工程图时另附四视图图纸。
                    </span>
                    <span className="export-stat-row">
                      <span>{project.parts.length} 个零件</span>
                      <span>{project.assemblies.length} 个装配体</span>
                      <span>{instanceCount} 个实例</span>
                      <span className={missingPartCount > 0 ? "is-warn" : "is-ready"}>
                        几何 {readyPartCount}/{project.parts.length}
                      </span>
                    </span>
                  </span>
                </button>

                <button
                  type="button"
                  role="radio"
                  aria-checked={scope === "part"}
                  className={`export-scope-card${scope === "part" ? " is-selected" : ""}`}
                  disabled={locked || !partAvailable}
                  data-export-autofocus={partAvailable && scope === "part" ? "true" : undefined}
                  onClick={() => selectScope("part")}
                >
                  <span className="export-radio" aria-hidden="true">
                    {scope === "part" ? <span className="export-radio-dot" /> : null}
                  </span>
                  <span className="export-scope-copy">
                    <span className="export-scope-title-row">
                      <CubeIcon aria-hidden="true" />
                      <strong>{activePart ? activePart.name : "当前零件"}</strong>
                    </span>
                    <span className="export-scope-desc">
                      {activePart === null
                        ? "先在左侧打开一个零件，再回到这里单独导出。"
                        : activePartGeometry === null
                          ? "该零件尚未生成几何，请先在建模页运行 Sculta。"
                          : "只导出当前零件，文件写入所选导出位置（默认 exports/）；可选择三维格式，或导出该零件的四视图工程图。"}
                    </span>
                    {activePart !== null ? (
                      <span className="export-stat-row">
                        <span>{activePartGeometry === null ? "未生成几何" : "单件导出"}</span>
                      </span>
                    ) : null}
                  </span>
                </button>
              </div>
              {scope === "project" && missingPartCount > 0 ? (
                <p className="export-inline-warning">
                  <AlertIcon aria-hidden="true" />
                  <span>
                    有 {missingPartCount} 个零件还没有生成几何。STEP / GLB 装配文件与 PDF / SVG / DXF
                    工程图都需要所有相关零件就绪，请先在建模页运行 Sculta。
                  </span>
                </p>
              ) : null}
            </section>

            <section className="export-section" aria-labelledby="export-format-title">
              <div className="export-section-head">
                <h3 id="export-format-title" className="export-section-title">
                  导出格式
                </h3>
                <span className="export-section-kicker">
                  {scope === "project" ? "可多选" : "单选"}
                </span>
              </div>
              <div
                className="export-format-grid"
                role={scope === "project" ? "group" : "radiogroup"}
                aria-label="导出格式"
              >
                {FORMAT_META.map((format) => {
                  const unavailable =
                    scope === "project" &&
                    isDrawingFormat(format.id) &&
                    project.assemblies.length === 0;
                  const selected =
                    !unavailable &&
                    (scope === "project"
                      ? projectFormats.includes(format.id)
                      : partFormat === format.id);
                  return (
                    <button
                      key={format.id}
                      type="button"
                      role={scope === "project" ? "checkbox" : "radio"}
                      aria-checked={selected}
                      className={`export-format-card${selected ? " is-selected" : ""}`}
                      disabled={locked || unavailable}
                      title={
                        unavailable
                          ? "当前项目没有装配体，四视图工程图需先创建装配体；也可打开零件后单独导出零件工程图。"
                          : undefined
                      }
                      onClick={() =>
                        scope === "project"
                          ? toggleProjectFormat(format.id)
                          : selectPartFormat(format.id)
                      }
                    >
                      <span className="export-format-check" aria-hidden="true">
                        {selected ? <CheckIcon /> : null}
                      </span>
                      <span className="export-format-copy">
                        <span className="export-format-title-row">
                          <strong>{format.label}</strong>
                          <code>{format.extension}</code>
                          <span className="export-format-badge">{format.badge}</span>
                        </span>
                        <span className="export-format-desc">
                          {scope === "project" ? format.projectDescription : format.description}
                        </span>
                      </span>
                    </button>
                  );
                })}
              </div>
              {scope === "project" ? (
                <p className="export-format-hint">
                  {project.assemblies.length === 0
                    ? "当前项目没有装配体：STEP / GLB 只导出逐零件文件；PDF / SVG / DXF 四视图工程图需先创建装配体。"
                    : "STEP / GLB 和 PDF / SVG / DXF 图纸按装配体生成；STL / 3MF 始终逐零件导出。"}
                </p>
              ) : (
                <p className="export-format-hint">
                  导出使用已保存的 model.sculta，不会使用编辑器中尚未运行的文本。
                </p>
              )}
            </section>

            <section
              className="export-section export-destination-section"
              aria-labelledby="export-destination-title"
            >
              <div className="export-section-head">
                <h3 id="export-destination-title" className="export-section-title">
                  导出位置
                </h3>
                <span className="export-section-kicker">
                  {destination === null ? "默认" : "自定义"}
                </span>
              </div>
              <div className="export-destination-row">
                <FolderIcon aria-hidden="true" />
                <code
                  className="export-destination-path"
                  title={destination ?? "当前项目的 exports/"}
                >
                  {destination ?? "当前项目的 exports/（默认）"}
                </code>
                <button
                  type="button"
                  className="secondary-button export-destination-pick"
                  disabled={locked}
                  onClick={() => {
                    void handlePickDestination();
                  }}
                >
                  {pickingDestination ? (
                    <span className="mini-spinner" aria-hidden="true" />
                  ) : null}
                  {pickingDestination ? "选择中…" : "选择文件夹…"}
                </button>
                {destination !== null ? (
                  <button
                    type="button"
                    className="export-destination-reset"
                    disabled={locked}
                    onClick={resetDestination}
                  >
                    恢复默认
                  </button>
                ) : null}
              </div>
              <p className="export-destination-hint">
                文件直接写入所选文件夹；目录不存在时会自动创建，不会修改模型或脚本。
                {destination !== null ? " 该位置会按项目记住，下次导出继续使用。" : ""}
              </p>
            </section>

            {error !== null ? (
              <div className="export-feedback export-feedback--error" role="alert">
                <AlertIcon aria-hidden="true" />
                <span>{error}</span>
              </div>
            ) : null}

            {result !== null ? (
              <div className="export-feedback export-feedback--success" role="status">
                <CheckIcon aria-hidden="true" />
                <div className="export-result-copy">
                  <strong>
                    {result.scope === "project" ? "交付包已导出" : "零件已导出"} ·{" "}
                    {formatBytes(result.data.bytes)}
                  </strong>
                  <code title={result.data.path}>{result.data.path}</code>
                  <span>
                    {result.scope === "project"
                      ? `${projectDescription} · 已写入 ${destination ?? "当前项目的 exports/"}`
                      : `${result.data.format.toUpperCase()} · 已写入 ${destination ?? "当前项目的 exports/"}`}
                  </span>
                </div>
              </div>
            ) : null}

          </div>

          <footer className="export-footer">
            <span className="export-footer-hint" aria-live="polite">
              {exporting
                ? scope === "project"
                  ? "正在生成所选格式并打包为 ZIP，大型 STEP 可能需要等待一会儿…"
                  : `正在导出 ${partFormat.toUpperCase()}…`
                : scope === "project" && projectFormats.length === 0
                  ? "至少选择一种导出格式"
                  : scope === "project"
                    ? `将生成 ${projectFormats.length} 种格式的交付包`
                    : canExport
                      ? `将导出 ${partFormat.toUpperCase()} 单件`
                      : "请选择可导出的内容"}
            </span>
            <div className="export-footer-actions">
              <button
                type="button"
                className="secondary-button"
                disabled={exporting}
                onClick={onCancel}
              >
                取消
              </button>
              <button
                type="submit"
                className="primary-button export-submit"
                disabled={!canExport}
                aria-busy={exporting || undefined}
              >
                {exporting ? (
                  <>
                    <span className="mini-spinner" aria-hidden="true" />
                    <span>正在导出…</span>
                  </>
                ) : scope === "project" ? (
                  <>
                    <PackageIcon aria-hidden="true" />
                    <span>导出交付包（ZIP）</span>
                  </>
                ) : (
                  <>
                    <CubeIcon aria-hidden="true" />
                    <span>导出 {partFormat.toUpperCase()}</span>
                  </>
                )}
              </button>
            </div>
          </footer>
        </form>
      </div>
    </div>
  );
}
