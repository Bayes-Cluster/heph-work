"use client"

import { useMemo, useState } from "react"
import { createAvatar } from "@dicebear/core"
import * as notionists from "@dicebear/notionists"
import { useTranslations } from "next-intl"
import { ExternalLink, LogIn, LogOut, Server } from "lucide-react"
import { BillingStatus } from "@/components/compute/billing-status"
import {
  QuickActionsDialogs,
  QuickActionsItems,
  useQuickActions,
} from "@/components/layout/quick-actions-menu"
import Image from "next/image"
import { HephaestusLoginDialog } from "@/components/compute/hephaestus-login-dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Switch } from "@/components/ui/switch"
import { useHephaestusAccount } from "@/hooks/use-hephaestus-account"
import { toErrorMessage } from "@/lib/app-error"
import { DEFAULT_HEPHAESTUS_AVATAR } from "@/lib/hephaestus"
import { openUrl } from "@/lib/platform"

export function StatusBarHephaestus({
  compact = false,
}: {
  compact?: boolean
}) {
  const t = useTranslations("Compute")
  const actions = useQuickActions()
  const account = useHephaestusAccount()
  const [loginOpen, setLoginOpen] = useState(false)
  const [consoleError, setConsoleError] = useState("")
  const { connection, busy, error } = account
  const config = connection?.config
  const signedIn = connection?.signed_in
  const label = signedIn ? connection.username || t("signedIn") : t("signedOut")
  const savedUrl =
    signedIn && connection.avatar_source === "gravatar"
      ? connection.avatar_data_url
      : undefined
  const seed =
    signedIn && connection.avatar_source === "notionists"
      ? connection.avatar_seed?.trim()
      : undefined
  const avatarUrl = useMemo(() => {
    if (savedUrl) return savedUrl
    if (!seed) return DEFAULT_HEPHAESTUS_AVATAR
    return createAvatar(notionists, {
      seed,
      backgroundColor: ["f4f4f5"],
    }).toDataUri()
  }, [savedUrl, seed])
  const avatarKey = JSON.stringify([
    config?.server_url,
    signedIn,
    connection?.username,
    connection?.avatar_url,
    avatarUrl,
  ])
  const [avatarLoad, setAvatarLoad] = useState({
    key: avatarKey,
    failed: false,
  })
  if (avatarLoad.key !== avatarKey) {
    setAvatarLoad({ key: avatarKey, failed: false })
  }
  const displayedAvatar = avatarLoad.failed
    ? DEFAULT_HEPHAESTUS_AVATAR
    : avatarUrl
  const avatar = (
    <Image
      key={avatarKey}
      alt=""
      src={displayedAvatar}
      onError={
        displayedAvatar !== DEFAULT_HEPHAESTUS_AVATAR
          ? () => setAvatarLoad({ key: avatarKey, failed: true })
          : undefined
      }
      width={32}
      height={32}
      unoptimized
      className="size-8 shrink-0 rounded-full object-cover"
      referrerPolicy="no-referrer"
    />
  )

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
            className="inline-flex h-8 min-w-0 items-center gap-1 rounded-md hover:bg-accent hover:text-accent-foreground focus-visible:ring-2 focus-visible:ring-ring"
          >
            {avatar}
            {signedIn && (
              <span
                className={
                  compact
                    ? "max-w-16 truncate pe-1.5"
                    : "max-w-24 truncate pe-1.5"
                }
              >
                {label}
              </span>
            )}
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent side="top" className="w-64">
          <div className="flex items-center gap-2 px-3 py-2">
            {avatar}
            <div className="min-w-0">
              <p className="truncate text-sm font-medium">{label}</p>
              {signedIn && connection.billing && (
                <div className="text-xs">
                  <BillingStatus billing={connection.billing} />
                </div>
              )}
            </div>
          </div>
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
              <label className="flex items-center gap-2 px-2 py-1.5 text-sm">
                <Switch
                  checked={config.auto_inject_mcp}
                  disabled={busy}
                  onCheckedChange={(checked) =>
                    void account.save({ ...config, auto_inject_mcp: checked })
                  }
                />
                {t("autoInjectMcp")}
              </label>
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
