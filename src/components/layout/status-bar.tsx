"use client"

import { StatusBarStats } from "@/components/layout/status-bar-stats"
import { StatusBarTasks } from "@/components/layout/status-bar-tasks"
import { StatusBarAlerts } from "@/components/layout/status-bar-alerts"
import { StatusBarMcp } from "@/components/layout/status-bar-mcp"
import { StatusBarComputer } from "@/components/layout/status-bar-computer"
import { StatusBarUpdate } from "@/components/layout/status-bar-update"
import { StatusBarWebService } from "@/components/layout/status-bar-web-service"
import { CommandDropdown } from "@/components/layout/command-dropdown"
import { StatusBarHephaestus } from "@/components/layout/status-bar-hephaestus"
import { useIsMobile } from "@/hooks/use-mobile"

export function StatusBar() {
  const isMobile = useIsMobile()

  if (isMobile) {
    return (
      <div className="h-8 shrink-0 border-t border-border ws-chrome-border ws-surface-muted px-3 flex items-center justify-between text-xs text-muted-foreground">
        <div className="flex items-center gap-3">
          <StatusBarHephaestus compact />
          <StatusBarStats />
        </div>
        <div className="flex items-center gap-3">
          <StatusBarUpdate />
          <CommandDropdown />
          {/* Narrow is a viewport width, not a browser: a desktop window
              shrunk below the breakpoint must still say the web service is
              listening. Renders nothing outside the local desktop. */}
          <StatusBarMcp />
          <StatusBarWebService />
          <StatusBarAlerts />
        </div>
      </div>
    )
  }

  return (
    <div className="h-8 shrink-0 border-t border-border ws-chrome-border ws-surface-muted ps-2 pe-4 flex items-center justify-between text-xs text-muted-foreground">
      <div className="flex min-w-0 items-center gap-3">
        <StatusBarHephaestus />
        <StatusBarStats />
      </div>
      <div className="flex items-center gap-4">
        <StatusBarUpdate />
        <StatusBarTasks />
        {/* Command launcher (moved from the aux "session details" tab), taking
            the slot the old static branch label (StatusBarSessionInfo) held. */}
        <CommandDropdown />
        {/* Computer use: which windows agents may see right now. Renders
            nothing unless the desktop runtime has it switched on. */}
        <StatusBarComputer />
        {/* heph-work-mcp service health. Opens a top-anchored popover from this
            corner. */}
        <StatusBarMcp />
        {/* Web service (remote access): whether the desktop is reachable over
            HTTP right now, and how far. Local desktop only. */}
        <StatusBarWebService />
        <StatusBarAlerts />
      </div>
    </div>
  )
}
