"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import {
  ExternalLink,
  FileText,
  Maximize2,
  Play,
  Plus,
  RefreshCw,
  Square,
  Trash2,
  X,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { Badge } from "@/components/ui/badge"
import { BrowserLink } from "@/components/ui/browser-link"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Switch } from "@/components/ui/switch"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"
import { useHephaestusAccount } from "@/hooks/use-hephaestus-account"
import { hephaestusApi } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type {
  HephaestusOverview,
  HephaestusQueue,
  HephaestusResource,
} from "@/lib/hephaestus"
import { openUrl } from "@/lib/platform"
import { BillingStatus } from "./billing-status"

const KINDS = ["jobs", "devpods", "workflows"] as const
type LogTarget = { kind: "jobs" | "workflows"; name: string }
type ResourceDialog =
  | { kind: "volume" }
  | { kind: "resize"; pod: HephaestusResource; flavors: string[] }

const REMOVE = {
  jobs: hephaestusApi.cancelJob,
  devpods: hephaestusApi.deleteDevpod,
  workflows: hephaestusApi.deleteWorkflow,
}

export function ComputePanelTitle() {
  const t = useTranslations("Folder.sidebar")
  return <WorkbenchPageTitle title={t("compute")} />
}

export function ComputePanel() {
  const t = useTranslations("Compute")
  const account = useHephaestusAccount()
  const { connection, authorizationUrl, busy, error } = account
  const [draftUrl, setDraftUrl] = useState<string>()

  if (!connection) {
    return (
      <div className="p-4 text-sm" role="status">
        {busy ? (
          t("loading")
        ) : (
          <div className="flex items-center gap-2">
            <span className="text-destructive">{error}</span>
            <Button
              variant="outline"
              size="sm"
              onClick={() => void account.refresh()}
            >
              {t("refresh")}
            </Button>
          </div>
        )}
      </div>
    )
  }

  const { config, signed_in: signedIn } = connection
  const serverUrl = draftUrl ?? config.server_url
  const needsConnect = !config.enabled || serverUrl.trim() !== config.server_url
  const editingDisabled = busy || !!authorizationUrl

  return (
    <div className="h-full min-h-0 overflow-y-auto">
      <div className="mx-auto flex max-w-5xl flex-col gap-3 p-3 sm:p-4">
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={async (event) => {
            event.preventDefault()
            if (!needsConnect || editingDisabled || !serverUrl.trim()) return
            if (
              await account.save({
                ...config,
                server_url: serverUrl.trim(),
                enabled: true,
              })
            ) {
              setDraftUrl(undefined)
            }
          }}
        >
          <Input
            aria-label={t("serverUrl")}
            className="w-full max-w-md sm:min-w-52 sm:flex-1"
            disabled={editingDisabled}
            placeholder={t("serverUrl")}
            type="url"
            value={serverUrl}
            onChange={(event) => setDraftUrl(event.target.value)}
          />
          {needsConnect ? (
            <Button
              size="sm"
              type="submit"
              disabled={editingDisabled || !serverUrl.trim()}
            >
              {t("connect")}
            </Button>
          ) : signedIn ? (
            <Button
              size="sm"
              type="button"
              variant="outline"
              disabled={busy}
              onClick={() => void account.logout()}
            >
              {t("logout")}
            </Button>
          ) : (
            <Button
              size="sm"
              type="button"
              disabled={editingDisabled}
              onClick={() => void account.login()}
            >
              {t("login")}
            </Button>
          )}
          {authorizationUrl && (
            <Button size="sm" variant="outline" asChild>
              <BrowserLink href={authorizationUrl}>
                <ExternalLink />
                {t("openLogin")}
              </BrowserLink>
            </Button>
          )}
          <label className="inline-flex items-center gap-2 text-xs">
            <Switch
              type="button"
              checked={config.auto_inject_mcp}
              disabled={editingDisabled}
              onCheckedChange={(autoInject) =>
                void account.save({ ...config, auto_inject_mcp: autoInject })
              }
            />
            {t("autoInjectMcp")}
          </label>
        </form>
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
        {config.enabled && signedIn && !needsConnect && (
          <ComputeOverview
            key={config.server_url}
            serverUrl={config.server_url}
          />
        )}
      </div>
    </div>
  )
}

function ComputeOverview({ serverUrl }: { serverUrl: string }) {
  const t = useTranslations("Compute")
  const [overview, setOverview] = useState<HephaestusOverview>()
  const [refreshing, setRefreshing] = useState(true)
  const [updating, setUpdating] = useState(false)
  const [error, setError] = useState("")
  const [logs, setLogs] = useState<LogTarget>()
  const [dialog, setDialog] = useState<ResourceDialog>()
  const request = useRef(0)

  const refresh = useCallback(async () => {
    const id = ++request.current
    setRefreshing(true)
    try {
      const result = await hephaestusApi.getOverview()
      if (id !== request.current) return
      setOverview(result)
      setError("")
    } catch (err) {
      if (id === request.current) setError(toErrorMessage(err))
    } finally {
      if (id === request.current) setRefreshing(false)
    }
  }, [])

  useEffect(() => {
    const timer = setTimeout(() => void refresh(), 0)
    return () => {
      clearTimeout(timer)
      request.current += 1
    }
  }, [refresh])

  useEffect(() => {
    if (refreshing || updating) return
    const timer = setTimeout(() => void refresh(), 15_000)
    return () => clearTimeout(timer)
  }, [refresh, refreshing, updating])

  async function mutate(action: () => Promise<unknown>) {
    setUpdating(true)
    setError("")
    try {
      await action()
      setDialog(undefined)
      await refresh()
    } catch (err) {
      setError(toErrorMessage(err))
    } finally {
      setUpdating(false)
    }
  }

  return (
    <>
      <div className="flex min-h-7 flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
        <span>
          {overview
            ? `${overview.me.username} · ${overview.me.namespace}`
            : refreshing && t("loading")}
        </span>
        <div className="flex items-center gap-2">
          {overview?.billing && <BillingStatus billing={overview.billing} />}
          <Button
            size="icon-sm"
            variant="ghost"
            disabled={refreshing || updating}
            aria-label={t("refresh")}
            title={t("refresh")}
            onClick={() => void refresh()}
          >
            <RefreshCw />
          </Button>
        </div>
      </div>
      {error && !dialog && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      {overview && (
        <>
          <div className="grid gap-2 border-y py-2 sm:grid-cols-2">
            <QueueSummary
              label={t("localQueue")}
              queue={overview.quota.local_queue}
            />
            <QueueSummary
              label={t("clusterQueue")}
              queue={overview.quota.cluster_queue}
            />
          </div>
          <Tabs defaultValue="jobs">
            <TabsList className="h-auto max-w-full flex-wrap">
              {KINDS.map((kind) => (
                <TabsTrigger key={kind} value={kind}>
                  {t(kind)}
                </TabsTrigger>
              ))}
              {overview.volumes && (
                <TabsTrigger value="volumes">{t("volumes")}</TabsTrigger>
              )}
              {overview.secrets && (
                <TabsTrigger value="secrets">{t("secrets")}</TabsTrigger>
              )}
            </TabsList>
            {KINDS.map((kind) => (
              <TabsContent value={kind} key={kind}>
                {overview[kind].length === 0 ? (
                  <p className="px-2 py-3 text-xs text-muted-foreground">
                    {t("empty")}
                  </p>
                ) : (
                  <ul className="divide-y border-y">
                    {overview[kind].map((resource) => {
                      const stopReason =
                        kind === "devpods" && resource.stop_reason
                      const status = stopReason
                        ? devpodStopLabel(stopReason)
                        : resource.status || resource.phase
                      const destructive =
                        kind === "jobs" ? t("cancelJob") : t("delete")
                      const RemoveIcon = kind === "jobs" ? X : Trash2
                      return (
                        <li
                          key={resource.name}
                          className="flex flex-wrap items-center gap-2 px-2 py-1.5"
                        >
                          <span
                            className="min-w-0 flex-1 truncate font-medium"
                            title={resource.name}
                          >
                            {resource.name}
                          </span>
                          {kind === "devpods" && resource.flavor && (
                            <span className="text-xs text-muted-foreground">
                              {resource.flavor}
                            </span>
                          )}
                          {status && (
                            <Badge
                              variant={
                                /^(failed|error)$/i.test(status)
                                  ? "destructive"
                                  : "secondary"
                              }
                            >
                              {status}
                            </Badge>
                          )}
                          {kind === "devpods" ? (
                            <DevpodActions
                              resource={resource}
                              serverUrl={serverUrl}
                              updating={updating}
                              onStartStop={(stopped) =>
                                void mutate(() =>
                                  stopped
                                    ? hephaestusApi.startDevpod(resource.name)
                                    : hephaestusApi.stopDevpod(resource.name)
                                )
                              }
                              onResize={() => {
                                setError("")
                                setDialog({
                                  kind: "resize",
                                  pod: resource,
                                  flavors: (overview.flavors ?? [])
                                    .filter((flavor) =>
                                      flavor.supported_kinds?.includes("devpod")
                                    )
                                    .map((flavor) => flavor.name),
                                })
                              }}
                              onError={setError}
                            />
                          ) : (
                            <Button
                              size="icon-sm"
                              variant="ghost"
                              aria-label={t("logs")}
                              title={t("logs")}
                              onClick={() =>
                                setLogs({ kind, name: resource.name })
                              }
                            >
                              <FileText />
                            </Button>
                          )}
                          <Button
                            size="icon-sm"
                            variant="ghost"
                            className="text-destructive"
                            disabled={updating}
                            aria-label={destructive}
                            title={destructive}
                            onClick={() =>
                              void mutate(() => REMOVE[kind](resource.name))
                            }
                          >
                            <RemoveIcon />
                          </Button>
                        </li>
                      )
                    })}
                  </ul>
                )}
              </TabsContent>
            ))}
            {overview.volumes && (
              <TabsContent value="volumes">
                <div className="flex justify-end pb-2">
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={updating}
                    onClick={() => {
                      setError("")
                      setDialog({ kind: "volume" })
                    }}
                  >
                    <Plus />
                    {t("createVolume")}
                  </Button>
                </div>
                <StorageList empty={!overview.volumes.length}>
                  {overview.volumes.map((volume) => (
                    <li
                      key={volume.name}
                      className="flex flex-wrap items-center gap-2 px-2 py-1.5"
                    >
                      <span
                        className="min-w-0 flex-1 truncate font-medium"
                        title={volume.name}
                      >
                        {volume.name}
                      </span>
                      <span className="text-xs text-muted-foreground">
                        {volume.storage_class}
                      </span>
                      <span className="text-xs text-muted-foreground">
                        {volume.size}
                      </span>
                      {volume.phase && (
                        <Badge variant="secondary">{volume.phase}</Badge>
                      )}
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        className="text-destructive"
                        disabled={updating}
                        aria-label={t("delete")}
                        title={t("delete")}
                        onClick={() =>
                          void mutate(() =>
                            hephaestusApi.deleteVolume(volume.name)
                          )
                        }
                      >
                        <Trash2 />
                      </Button>
                    </li>
                  ))}
                </StorageList>
              </TabsContent>
            )}
            {overview.secrets && (
              <TabsContent value="secrets">
                <StorageList empty={!overview.secrets.length}>
                  {overview.secrets.map((secret) => (
                    <li
                      key={secret.name}
                      className="flex flex-wrap items-center gap-2 px-2 py-1.5"
                    >
                      <span
                        className="min-w-0 flex-1 truncate font-medium"
                        title={secret.name}
                      >
                        {secret.name}
                      </span>
                      <span className="max-w-full break-words font-mono text-xs text-muted-foreground">
                        {secret.keys?.join(", ")}
                      </span>
                    </li>
                  ))}
                </StorageList>
              </TabsContent>
            )}
          </Tabs>
        </>
      )}
      {logs && <ComputeLogs target={logs} close={() => setLogs(undefined)} />}
      {dialog && (
        <ComputeResourceDialog
          dialog={dialog}
          updating={updating}
          error={error}
          close={() => {
            setDialog(undefined)
            setError("")
          }}
          mutate={mutate}
        />
      )}
    </>
  )

  function devpodStopLabel(reason: string) {
    return reason === "idle" || reason === "manual" || reason === "billing_hold"
      ? t(`devpodStopReason.${reason}`)
      : reason
  }
}

function QueueSummary({
  label,
  queue,
}: {
  label: string
  queue: HephaestusQueue
}) {
  const t = useTranslations("Compute")
  const flavors = new Set([
    ...Object.keys(queue.usage ?? {}),
    ...Object.keys(queue.nominal_quota ?? {}),
  ])
  return (
    <div className="min-w-0 rounded-lg bg-muted/50 px-2.5 py-2 text-xs">
      <div className="flex flex-wrap gap-x-2">
        <span className="font-medium">{label}</span>
        <span
          className="min-w-0 truncate text-muted-foreground"
          title={queue.name}
        >
          {queue.name}
        </span>
      </div>
      {(flavors.size ? [...flavors] : [""]).map((flavor) => {
        const usage = queue.usage?.[flavor] ?? {}
        const quota = queue.nominal_quota?.[flavor] ?? {}
        const gpu = [
          ...new Set([...Object.keys(usage), ...Object.keys(quota)]),
        ].filter((key) => key.includes("gpu"))
        return (
          <div
            key={flavor}
            className="mt-1 flex flex-wrap items-baseline gap-x-3 gap-y-1"
          >
            {flavors.size > 1 && <span className="font-medium">{flavor}</span>}
            {[
              { key: "cpu", label: t("cpu") },
              { key: "memory", label: t("memory") },
              ...(gpu.length ? gpu : ["gpu"]).map((key) => ({
                key,
                label: gpu.length > 1 ? key : t("gpu"),
              })),
            ].map(({ key, label }) => (
              <span
                key={key}
                title={key}
                className="inline-flex items-baseline gap-1"
              >
                <span className="text-muted-foreground">{label}</span>
                <span className="font-mono tabular-nums">
                  {quota[key] == null
                    ? (usage[key] ?? "–")
                    : `${usage[key] ?? "0"} / ${quota[key]}`}
                </span>
              </span>
            ))}
          </div>
        )
      })}
    </div>
  )
}

function StorageList({
  empty,
  children,
}: {
  empty: boolean
  children: React.ReactNode
}) {
  const t = useTranslations("Compute")
  return empty ? (
    <p className="px-2 py-3 text-xs text-muted-foreground">{t("empty")}</p>
  ) : (
    <ul className="divide-y border-y">{children}</ul>
  )
}

function DevpodActions({
  resource,
  serverUrl,
  updating,
  onStartStop,
  onResize,
  onError,
}: {
  resource: HephaestusResource
  serverUrl: string
  updating: boolean
  onStartStop: (stopped: boolean) => void
  onResize: () => void
  onError: (error: string) => void
}) {
  const t = useTranslations("Compute")
  const stopped =
    !!resource.stop_reason || resource.status?.toLowerCase() === "stopped"
  const supportsLifecycle = typeof resource.stop_reason === "string"
  const held = resource.stop_reason === "billing_hold"
  const startStopLabel = stopped ? t("startDevpod") : t("stopDevpod")
  const baseUrl = serverUrl.replace(/\/+$/, "")

  return (
    <>
      {(!stopped || resource.stop_reason === "idle") &&
        resource.ports?.map((entry) => {
          const port = typeof entry === "number" ? entry : entry.port
          if (!Number.isInteger(port) || port < 1 || port > 65535) return null
          const label =
            (typeof entry === "number" ? undefined : entry.name) || String(port)
          // The proxy needs a browser cookie independent of Codeg's ID token.
          const redirect = `/auth/app-redirect?${new URLSearchParams({
            devpod: resource.name,
            port: String(port),
          })}`
          const url = supportsLifecycle
            ? `${baseUrl}/auth/login?${new URLSearchParams({ next: redirect })}`
            : `${baseUrl}/api/v1/devpods/${encodeURIComponent(resource.name)}/proxy/${port}/`
          const action = t("openPort", { port: label })
          return (
            <Button
              key={port}
              size="sm"
              variant="ghost"
              aria-label={action}
              title={action}
              onClick={() =>
                void openUrl(url).catch((err) => onError(toErrorMessage(err)))
              }
            >
              <ExternalLink />
              {label}
            </Button>
          )
        })}
      {supportsLifecycle && (
        <>
          <Button
            size="icon-sm"
            variant="ghost"
            disabled={updating || held}
            aria-label={startStopLabel}
            title={startStopLabel}
            onClick={() => onStartStop(stopped)}
          >
            {stopped ? <Play /> : <Square />}
          </Button>
          <Button
            size="icon-sm"
            variant="ghost"
            disabled={updating || held}
            aria-label={t("resizeDevpod")}
            title={t("resizeDevpod")}
            onClick={onResize}
          >
            <Maximize2 />
          </Button>
        </>
      )}
    </>
  )
}

function ComputeResourceDialog({
  dialog,
  updating,
  error,
  close,
  mutate,
}: {
  dialog: ResourceDialog
  updating: boolean
  error: string
  close: () => void
  mutate: (action: () => Promise<unknown>) => Promise<void>
}) {
  const t = useTranslations("Compute")
  const title = dialog.kind === "volume" ? t("createVolume") : t("resizeDevpod")
  const choices =
    dialog.kind === "resize"
      ? dialog.flavors.filter((flavor) => flavor !== dialog.pod.flavor)
      : []
  const [name, setName] = useState("")
  const [size, setSize] = useState("")
  const [flavor, setFlavor] = useState(choices[0] ?? "")

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !updating) close()
      }}
    >
      <DialogContent aria-describedby={undefined}>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
        </DialogHeader>
        <form
          className="grid gap-3"
          onSubmit={(event) => {
            event.preventDefault()
            if (updating) return
            if (dialog.kind === "volume" && name.trim() && size.trim()) {
              void mutate(() =>
                hephaestusApi.createVolume({
                  name: name.trim(),
                  size: size.trim(),
                })
              )
            } else if (
              dialog.kind === "resize" &&
              flavor.trim() &&
              flavor.trim() !== dialog.pod.flavor
            ) {
              void mutate(() =>
                hephaestusApi.resizeDevpod(dialog.pod.name, flavor.trim())
              )
            }
          }}
        >
          {dialog.kind === "volume" ? (
            <>
              <label className="grid gap-1.5 text-sm">
                {t("volumeName")}
                <Input
                  required
                  value={name}
                  onChange={(event) => setName(event.target.value)}
                />
              </label>
              <label className="grid gap-1.5 text-sm">
                {t("volumeSize")}
                <Input
                  required
                  placeholder="10Gi"
                  value={size}
                  onChange={(event) => setSize(event.target.value)}
                />
              </label>
            </>
          ) : (
            <label className="grid gap-1.5 text-sm">
              {t("flavor")}
              {choices.length ? (
                <select
                  className="border-input h-9 rounded-lg border bg-transparent px-2"
                  value={flavor}
                  onChange={(event) => setFlavor(event.target.value)}
                >
                  {choices.map((choice) => (
                    <option value={choice} key={choice}>
                      {choice}
                    </option>
                  ))}
                </select>
              ) : (
                <Input
                  required
                  value={flavor}
                  onChange={(event) => setFlavor(event.target.value)}
                />
              )}
            </label>
          )}
          {error && (
            <p role="alert" className="text-sm text-destructive">
              {error}
            </p>
          )}
          <Button
            className="justify-self-end"
            type="submit"
            disabled={updating}
          >
            {title}
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  )
}

function ComputeLogs({
  target,
  close,
}: {
  target: LogTarget
  close: () => void
}) {
  const t = useTranslations("Compute")
  const [output, setOutput] = useState<string>()
  const [error, setError] = useState("")
  useEffect(() => {
    let active = true
    const load =
      target.kind === "jobs"
        ? hephaestusApi.getJobLogs
        : hephaestusApi.getWorkflowLogs
    void load(target.name).then(
      (value) => {
        if (active) setOutput(value)
      },
      (err: unknown) => {
        if (active) setError(toErrorMessage(err))
      }
    )
    return () => {
      active = false
    }
  }, [target])
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close()
      }}
    >
      <DialogContent className="sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t("logs")}</DialogTitle>
          <DialogDescription>{target.name}</DialogDescription>
        </DialogHeader>
        {error ? (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        ) : (
          <pre
            className="max-h-[60vh] overflow-auto rounded-md bg-muted p-3 text-xs"
            dir="ltr"
          >
            {output === undefined ? t("loading") : output || t("noLogs")}
          </pre>
        )}
      </DialogContent>
    </Dialog>
  )
}
