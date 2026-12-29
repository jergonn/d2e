// Keyboard shortcut registry, canonical accelerator parsing, and per-user
// overrides. Overrides store only actions the user changed; defaults remain
// the single source of truth for menus, the settings page and key dispatch.

export type ShortcutActionId =
  | "undo"
  | "redo"
  | "save"
  | "newProject"
  | "openProject"
  | "newPart"
  | "newAssembly"
  | "closeTab"
  | "toolProperties"
  | "toolModel"
  | "toolAssembly"
  | "toolPlugins"
  | "hideSelected"
  | "showHidden"
  | "viewFit"
  | "viewFocusSelected"
  | "viewIsometric"
  | "settings";

export type ShortcutOverrides = Partial<Record<ShortcutActionId, string>>;

export interface ShortcutAction {
  id: ShortcutActionId;
  label: string;
  description: string;
  /** Canonical accelerator using the `Ctrl+Shift+Key` format. */
  defaultBinding: string;
}

export const SHORTCUT_ACTIONS: readonly ShortcutAction[] = [
  { id: "undo", label: "撤销", description: "撤销上一步工作区修改", defaultBinding: "Ctrl+Z" },
  { id: "redo", label: "重做", description: "重做上一次撤销的操作", defaultBinding: "Ctrl+Y" },
  { id: "save", label: "保存 / 刷新工作区", description: "从磁盘重新扫描项目与文件", defaultBinding: "Ctrl+S" },
  { id: "newProject", label: "新建项目", description: "打开新建项目对话框", defaultBinding: "Ctrl+N" },
  { id: "openProject", label: "切换项目", description: "聚焦项目选择器", defaultBinding: "Ctrl+O" },
  { id: "newPart", label: "新建零件", description: "在当前项目中新建零件", defaultBinding: "Ctrl+P" },
  { id: "newAssembly", label: "新建装配体", description: "在当前项目中新建装配体", defaultBinding: "Ctrl+Shift+A" },
  { id: "closeTab", label: "关闭当前对象", description: "关闭当前激活的标签页", defaultBinding: "Ctrl+W" },
  { id: "toolProperties", label: "属性面板", description: "切换到右侧属性面板", defaultBinding: "Ctrl+1" },
  { id: "toolModel", label: "建模面板", description: "切换到右侧建模面板", defaultBinding: "Ctrl+2" },
  { id: "toolAssembly", label: "装配面板", description: "切换到右侧装配面板", defaultBinding: "Ctrl+3" },
  { id: "toolPlugins", label: "插件面板", description: "切换到右侧插件面板", defaultBinding: "Ctrl+4" },
  {
    id: "hideSelected",
    label: "隐藏选中零件",
    description: "隐藏当前选中的装配实例，不修改装配数据（参考 UG 的 Ctrl+B 隐藏）",
    defaultBinding: "Ctrl+B",
  },
  {
    id: "showHidden",
    label: "显示全部隐藏零件",
    description: "重新显示当前装配体中所有隐藏实例（参考 UG 的显示/隐藏习惯）",
    defaultBinding: "Ctrl+Shift+B",
  },
  {
    id: "viewFit",
    label: "居中并适配窗口",
    description: "保持当前观察方向，将全部可见模型居中并适配到视口（Home）",
    defaultBinding: "Home",
  },
  {
    id: "viewFocusSelected",
    label: "居中到选中零件",
    description: "将当前选中的装配实例居中显示；未选中时适配全部可见模型",
    defaultBinding: "Ctrl+Shift+F",
  },
  {
    id: "viewIsometric",
    label: "等轴测视图",
    description: "恢复等轴测观察方向并适配可见模型（参考 UG 的 F8 定向）",
    defaultBinding: "F8",
  },
  { id: "settings", label: "打开设置", description: "打开设置对话框（在文本框中也可用）", defaultBinding: "Ctrl+," },
];

const MODIFIER_KEYS = new Set(["Control", "Shift", "Alt", "Meta", "OS"]);

const PUNCTUATION_KEYS: Record<string, string> = {
  ",": ",",
  ".": ".",
  "/": "/",
  ";": ";",
  "'": "'",
  "[": "[",
  "]": "]",
  "\\": "\\",
  "-": "-",
  "=": "=",
  "`": "`",
  " ": "Space",
};

/** Normalize a KeyboardEvent.key into the canonical key token, or null if unsupported. */
export function normalizeKeyName(key: string): string | null {
  if (MODIFIER_KEYS.has(key)) {
    return null;
  }
  const lower = key.toLowerCase();
  if (/^[a-z]$/.test(lower)) {
    return lower.toUpperCase();
  }
  if (/^[0-9]$/.test(lower)) {
    return lower;
  }
  if (/^f([1-9]|1[0-2])$/.test(lower)) {
    return lower.toUpperCase();
  }
  if (key === "Home") {
    return "Home";
  }
  if (key in PUNCTUATION_KEYS) {
    return PUNCTUATION_KEYS[key];
  }
  return null;
}

export function isModifierKey(key: string): boolean {
  return MODIFIER_KEYS.has(key);
}

/** Build a canonical accelerator from a keyboard event, or null if it is not a valid binding. */
export function acceleratorFromEvent(event: {
  key: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
}): string | null {
  const base = normalizeKeyName(event.key);
  if (base === null) {
    return null;
  }
  const modifiers: string[] = [];
  if (event.ctrlKey || event.metaKey) {
    modifiers.push("Ctrl");
  }
  if (event.altKey) {
    modifiers.push("Alt");
  }
  if (event.shiftKey) {
    modifiers.push("Shift");
  }
  // Plain typing keys would steal normal input; require a modifier unless it
  // is a function key or the standalone Home view shortcut.
  if (modifiers.length === 0 && !/^(?:F(?:[1-9]|1[0-2])|Home)$/.test(base)) {
    return null;
  }
  return [...modifiers, base].join("+");
}

const CANONICAL_LABEL = /^(?:(?:Ctrl|Alt|Shift)\+)*(?:[A-Z0-9]|F(?:[1-9]|1[0-2])|Home|Space|[,./;'\[\]\\\-=`])$/;

/** Validate a canonical accelerator string (as stored in settings). */
export function isValidBinding(binding: string): boolean {
  if (!CANONICAL_LABEL.test(binding)) {
    return false;
  }
  const parts = binding.split("+");
  const base = parts[parts.length - 1];
  const hasModifier = parts.length > 1;
  // Modifier order must be Ctrl, Alt, Shift.
  const mods = parts.slice(0, -1);
  const allowedOrder = ["Ctrl", "Alt", "Shift"];
  let lastIndex = -1;
  for (const modifier of mods) {
    const index = allowedOrder.indexOf(modifier);
    if (index === -1 || index <= lastIndex) {
      return false;
    }
    lastIndex = index;
  }
  return hasModifier || /^(?:F(?:[1-9]|1[0-2])|Home)$/.test(base);
}

/** Effective accelerator for an action, falling back to its default. */
export function bindingFor(
  actionId: ShortcutActionId,
  overrides: ShortcutOverrides | undefined,
): string {
  const override = overrides?.[actionId];
  if (typeof override === "string" && isValidBinding(override)) {
    return override;
  }
  return SHORTCUT_ACTIONS.find((action) => action.id === actionId)?.defaultBinding ?? "";
}

/**
 * Which action an accelerator triggers, honoring overrides. `Ctrl+Shift+Z` is
 * kept as an alias for redo while redo still uses its default binding.
 */
export function actionForAccelerator(
  accelerator: string,
  overrides: ShortcutOverrides | undefined,
): ShortcutActionId | null {
  for (const action of SHORTCUT_ACTIONS) {
    if (bindingFor(action.id, overrides) === accelerator) {
      return action.id;
    }
  }
  if (
    accelerator === "Ctrl+Shift+Z" &&
    bindingFor("redo", overrides) === "Ctrl+Y"
  ) {
    return "redo";
  }
  return null;
}

/**
 * Find another action already using `accelerator` under `overrides` (which
 * should already contain the candidate binding for `actionId`). Unlike
 * `actionForAccelerator`, this checks every action so a binding that shadows
 * a later action is still reported as a conflict.
 */
export function conflictingShortcutAction(
  actionId: ShortcutActionId,
  accelerator: string,
  overrides: ShortcutOverrides | undefined,
): ShortcutActionId | null {
  for (const action of SHORTCUT_ACTIONS) {
    if (action.id === actionId) {
      continue;
    }
    if (bindingFor(action.id, overrides) === accelerator) {
      return action.id;
    }
  }
  if (
    actionId !== "redo" &&
    accelerator === "Ctrl+Shift+Z" &&
    bindingFor("redo", overrides) === "Ctrl+Y"
  ) {
    return "redo";
  }
  return null;
}

/** Return a new override map with one action bound to `binding` (default removes the override). */
export function setShortcutOverride(
  overrides: ShortcutOverrides | undefined,
  actionId: ShortcutActionId,
  binding: string,
): ShortcutOverrides {
  const next: ShortcutOverrides = { ...(overrides ?? {}) };
  const action = SHORTCUT_ACTIONS.find((entry) => entry.id === actionId);
  if (action && binding === action.defaultBinding) {
    delete next[actionId];
  } else {
    next[actionId] = binding;
  }
  return next;
}

/** Drop unknown actions and malformed bindings from persisted settings. */
export function sanitizeShortcutOverrides(input: unknown): ShortcutOverrides {
  if (typeof input !== "object" || input === null) {
    return {};
  }
  const source = input as Record<string, unknown>;
  const result: ShortcutOverrides = {};
  for (const action of SHORTCUT_ACTIONS) {
    const value = source[action.id];
    if (typeof value !== "string" || !isValidBinding(value)) {
      continue;
    }
    if (value === action.defaultBinding) {
      continue;
    }
    // Silently drop conflicting bindings, keeping the first action in display order.
    if (conflictingShortcutAction(action.id, value, result) !== null) {
      continue;
    }
    result[action.id] = value;
  }
  return result;
}

export function shortcutOverridesEqual(
  a: ShortcutOverrides | undefined,
  b: ShortcutOverrides | undefined,
): boolean {
  for (const action of SHORTCUT_ACTIONS) {
    if (bindingFor(action.id, a) !== bindingFor(action.id, b)) {
      return false;
    }
  }
  return true;
}

/** Human-readable binding for menus: shows "未绑定" only when malformed (never with defaults). */
export function shortcutLabel(
  overrides: ShortcutOverrides | undefined,
  actionId: ShortcutActionId,
): string {
  return bindingFor(actionId, overrides);
}

/** Split a canonical binding into keycap tokens for the settings UI. */
export function shortcutTokens(binding: string, modLabel: string, shiftLabel: string): string[] {
  return binding.split("+").map((token) => {
    if (token === "Ctrl") {
      return modLabel;
    }
    if (token === "Shift") {
      return shiftLabel;
    }
    return token;
  });
}
