"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { useHephaestusAccount } from "@/hooks/use-hephaestus-account"

export function HephaestusLoginDialog({
  account,
  onClose,
}: {
  account: ReturnType<typeof useHephaestusAccount>
  onClose: () => void
}) {
  const t = useTranslations("Compute")
  const config = account.connection?.config
  const [url, setUrl] = useState(config?.server_url ?? "")
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !account.busy) onClose()
      }}
    >
      <DialogContent
        aria-describedby={undefined}
        showCloseButton={!account.busy}
      >
        <DialogHeader>
          <DialogTitle>{t("login")}</DialogTitle>
        </DialogHeader>
        <form
          className="grid gap-3"
          onSubmit={async (event) => {
            event.preventDefault()
            if (!config || account.busy || !url.trim()) return
            if (
              await account.connect({
                ...config,
                server_url: url.trim(),
                enabled: true,
              })
            )
              onClose()
          }}
        >
          <label className="grid gap-2 text-sm">
            {t("serverUrl")}
            <Input
              type="url"
              required
              value={url}
              disabled={account.busy}
              onChange={(event) => setUrl(event.target.value)}
            />
          </label>
          {account.error && (
            <p role="alert" className="text-sm text-destructive">
              {account.error}
            </p>
          )}
          <Button
            className="justify-self-end"
            type="submit"
            disabled={!config || account.busy}
          >
            {t("connect")}
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  )
}
