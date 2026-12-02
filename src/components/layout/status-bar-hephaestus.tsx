"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { ExternalLink, LogIn, LogOut, Server } from "lucide-react"
import { BillingStatus } from "@/components/compute/billing-status"
import {
  QuickActionsDialogs,
  QuickActionsItems,
  useQuickActions,
} from "@/components/layout/quick-actions-menu"
import { HephaestusLoginDialog } from "@/components/compute/hephaestus-login-dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useHephaestusAccount } from "@/hooks/use-hephaestus-account"
import { toErrorMessage } from "@/lib/app-error"
import { openUrl } from "@/lib/platform"

export function StatusBarHephaestus() {
  const t = useTranslations("Compute")
  const actions = useQuickActions()
  const account = useHephaestusAccount()
  const [loginOpen, setLoginOpen] = useState(false)
  const [consoleError, setConsoleError] = useState("")
  const { connection, busy, error } = account
  const config = connection?.config
  const signedIn = connection?.signed_in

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
            className="inline-flex size-8 shrink-0 items-center justify-center rounded-md hover:bg-accent hover:text-accent-foreground focus-visible:ring-2 focus-visible:ring-ring"
          >
            <Server className="size-4" aria-hidden="true" />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent side="top" className="w-64">
          {!signedIn && (
            <p className="px-3 py-2 text-sm font-medium">{t("signedOut")}</p>
          )}
          {signedIn && connection.billing && (
            <div className="px-3 py-2 text-xs">
              <BillingStatus billing={connection.billing} />
            </div>
          )}
          {!loginOpen && (error || consoleError) && (
            <p role="alert" className="px-3 text-xs text-destructive">
              {consoleError || error}
            </p>
          )}
          <DropdownMenuItem
            disabled={!config || busy}
            onSelect={(event) => {
              if (signedIn) {
                event.preventDefault()
                void account.logout()
              } else {
                setLoginOpen(true)
              }
            }}
          >
            {signedIn ? <LogOut /> : <LogIn />}
            {signedIn ? t("logout") : t("login")}
          </DropdownMenuItem>
          {signedIn && config && (
            <>
              <DropdownMenuItem onSelect={() => actions.setRoute("compute")}>
                <Server />
                {t("openCompute")}
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={(event) => {
                  event.preventDefault()
                  void openUrl(config.server_url).catch((err) =>
                    setConsoleError(toErrorMessage(err))
                  )
                }}
              >
                <ExternalLink />
                {t("openConsole")}
              </DropdownMenuItem>
            </>
          )}
          <DropdownMenuSeparator />
          <QuickActionsItems actions={actions} />
        </DropdownMenuContent>
      </DropdownMenu>
      <QuickActionsDialogs actions={actions} />
      {loginOpen && (
        <HephaestusLoginDialog
          account={account}
          onClose={() => setLoginOpen(false)}
        />
      )}
    </>
  )
}
