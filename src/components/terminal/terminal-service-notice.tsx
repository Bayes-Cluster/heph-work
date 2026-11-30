"use client"

import { useEffect } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { isLoopbackHost } from "@/lib/link-classify"
import { openUrl, subscribe } from "@/lib/platform"
import {
  TERMINAL_SERVICE_DETECTED_EVENT,
  type DetectedService,
} from "@/lib/terminal-services"
import { isDesktop, isRemoteDesktopMode } from "@/lib/transport"
import { getCurrentWindowLabel } from "@/lib/window-label"

export function TerminalServiceNotice() {
  const t = useTranslations("Folder.terminal")

  useEffect(() => {
    if (isRemoteDesktopMode()) return
    const owner = isDesktop() ? getCurrentWindowLabel() : "web"
    const canOpen = isDesktop() || isLoopbackHost(window.location.hostname)
    let cancelled = false
    let unsubscribe: (() => void) | undefined

    void subscribe<DetectedService>(
      TERMINAL_SERVICE_DETECTED_EVENT,
      (service) => {
        if (cancelled || service.ownerWindow !== owner) return
        toast(t("serviceDetected", { address: service.authority }), {
          id: `service:${service.origin}`,
          duration: 10_000,
          action: canOpen
            ? {
                label: t("serviceOpen"),
                onClick: () => void openUrl(service.url),
              }
            : undefined,
        })
      }
    ).then(
      (stop) => {
        if (cancelled) stop()
        else unsubscribe = stop
      },
      () => {}
    )

    return () => {
      cancelled = true
      unsubscribe?.()
    }
  }, [t])

  return null
}
