"use client"

/**
 * Collaboration settings: the two panels that decide how much of Heph Work an
 * agent may reach beyond its own conversation.
 *
 *   * "Multi-Agent Collaboration" — whether an agent may hand a sub-task to
 *     another agent at all, how deep the chain may go, and what each agent is
 *     spawned with (`delegation-settings.tsx`). The assistants @ hands work to
 *     are the owner's assistants, on the sidebar; a row there opens them.
 *   * "In-conversation tools" — the tool groups heph-work-mcp injects when an
 *     agent starts: feedback, ask-user-question, session info, Computer Use
 *     and the create-from-chat writers
 *     (`agent-tools-settings.tsx`). Computer use's own settings — the driver,
 *     permissions, sharing — have a page of their own
 *     (`computer-use-settings.tsx`).
 *
 */

import { useTranslations } from "next-intl"

import { ScrollArea } from "@/components/ui/scroll-area"
import { DelegationSettingsSection } from "@/components/settings/delegation-settings"
import { AgentToolsSettingsSection } from "@/components/settings/agent-tools-settings"

export function CollaborationSettings() {
  const t = useTranslations("CollaborationSettings")

  return (
    <ScrollArea className="h-full">
      <div className="w-full space-y-4 p-3 md:p-4">
        <section className="space-y-1">
          <h1 className="text-sm font-semibold">{t("sectionTitle")}</h1>
          <p className="text-xs text-muted-foreground">
            {t("sectionDescription")}
          </p>
        </section>

        <DelegationSettingsSection />

        <AgentToolsSettingsSection />
      </div>
    </ScrollArea>
  )
}
