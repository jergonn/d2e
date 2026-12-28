// Versioned, local-only workbench preferences. Nothing here is domain data:
// projects, parts, assemblies and plugins always come from the Rust snapshot.

import {
  sanitizeShortcutOverrides,
  shortcutOverridesEqual,
  type ShortcutOverrides,
} from "./shortcuts";

export type ThemePreference = "dark" | "light" | "system";
export type DensityPreference = "compact" | "comfortable";

export interface AppSettings {
  theme: ThemePreference;
  density: DensityPreference;
  showGrid: boolean;
  showAxes: boolean;
  autoRotate: boolean;
  /** User-customized accelerators; only changed actions are stored. */
  shortcutOverrides: ShortcutOverrides;
}

export interface StoredSettings {
  version: 1;
  settings: AppSettings;
}

export const SETTINGS_STORAGE_KEY = "3d2everything.workbench.settings.v1";

export const DEFAULT_SETTINGS: AppSettings = {
  theme: "dark",
  density: "compact",
  showGrid: true,
  showAxes: true,
  autoRotate: false,
  shortcutOverrides: {},
};

function sanitizeSettings(input: unknown): AppSettings {
  const source =
    typeof input === "object" && input !== null
      ? (input as Record<string, unknown>)
      : {};
  const theme: ThemePreference =
    source.theme === "dark" || source.theme === "light" || source.theme === "system"
      ? source.theme
      : DEFAULT_SETTINGS.theme;
  const density: DensityPreference =
    source.density === "compact" || source.density === "comfortable"
      ? source.density
      : DEFAULT_SETTINGS.density;
  return {
    theme,
    density,
    showGrid:
      typeof source.showGrid === "boolean" ? source.showGrid : DEFAULT_SETTINGS.showGrid,
    showAxes:
      typeof source.showAxes === "boolean" ? source.showAxes : DEFAULT_SETTINGS.showAxes,
    autoRotate:
      typeof source.autoRotate === "boolean"
        ? source.autoRotate
        : DEFAULT_SETTINGS.autoRotate,
    shortcutOverrides: sanitizeShortcutOverrides(source.shortcutOverrides),
  };
}

/** Read persisted preferences, falling back to defaults on any malformed data. */
export function loadSettings(): AppSettings {
  try {
    const raw = window.localStorage.getItem(SETTINGS_STORAGE_KEY);
    if (raw === null) {
      return { ...DEFAULT_SETTINGS };
    }
    const parsed: unknown = JSON.parse(raw);
    const stored =
      typeof parsed === "object" && parsed !== null && "settings" in parsed
        ? (parsed as { settings?: unknown }).settings
        : parsed;
    return sanitizeSettings(stored);
  } catch {
    return { ...DEFAULT_SETTINGS, shortcutOverrides: {} };
  }
}

/** Persist preferences. Storage may be unavailable (private mode); never throw. */
export function saveSettings(settings: AppSettings): boolean {
  try {
    const payload: StoredSettings = { version: 1, settings };
    window.localStorage.setItem(SETTINGS_STORAGE_KEY, JSON.stringify(payload));
    return true;
  } catch {
    return false;
  }
}

export function settingsEqual(a: AppSettings, b: AppSettings): boolean {
  return (
    a.theme === b.theme &&
    a.density === b.density &&
    a.showGrid === b.showGrid &&
    a.showAxes === b.showAxes &&
    a.autoRotate === b.autoRotate &&
    shortcutOverridesEqual(a.shortcutOverrides, b.shortcutOverrides)
  );
}
