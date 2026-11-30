// ⌘W that nothing on the page claimed, handed back by the macOS app menu (the
// Rust `app_menu` module). The workspace claims ⌘W in its own keydown listener,
// but a keystroke pressed inside an iframe goes to that frame's document, so the menu receives it — and where its
// "Close Window" used to close the whole workspace instead of a tab.

import type { WorkspaceMode, WorkspacePane } from "@/contexts/workspace-context"

export const CLOSE_SHORTCUT_EVENT = "app://close-shortcut"

export interface CloseShortcutPayload {
  /** The workspace window ⌘W was pressed in. Every webview hears the event,
   *  so each listener checks this against its own window. */
  window: string
}

/** The chord the menu item is bound to, as the shortcut matcher reads it. */
export const MENU_CLOSE_CHORD = {
  key: "w",
  code: "KeyW",
  metaKey: true,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
} as const

export type CloseShortcutOrigin =
  /** An element of this document that stands for where it was pressed: the
   *  focused iframe. */
  | { kind: "element"; element: Element }
  /** This document had the keystroke, and its listeners let it through. */
  | { kind: "page" }
  /** No view in the window had keyboard focus — as after the page that had it
   *  was closed. */
  | { kind: "window" }

export function closeShortcutOrigin(
  doc: Document = document
): CloseShortcutOrigin {
  // True while an iframe of this document has focus too: `hasFocus` counts
  // nested browsing contexts, and `activeElement` is then the iframe.
  if (!doc.hasFocus()) return { kind: "window" }
  const active = doc.activeElement
  return active instanceof HTMLIFrameElement
    ? { kind: "element", element: active }
    : { kind: "page" }
}

/** The workspace pane `element` sits in, by the `data-workspace-pane` mark on
 *  each pane's content (see the workspace layout). Null outside both: a side
 *  panel, a full-page route. */
export function workspacePaneOf(element: Element): WorkspacePane | null {
  const pane = element
    .closest("[data-workspace-pane]")
    ?.getAttribute("data-workspace-pane")
  return pane === "conversation" || pane === "files" ? pane : null
}

/** Which tab strip the workspace's tab shortcuts act on, with `pane` as the
 *  pane the user is in. A maximized column covers the other one, so while
 *  either is maximized its strip — the only one on screen — is the one meant,
 *  whatever pane was last active. */
export function tabShortcutTarget(
  mode: WorkspaceMode,
  pane: WorkspacePane,
  filesMaximized: boolean,
  conversationMaximized: boolean
): { conversation: boolean; files: boolean } {
  const target: WorkspacePane = filesMaximized
    ? "files"
    : conversationMaximized
      ? "conversation"
      : pane
  return {
    conversation:
      mode === "conversation" ||
      (mode === "fusion" && target === "conversation"),
    files: mode === "fusion" && target === "files",
  }
}
