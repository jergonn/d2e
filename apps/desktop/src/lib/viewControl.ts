// Imperative view commands shared by the ribbon, context menus and global
// shortcuts. Keeping these outside React state lets a click re-frame the live
// Three.js camera without rebuilding or re-rendering the scene graph.

export type ViewPreset =
  | "isometric"
  | "front"
  | "back"
  | "left"
  | "right"
  | "top"
  | "bottom";

export type ViewCommand =
  | { type: "fitAll" }
  | { type: "focusSelected" }
  | { type: "focusInstance"; instanceId: string }
  | { type: "preset"; preset: ViewPreset };

export interface ViewportController {
  execute: (command: ViewCommand) => void;
}

/** Mutable ref object owned by App and populated by the live viewport. */
export interface ViewportControllerRef {
  current: ViewportController | null;
}

export const VIEW_PRESET_LABELS: Record<ViewPreset, string> = {
  isometric: "等轴测",
  front: "前视",
  right: "右视",
  back: "后视",
  left: "左视",
  top: "俯视",
  bottom: "仰视",
};

export const VIEW_PRESET_ORDER: readonly ViewPreset[] = [
  "isometric",
  "front",
  "right",
  "back",
  "left",
  "top",
  "bottom",
];
