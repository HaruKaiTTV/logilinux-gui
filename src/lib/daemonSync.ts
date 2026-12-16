import { invoke } from "@tauri-apps/api/core";
import {
  getBlankScreenJpegBase64,
  KeypadImageLike,
  renderKeypadScreenJpegBase64,
  TileImageMappingLike,
} from "./keypadDisplay";

export interface DaemonStatus {
  enabled: boolean;
  running: boolean;
  pid: number | null;
}

interface DaemonPageScreen {
  app: string;
  page: number;
  jpegBase64: string;
}

interface DaemonStateSyncPayload {
  enabled?: boolean;
  activeApp: string;
  dialSensitivity?: number;
  activePages: Record<string, number>;
  mappings: Record<string, Record<string, Record<string, Record<string, unknown>>>>;
  pageScreens: DaemonPageScreen[];
  blankScreenJpegBase64?: string;
}

const BUTTON_MAPPING_KEY_RE = /^button-mappings-(CREATIVE_CONSOLE|DIALPAD)-(.+)-page-([1-5])$/;
const TILE_IMAGE_KEY_RE = /^keypad-tile-images-(.+)-page-([1-5])$/;
const ACTIVE_PAGE_KEY_RE = /^active-page-(.+)$/;

let pendingTimer: number | null = null;
let syncQueue: Promise<void> = Promise.resolve();

export async function syncDaemonStateFromStorage(options?: {
  activeApp?: string;
  dialSensitivity?: number;
  enabled?: boolean;
}): Promise<void> {
  const activePages: Record<string, number> = { "All Apps": 1 };
  const mappings: Record<string, Record<string, Record<string, Record<string, unknown>>>> = {};
  const tileEntries: Array<{ app: string; page: number; tiles: TileImageMappingLike }> = [];

  let imageLibrary: KeypadImageLike[] = [];
  const savedLibrary = localStorage.getItem("keypad-images");
  if (savedLibrary) {
    try {
      const parsed = JSON.parse(savedLibrary);
      if (Array.isArray(parsed)) {
        imageLibrary = parsed;
      }
    } catch (err) {
      console.error("Failed to parse keypad image library for daemon sync:", err);
    }
  }

  for (let i = 0; i < localStorage.length; i++) {
    const key = localStorage.key(i);
    if (!key) continue;
    const raw = localStorage.getItem(key);
    if (!raw) continue;

    const activePageMatch = key.match(ACTIVE_PAGE_KEY_RE);
    if (activePageMatch) {
      const app = activePageMatch[1];
      const page = parseInt(raw, 10);
      if (!isNaN(page) && page >= 1 && page <= 5) {
        activePages[app] = page;
      }
      continue;
    }

    const mappingMatch = key.match(BUTTON_MAPPING_KEY_RE);
    if (mappingMatch) {
      const [, deviceType, app, page] = mappingMatch;
      try {
        const parsed = JSON.parse(raw);
        if (parsed && typeof parsed === "object") {
          if (!mappings[deviceType]) mappings[deviceType] = {};
          if (!mappings[deviceType][app]) mappings[deviceType][app] = {};
          mappings[deviceType][app][page] = parsed;
        }
      } catch (err) {
        console.error(`Failed to parse ${key} for daemon sync:`, err);
      }
      continue;
    }

    const tileMatch = key.match(TILE_IMAGE_KEY_RE);
    if (tileMatch) {
      const [, app, pageStr] = tileMatch;
      const page = parseInt(pageStr, 10);
      try {
        const parsed = JSON.parse(raw) as TileImageMappingLike;
        if (parsed && typeof parsed === "object" && Object.keys(parsed).length > 0) {
          tileEntries.push({ app, page, tiles: parsed });
        }
      } catch (err) {
        console.error(`Failed to parse ${key} for daemon sync:`, err);
      }
    }
  }

  const pageScreens: DaemonPageScreen[] = [];
  for (const entry of tileEntries) {
    try {
      const jpegBase64 = await renderKeypadScreenJpegBase64(entry.tiles, imageLibrary);
      if (jpegBase64) {
        pageScreens.push({
          app: entry.app,
          page: entry.page,
          jpegBase64,
        });
      }
    } catch (err) {
      console.error(`Failed to render daemon page screen ${entry.app} page ${entry.page}:`, err);
    }
  }

  const payload: DaemonStateSyncPayload = {
    enabled: options?.enabled,
    activeApp: options?.activeApp || "All Apps",
    dialSensitivity: options?.dialSensitivity ?? 1,
    activePages,
    mappings,
    pageScreens,
    blankScreenJpegBase64: getBlankScreenJpegBase64(),
  };

  await invoke("sync_daemon_state", { payload });
}

export function scheduleDaemonStateSync(options?: {
  activeApp?: string;
  dialSensitivity?: number;
  enabled?: boolean;
}) {
  if (pendingTimer !== null) {
    window.clearTimeout(pendingTimer);
  }
  pendingTimer = window.setTimeout(() => {
    pendingTimer = null;
    syncQueue = syncQueue
      .then(() => syncDaemonStateFromStorage(options))
      .catch((err) => console.error("Failed to sync daemon state:", err));
  }, 200);
}

export async function restoreActivePagesFromDaemon(): Promise<void> {
  try {
    const pages = await invoke<Record<string, number>>("get_daemon_active_pages");
    if (!pages || typeof pages !== "object") return;
    for (const [app, page] of Object.entries(pages)) {
      if (typeof page === "number" && page >= 1 && page <= 5) {
        localStorage.setItem(`active-page-${app}`, String(page));
      }
    }
  } catch (err) {
    console.warn("Could not restore active pages from daemon:", err);
  }
}

export async function fetchDaemonStatus(): Promise<DaemonStatus> {
  return invoke<DaemonStatus>("get_daemon_status");
}

export async function updateDaemonEnabled(enabled: boolean): Promise<DaemonStatus> {
  return invoke<DaemonStatus>("set_daemon_enabled", { enabled });
}
