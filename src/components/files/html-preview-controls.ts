"use client"

import { useEffect, useSyncExternalStore } from "react"

/** Where an HTML preview puts its controls: its own header strip, or its
 *  host's (published here). */
export type HtmlPreviewChrome = "bar" | "hoisted"

/**
 * An HTML preview's own controls, published for its host to render.
 *
 * The preview has two chromes (see `HtmlPreview`'s `chrome` prop). With
 * `"bar"` it draws its own header strip — that is what the transcript's file
 * viewer drawer and the canvas file card get, since neither has a place to put
 * these. With `"hoisted"` it draws no strip at all and publishes the same
 * controls here instead, so the file column can fold them into the one header
 * it already has (`FileWorkspaceHeader`) rather than stacking a second row of
 * chrome under it.
 */
export interface HtmlPreviewControls {
  /** The preview's HTML with its local resources resolved. */
  inlined: string | null
  /** Whether the document's scripts may run — the preview's one security
   *  switch, always shown by the host rather than buried in a menu. */
  scripts: {
    on: boolean
    /** State-dependent label, e.g. "Enable scripts" / "Scripts on". */
    label: string
    /** The longer explanation, shown on hover. */
    hint: string
    toggle: () => void
  }
}

// Keyed by file tab id: the host looks up the tab it is showing, so a preview
// that is still mounted behind a full-page route can never drive the header of
// a different file.
const published = new Map<string, HtmlPreviewControls>()
const listeners = new Set<() => void>()

function emit(): void {
  for (const listener of [...listeners]) listener()
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/**
 * Publish a hoisted preview's controls for as long as it is mounted.
 *
 * `controls` must be a memoized value — it is the effect's dependency, so a
 * fresh object each render would republish (and re-render the host) on every
 * pass.
 */
export function usePublishHtmlPreviewControls(
  tabId: string,
  controls: HtmlPreviewControls | null
): void {
  useEffect(() => {
    if (!controls) return
    published.set(tabId, controls)
    emit()
    return () => {
      if (published.get(tabId) !== controls) return
      published.delete(tabId)
      emit()
    }
  }, [controls, tabId])
}

/** The controls of the preview showing `tabId`, if one is hoisted. */
export function useHtmlPreviewControls(
  tabId: string | null
): HtmlPreviewControls | null {
  return useSyncExternalStore(
    subscribe,
    () => (tabId ? (published.get(tabId) ?? null) : null),
    () => null
  )
}

/** Tests only. */
export function resetHtmlPreviewControlsForTests(): void {
  published.clear()
  emit()
}
