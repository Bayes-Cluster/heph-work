"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Switch } from "@/components/ui/switch"
import type { useHephaestusAccount } from "@/hooks/use-hephaestus-account"

export function ClusterSettingsDialog({
  account,
  onClose,
  onCloseAutoFocus,
}: {
  account: ReturnType<typeof useHephaestusAccount>
  onClose: () => void
  onCloseAutoFocus: (event: Event) => void
}) {
  const t = useTranslations("Compute")
  const common = useTranslations("Tasks")
  const [draft, setDraft] = useState(
    () => account.connection?.config.auto_inject_mcp ?? false
  )
  const [saving, setSaving] = useState(false)
  const [failed, setFailed] = useState(false)

  async function save() {
    setSaving(true)
    setFailed(false)
    try {
      if (await account.setAutoInjectMcp(draft)) onClose()
      else setFailed(true)
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => !open && !saving && onClose()}>
      <DialogContent onCloseAutoFocus={onCloseAutoFocus}>
        <DialogHeader>
          <DialogTitle>{t("settingsTitle")}</DialogTitle>
          <DialogDescription>{t("settingsDescription")}</DialogDescription>
        </DialogHeader>
        <SettingCard>
          <SettingRow
            title={t("autoInjectMcp")}
            htmlFor="cluster-auto-inject-mcp"
            control={
              <Switch
                id="cluster-auto-inject-mcp"
                checked={draft}
                disabled={saving}
                onCheckedChange={setDraft}
              />
            }
          />
        </SettingCard>
        {failed && (
          <p role="alert" className="text-sm text-destructive">
            {account.error || t("settingsSaveError")}
          </p>
        )}
        <DialogFooter>
          <Button variant="ghost" onClick={onClose} disabled={saving}>
            {common("cancel")}
          </Button>
          <Button onClick={() => void save()} disabled={saving || account.busy}>
            {common("save")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
