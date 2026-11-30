"use client"

import { useCallback, useEffect, useRef } from "react"
import { toast } from "sonner"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabStore, useTabActions } from "@/contexts/tab-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import {
  takePendingDeepLink,
  takePendingHarnessLink,
  type PendingDeepLink,
} from "@/lib/deep-link"
import { queueHarnessLink } from "@/lib/harness-link"
import type { AgentType } from "@/lib/types"

/**
 * Handles `/workspace?folderId=X&conversationId=Y&agent=Z` URLs. Runs once,
 * after the workspace has loaded everything the link is checked against.
 *
 * On Windows and Linux this is also where a cold-start `heph-work://session/<id>`
 * arrives: the URL comes in on argv, so the backend can resolve it and point
 * the window straight at this query string before the webview exists. (macOS
 * learns about the link too late for that and uses {@link PendingDeepLinkBridge}'s
 * parked-target drain instead.)
 *
 * The conversations are shown for it: the tab it opens may be the one already
 * active under the view the window opened on (the assistants page, say),
 * which an activation alone would leave hidden.
 */
export function DeepLinkBootstrap() {
  const foldersHydrated = useAppWorkspaceStore((s) => s.foldersHydrated)
  const tabsHydrated = useTabStore((s) => s.tabsHydrated)
  // The conversation check below is the only thing that can reject a link, and
  // `conversations` loads on its own request, fired in parallel with the folder
  // one (see `AppWorkspaceProvider`). Waiting for folders and tabs alone would
  // let that request lose the race and turn a perfectly good link into a
  // permanent "not found" — the URL is cleared on the way out, so there is no
  // second chance. `conversationsLoading` starts true, so this also covers the
  // very first load, not just refreshes.
  const conversationsLoading = useAppWorkspaceStore(
    (s) => s.conversationsLoading
  )
  const { openTab } = useTabActions()
  const openConversations = useOptionalWorkbenchRoute()?.openConversations
  const ranRef = useRef(false)

  useEffect(() => {
    if (ranRef.current) return
    if (!foldersHydrated || !tabsHydrated || conversationsLoading) return
    ranRef.current = true

    if (typeof window === "undefined") return

    const params = new URLSearchParams(window.location.search)
    const rawFolderId = params.get("folderId")
    const rawConversationId = params.get("conversationId")
    const rawAgent = params.get("agent") as AgentType | null

    if (!rawFolderId && !rawConversationId) return

    const clearUrl = () => {
      try {
        window.history.replaceState({}, "", "/workspace")
      } catch {
        /* ignore */
      }
    }

    void (async () => {
      try {
        const folderId = rawFolderId ? Number(rawFolderId) : null
        const conversationId = rawConversationId
          ? Number(rawConversationId)
          : null

        if (folderId == null || !Number.isFinite(folderId)) return
        if (conversationId == null || !Number.isFinite(conversationId)) return
        if (!rawAgent) return

        // Read at run time: this effect fires once when hydration completes,
        // and getState() sees exactly the lists as of that moment.
        const { folders, addFolderToWorkspaceById } =
          useAppWorkspaceStore.getState()

        let folder = folders.find((f) => f.id === folderId)
        if (!folder) {
          try {
            folder = await addFolderToWorkspaceById(folderId)
          } catch (err) {
            console.error("[DeepLinkBootstrap] open folder failed:", err)
            toast.error("Unable to open linked folder")
            return
          }
        }

        // Re-read after the await: opening a folder refreshes the workspace,
        // and a snapshot taken before it is stale by definition.
        const hasConv = useAppWorkspaceStore
          .getState()
          .conversations.some(
            (c) =>
              c.id === conversationId &&
              c.folder_id === folderId &&
              c.agent_type === rawAgent
          )
        if (!hasConv) {
          toast.error("Linked conversation not found")
          return
        }

        openConversations?.()
        openTab(folderId, conversationId, rawAgent, true)
      } finally {
        clearUrl()
      }
    })()
  }, [
    foldersHydrated,
    tabsHydrated,
    conversationsLoading,
    openTab,
    openConversations,
  ])

  return null
}

/**
 * Opens OS `heph-work://session/<id>` deep links without reloading the workspace.
 * Tauri delivers events only to webviews with registered listeners, so the
 * backend parks the resolved target and sends a payload-less
 * `workspace://deep-link-pending` nudge instead; `takePendingDeepLink` is an
 * atomic take, so the mount drain and every nudge-driven drain compete for one
 * slot and exactly one of them opens the tab. Nothing can be replayed onto a
 * later mount, and nothing opens twice.
 *
 * A `heph-work://harness/install?ref=…` link travels the same way, in a slot of
 * its own, behind the same nudge: every drain here takes both slots. What the
 * Harness slot gives is an item's address, handed on to `HarnessLinkBootstrap`
 * (which may mount after this, or not at all on this route), which opens it
 * once the workspace is ready.
 *
 * Latest workspace state is held in a ref so the single subscription always
 * sees fresh state without re-subscribing on every change. A request that
 * arrives before folders/tabs hydrate is queued and replayed.
 */
export function PendingDeepLinkBridge() {
  const foldersHydrated = useAppWorkspaceStore((s) => s.foldersHydrated)
  const tabsHydrated = useTabStore((s) => s.tabsHydrated)
  const { openTab } = useTabActions()
  // Shown for each conversation it opens, as DeepLinkBootstrap does.
  const openConversations = useOptionalWorkbenchRoute()?.openConversations

  // Workspace state is read via getState() at attempt time; only the tab
  // half (and the route) still needs a ref mirror (they live in contexts,
  // not stores).
  const stateRef = useRef({ tabsHydrated, openTab, openConversations })
  useEffect(() => {
    stateRef.current = { tabsHydrated, openTab, openConversations }
  }, [tabsHydrated, openTab, openConversations])

  // Each drain clears the backend slot, so queue links until hydration finishes.
  const pendingRef = useRef<PendingDeepLink[]>([])

  // Tail of the batches already running. Opening a tab can await a folder
  // load, so without this a request that arrives during that await would be
  // opened by its own batch first and leave the *earlier* conversation
  // focused. Chaining keeps batches strictly first-in-first-out.
  const runningRef = useRef<Promise<void>>(Promise.resolve())

  const attempt = useCallback(() => {
    if (pendingRef.current.length === 0) return
    if (
      !useAppWorkspaceStore.getState().foldersHydrated ||
      !stateRef.current.tabsHydrated
    ) {
      return // wait for hydration
    }
    // Take the whole queue before the async work (mirrors DeepLinkBootstrap)
    // so a later state change can't replay what is already being opened.
    const requests = pendingRef.current
    pendingRef.current = []
    runningRef.current = runningRef.current
      .then(async () => {
        for (const req of requests) {
          // Ensure the folder is in the workspace so the tab has a home. Read
          // the store per request: an earlier one may have just added it.
          const workspace = useAppWorkspaceStore.getState()
          if (!workspace.folders.some((f) => f.id === req.folderId)) {
            try {
              await workspace.addFolderToWorkspaceById(req.folderId)
            } catch (err) {
              console.error("[PendingDeepLinkBridge] open folder failed:", err)
              continue
            }
          }
          // The backend already resolved the conversation. Open the tab and
          // let its title and content hydrate.
          stateRef.current.openConversations?.()
          stateRef.current.openTab(
            req.folderId,
            req.conversationId,
            req.agent,
            true
          )
        }
      })
      // Never leave the chain rejected: every later batch hangs off it.
      .catch((err) => {
        console.error("[PendingDeepLinkBridge] focus batch failed:", err)
      })
  }, [])

  // Replay queued requests once hydration flips ready.
  useEffect(() => {
    attempt()
  }, [foldersHydrated, tabsHydrated, attempt])

  useEffect(() => {
    let unsubscribe: (() => void) | undefined
    let cancelled = false

    // Claim the parked deep link, if this call is the one that gets it.
    const drainDeepLink = async () => {
      const parked = await takePendingDeepLink()
      // Nothing to re-park on unmount: the workspace is tearing down, so
      // there is no tab left to open. Dropping it beats resurrecting it.
      if (cancelled || !parked) return
      pendingRef.current.push(parked)
      attempt()
    }

    // Unlike a conversation target, the address is handed on even when this
    // bridge has gone in the meantime: it waits outside React for whichever
    // workspace opens it, and the backend has let go of it already — so a
    // StrictMode remount, or any other remount, does not lose it.
    const drainHarnessLink = async () => {
      const ref = await takePendingHarnessLink()
      if (ref) queueHarnessLink(ref)
    }

    void (async () => {
      try {
        const { getTransport } = await import("@/lib/transport")
        const transport = getTransport()

        const offPending = await transport.subscribe(
          "workspace://deep-link-pending",
          () => {
            void drainDeepLink()
            void drainHarnessLink()
          }
        )
        if (cancelled) offPending()
        else unsubscribe = offPending
      } catch (err) {
        console.warn("[PendingDeepLinkBridge] subscription failed:", err)
      }

      // Drain after subscribing to claim anything parked before the listener
      // was registered.
      await Promise.all([drainDeepLink(), drainHarnessLink()])
    })()

    return () => {
      cancelled = true
      unsubscribe?.()
    }
  }, [attempt])

  return null
}
