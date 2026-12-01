"use client"

import { Settings2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import type { WorkbenchChromeActionsProps } from "@/components/workbench/workbench-content"
import { useHephaestusAccount } from "@/hooks/use-hephaestus-account"

export const OPEN_CLUSTER_SETTINGS_EVENT = "heph-work:open-cluster-settings"

export function ClusterChromeActions({
  buttonClassName,
  iconClassName,
}: WorkbenchChromeActionsProps) {
  const t = useTranslations("Compute")
  const { connection } = useHephaestusAccount()
  if (!connection?.config.enabled || !connection.signed_in) return null

  return (
    <Button
      variant="ghost"
      size="icon"
      className={buttonClassName}
      onClick={(event) =>
        window.dispatchEvent(
          new CustomEvent(OPEN_CLUSTER_SETTINGS_EVENT, {
            detail: event.currentTarget,
          })
        )
      }
      title={t("settingsTitle")}
      aria-label={t("settingsTitle")}
    >
      <Settings2 className={iconClassName} />
    </Button>
  )
}
