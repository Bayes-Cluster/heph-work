/**
 * Appearance settings as part of configuration sync.
 *
 * Theme colour, fonts, zoom, background display and custom styles live in this
 * webview's localStorage — the pre-paint script needs them before React exists.
 * The backend cannot read localStorage, so two things bridge it to a config
 * snapshot (see `src-tauri/src/commands/config_sync/appearance.rs`):
 *
 * - **Mirror**: whenever a synced key changes, the whole synced set is sent to
 *   the backend, which keeps it in one database row the `appearance` domain
 *   carries. A local desktop window also mirrors on launch (its localStorage is
 *   THE appearance of that machine); a browser does not, because in server mode
 *   every browser has its own appearance and merely opening one must not
 *   replace what the others set.
 * - **Adopt**: a restore / import / rollback returns the applied values to the
 *   client that ran it, which writes them into localStorage and announces each
 *   one as a `storage` event — the path every provider already follows when
 *   another window changes a setting, so this window updates live and other
 *   windows of the same origin follow on their own.
 */

import { sanitizeCustomCss, sanitizeCustomTheme } from "./custom-style"
import { isLocalDesktop } from "./platform"
import { getTransport } from "./transport"

/**
 * Must match `APPEARANCE_STORAGE_KEYS` in
 * `src-tauri/src/commands/config_sync/appearance.rs` (a test holds the two
 * together). Deliberately absent: the background image's version stamp and
 * market source page (meaningless without the image file, which stays on its
 * machine) and the custom-style escape hatch (a per-machine safety switch).
 */
export const SYNCED_APPEARANCE_KEYS = [
  "theme",
  "heph-work-theme-color",
  "heph-work-zoom-level",
  "heph-work-welcome-quick-actions",
  "heph-work-chat-animations",
  "heph-work-chat-content-width",
  "heph-work-ui-font",
  "heph-work-ui-font-custom",
  "heph-work-ui-font-stack",
  "heph-work-editor-font",
  "heph-work-editor-font-custom",
  "heph-work-editor-font-size",
  "heph-work-editor-ligatures",
  "heph-work-editor-word-wrap",
  "heph-work-terminal-font",
  "heph-work-terminal-font-custom",
  "heph-work-terminal-font-size",
  "heph-work-terminal-ligatures",
  "heph-work-workspace-bg-enabled",
  "heph-work-workspace-bg-mask",
  "heph-work-workspace-bg-blur",
  "heph-work-workspace-bg-fill",
  "heph-work-workspace-bg-panel-opacity",
  "heph-work-custom-theme",
  "heph-work-custom-theme-enabled",
  "heph-work-custom-css",
  "heph-work-custom-css-enabled",
] as const

const SYNCED = new Set<string>(SYNCED_APPEARANCE_KEYS)

export function isSyncedAppearanceKey(key: string): boolean {
  return SYNCED.has(key)
}

export type AppearanceValues = Record<string, string>

/** The synced subset of this window's localStorage. */
export function readSyncedAppearance(): AppearanceValues {
  const values: AppearanceValues = {}
  if (typeof window === "undefined") return values
  try {
    for (const key of SYNCED_APPEARANCE_KEYS) {
      const value = window.localStorage.getItem(key)
      if (value !== null) values[key] = value
    }
  } catch {
    // Storage disabled: nothing to mirror.
  }
  return values
}

export async function mirrorAppearanceNow(): Promise<void> {
  if (typeof window === "undefined") return
  try {
    await getTransport().call<null>("config_sync_mirror_appearance", {
      values: readSyncedAppearance(),
    })
  } catch (err) {
    // A mirror that failed only means the next snapshot carries the previous
    // appearance; the next change retries.
    console.error("[appearance-sync] mirror failed", err)
  }
}

/** What `<ThemeProvider enableSystem>` accepts (next-themes' default list). */
const THEME_MODES = new Set(["light", "dark", "system"])

const MIRROR_DELAY_MS = 1000
let mirrorTimer: ReturnType<typeof setTimeout> | null = null

/** Debounced: a slider drag or a colour picker writes many times a second. */
export function scheduleAppearanceMirror(delayMs = MIRROR_DELAY_MS): void {
  if (typeof window === "undefined") return
  if (mirrorTimer !== null) clearTimeout(mirrorTimer)
  mirrorTimer = setTimeout(() => {
    mirrorTimer = null
    void mirrorAppearanceNow()
  }, delayMs)
}

/** Launch-time mirror: local desktop windows only (see the module comment). */
export function mirrorAppearanceOnLaunch(): void {
  if (isLocalDesktop()) scheduleAppearanceMirror()
}

/**
 * Re-run the checks a value went through when it was saved on the machine it
 * came from. The snapshot is a file anyone can edit and a share the user may
 * not fully control, so what it says is not trusted to have been checked.
 * `null` = drop the key.
 */
function clean(key: string, value: string): string | null {
  if (key === "theme") {
    // next-themes puts this straight into the root element's class list; a
    // value with a space in it throws there, on every launch after.
    return THEME_MODES.has(value) ? value : null
  }
  if (key === "heph-work-custom-css") {
    if (value === "") return value
    return sanitizeCustomCss(value).css
  }
  if (key === "heph-work-custom-theme") {
    try {
      return JSON.stringify(sanitizeCustomTheme(JSON.parse(value)))
    } catch {
      return null
    }
  }
  return value
}

/**
 * Write synced appearance values into this window's localStorage and announce
 * them. Returns how many keys changed.
 *
 * Everything else — whitelisting colours, zooms and font ids, clamping
 * opacities — happens where it always does: in the providers' `storage`
 * handlers and the pre-paint script, which treat these values exactly like
 * ones written by another window.
 */
export function adoptSyncedAppearance(
  values: AppearanceValues | undefined | null
): number {
  if (!values || typeof window === "undefined") return 0
  let changed = 0
  for (const [key, raw] of Object.entries(values)) {
    if (!isSyncedAppearanceKey(key) || typeof raw !== "string") continue
    const value = clean(key, raw)
    if (value === null) continue
    let oldValue: string | null
    try {
      oldValue = window.localStorage.getItem(key)
      if (oldValue === value) continue
      window.localStorage.setItem(key, value)
    } catch {
      continue
    }
    changed += 1
    // Other windows of this origin get a real `storage` event from the write
    // above; this one never does, so it is told the same way.
    window.dispatchEvent(
      new StorageEvent("storage", {
        key,
        oldValue,
        newValue: value,
        storageArea: window.localStorage,
        url: window.location.href,
      })
    )
  }
  if (changed > 0) scheduleAppearanceMirror()
  return changed
}
