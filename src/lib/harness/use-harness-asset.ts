"use client"

import { useEffect, useState } from "react"

import {
  createBackgroundObjectUrl,
  revokeBackgroundObjectUrl,
} from "@/lib/workspace-background"
import { isHarnessAssetPath, harnessAsset } from "./api"
import type { HarnessAsset } from "./types"

/**
 * Image types the proxy's bytes may be shown as. Raster formats only: a blob
 * URL lives in the app's own origin, and an SVG opened from one ("open image
 * in new tab") is a document that can run script there. Whatever else the
 * backend hands back is treated as no image.
 */
const IMAGE_TYPES: ReadonlySet<string> = new Set([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
  "image/avif",
  "image/bmp",
  "image/x-icon",
  "image/vnd.microsoft.icon",
])

/** How many images' bytes are kept. A long scroll through the catalog passes
 *  hundreds of publishers; the oldest are let go and fetched again if needed. */
const CACHE_LIMIT = 256

// Cache the bytes per path so cards with the same image share one request.
// Each consumer creates and revokes its own blob URL.
const assetCache = new Map<string, Promise<HarnessAsset>>()

function loadAsset(path: string): Promise<HarnessAsset> {
  const cached = assetCache.get(path)
  if (cached) return cached

  const promise = harnessAsset(path).then((asset) => {
    const mime = asset.mime.split(";")[0].trim().toLowerCase()
    if (!IMAGE_TYPES.has(mime)) {
      throw new Error(`Not an image type the app shows: ${asset.mime}`)
    }
    return { mime, dataBase64: asset.dataBase64 }
  })
  assetCache.set(path, promise)
  if (assetCache.size > CACHE_LIMIT) {
    // A Map iterates in insertion order: the first key is the oldest.
    const oldest = assetCache.keys().next().value
    if (oldest !== undefined) assetCache.delete(oldest)
  }
  // A failure is not kept: the next card to ask gets a fresh try. Guarded on
  // identity so a late failure cannot evict a newer entry.
  promise.catch(() => {
    if (assetCache.get(path) === promise) assetCache.delete(path)
  })
  return promise
}

export interface HarnessAssetState {
  /** A blob URL for the image, or `null` while loading and on failure. */
  src: string | null
  failed: boolean
}

const NONE: HarnessAssetState = { src: null, failed: false }

/**
 * An image kept on spacering.net, as something an `<img>` can show.
 *
 * The page never loads it from there: the backend fetches the bytes
 * (`harness_asset`) and they are shown from a blob URL. `path` is the
 * site-relative address the catalog gave — a publisher's `avatar`, a prompt's
 * `cover`; anything else, and `null`, yields no image and no request.
 */
export function useHarnessAsset(
  path: string | null | undefined
): HarnessAssetState {
  const [state, setState] = useState<{
    path: string
    outcome: HarnessAssetState
  }>()
  const usable = isHarnessAssetPath(path) ? path : null

  useEffect(() => {
    if (!usable) return

    let cancelled = false
    let objectUrl: string | null = null
    loadAsset(usable)
      .then((asset) => {
        if (cancelled) return
        objectUrl = createBackgroundObjectUrl(asset)
        setState({ path: usable, outcome: { src: objectUrl, failed: false } })
      })
      .catch(() => {
        if (cancelled) return
        setState({ path: usable, outcome: { src: null, failed: true } })
      })

    return () => {
      cancelled = true
      if (objectUrl) revokeBackgroundObjectUrl(objectUrl)
    }
  }, [usable])

  if (!usable) return path ? { src: null, failed: true } : NONE
  // Keyed by path: a row that now shows another publisher reports nothing
  // until that one's image arrives, rather than the previous one's.
  return state?.path === usable ? state.outcome : NONE
}

/** Test-only: drop the cached bytes so tests do not share them. */
export function __resetHarnessAssetCacheForTests(): void {
  assetCache.clear()
}
