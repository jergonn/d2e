/** Per-project "remember last export folder" preference stored in WebView. */
const EXPORT_DESTINATION_KEY_PREFIX = "3d2everything.export.destination.v1:";

export function loadExportDestination(projectId: string): string | null {
  try {
    const value = window.localStorage.getItem(`${EXPORT_DESTINATION_KEY_PREFIX}${projectId}`);
    return value !== null && value.trim() !== "" ? value : null;
  } catch {
    return null;
  }
}

export function saveExportDestination(projectId: string, destination: string | null): void {
  try {
    const key = `${EXPORT_DESTINATION_KEY_PREFIX}${projectId}`;
    if (destination === null) {
      window.localStorage.removeItem(key);
    } else {
      window.localStorage.setItem(key, destination);
    }
  } catch {
    // A disabled or full WebView storage simply keeps the choice in memory.
  }
}
