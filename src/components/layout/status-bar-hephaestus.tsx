"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { ExternalLink, LogIn, LogOut, Server, Settings } from "lucide-react"
import { BillingStatus } from "@/components/compute/billing-status"
import {
  QuickActionsDialogs,
  QuickActionsItems,
  useQuickActions,
} from "@/components/layout/quick-actions-menu"
import { BrowserLink } from "@/components/ui/browser-link"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Input } from "@/components/ui/input"
import { useHephaestusAccount } from "@/hooks/use-hephaestus-account"
import { toErrorMessage } from "@/lib/app-error"
import { openUrl } from "@/lib/platform"
import { cn } from "@/lib/utils"

export function StatusBarHephaestus({
  compact = false,
}: {
  compact?: boolean
}) {
  const t = useTranslations("Compute")
  const actions = useQuickActions()
  const account = useHephaestusAccount()
  const [serverDraft, setServerDraft] = useState<string>()
  const [consoleError, setConsoleError] = useState("")
  const { connection, authorizationUrl, busy, error } = account
  const config = connection?.config
  const signedIn = connection?.signed_in
  const server = config?.server_url
  const label = signedIn ? connection.username || t("signedIn") : t("signedOut")

  return (
    <>
      <DropdownMenu
        onOpenChange={(open) => {
          if (open) {
            setConsoleError("")
            void account.refresh()
          }
        }}
      >
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            aria-label={t("account")}
            title={t("account")}
            className="inline-flex h-6 min-w-0 items-center rounded-md hover:bg-accent hover:text-accent-foreground focus-visible:ring-2 focus-visible:ring-ring"
          >
            <span className="grid size-6 shrink-0 place-items-center">
              <Server
                aria-hidden="true"
                className={cn("size-3.5", signedIn && "text-primary")}
              />
            </span>
            {!compact && (
              <span className="max-w-24 truncate pe-1.5">
                {connection?.username || "Hephaestus"}
              </span>
            )}
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent side="top" className="w-64">
          <div className="grid gap-0.5 px-3 py-2">
            <p className="text-sm font-medium">{t("account")}</p>
            <p className="truncate text-xs text-muted-foreground">
              {connection ? label : busy ? t("loading") : t("unavailable")}
            </p>
            {server && (
              <p
                className="truncate text-xs text-muted-foreground"
                title={server}
              >
                {server}
              </p>
            )}
            {connection?.billing && signedIn && (
              <p className="text-xs">
                <BillingStatus billing={connection.billing} />
              </p>
            )}
            {(error || consoleError) && serverDraft === undefined && (
              <p role="alert" className="text-xs text-destructive">
                {consoleError || error}
              </p>
            )}
          </div>
          <DropdownMenuSeparator />
          {config && (
            <DropdownMenuItem
              disabled={!config.enabled || busy || !!authorizationUrl}
              onSelect={(event) => {
                event.preventDefault()
                void (signedIn ? account.logout() : account.login())
              }}
            >
              {signedIn ? <LogOut /> : <LogIn />}
              {signedIn ? t("logout") : t("login")}
            </DropdownMenuItem>
          )}
          {authorizationUrl && (
            <DropdownMenuItem asChild>
              <BrowserLink href={authorizationUrl}>
                <ExternalLink />
                {t("openLogin")}
              </BrowserLink>
            </DropdownMenuItem>
          )}
          <DropdownMenuItem
            disabled={!config || busy || !!authorizationUrl}
            onSelect={() => setServerDraft(server ?? "")}
          >
            <Settings />
            {t("configureServer")}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => actions.setRoute("compute")}>
            <Server />
            {t("openCompute")}
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={!server}
            onSelect={(event) => {
              event.preventDefault()
              if (server)
                void openUrl(server).catch((err) =>
                  setConsoleError(toErrorMessage(err))
                )
            }}
          >
            <ExternalLink />
            {t("openConsole")}
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <QuickActionsItems actions={actions} showCompute={false} />
        </DropdownMenuContent>
      </DropdownMenu>
      <QuickActionsDialogs actions={actions} />
      <Dialog
        open={serverDraft !== undefined}
        onOpenChange={(open) => {
          if (!open) setServerDraft(undefined)
        }}
      >
        <DialogContent aria-describedby={undefined}>
          <DialogHeader>
            <DialogTitle>{t("configureServer")}</DialogTitle>
          </DialogHeader>
          <form
            className="grid gap-3"
            onSubmit={async (event) => {
              event.preventDefault()
              const url = serverDraft?.trim()
              if (!config || !url || busy) return
              if (
                await account.save({
                  ...config,
                  server_url: url,
                  enabled: true,
                })
              ) {
                setServerDraft(undefined)
              }
            }}
          >
            <Input
              aria-label={t("serverUrl")}
              placeholder={t("serverUrl")}
              type="url"
              required
              value={serverDraft ?? ""}
              onChange={(event) => setServerDraft(event.target.value)}
            />
            {error && (
              <p role="alert" className="text-sm text-destructive">
                {error}
              </p>
            )}
            <Button className="justify-self-end" type="submit" disabled={busy}>
              {t("connect")}
            </Button>
          </form>
        </DialogContent>
      </Dialog>
    </>
  )
}
