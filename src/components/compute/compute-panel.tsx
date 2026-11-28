"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { ExternalLink, FileText, RefreshCw, Trash2, X } from "lucide-react"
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
import { toErrorMessage } from "@/lib/app-error"
import {
  hephaestusApi,
  type HephaestusConfigState,
  type HephaestusOverview,
  type HephaestusQueue,
  type HephaestusResource,
} from "@/lib/hephaestus"
import { isDesktop, openUrl } from "@/lib/platform"

const KINDS = ["jobs", "devpods", "workflows"] as const
type Kind = (typeof KINDS)[number]
type LogTarget = { kind: "jobs" | "workflows"; name: string }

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
  const [connection, setConnection] = useState<HephaestusConfigState>()
  const [draftUrl, setDraftUrl] = useState<string>()
  const [authorizationUrl, setAuthorizationUrl] = useState<string>()
  const [busy, setBusy] = useState(true)
  const [error, setError] = useState("")

  const load = useCallback(async () => {
    try {
      setConnection(await hephaestusApi.getConfig())
      setError("")
    } catch (err) {
      setError(toErrorMessage(err))
    } finally {
      setBusy(false)
    }
  }, [])

  useEffect(() => {
    const timer = setTimeout(() => void load(), 0)
    return () => clearTimeout(timer)
  }, [load])

  const loginExpired = t("loginExpired")
  useEffect(() => {
    if (!authorizationUrl) return
    const deadline = Date.now() + 300_000
    let active = true
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      try {
        const status = await hephaestusApi.getConfig()
        if (!active) return
        if (status.signed_in) {
          setConnection(status)
          setAuthorizationUrl(undefined)
          setError("")
          return
        }
      } catch {
        // Keep polling through transient failures until the login expires.
      }
      if (!active) return
      if (Date.now() >= deadline) {
        setAuthorizationUrl(undefined)
        setError(loginExpired)
      } else {
        timer = setTimeout(poll, 2_000)
      }
    }
    timer = setTimeout(poll, 2_000)
    return () => {
      active = false
      clearTimeout(timer)
    }
  }, [authorizationUrl, loginExpired])

  async function update(action: () => Promise<void>) {
    setBusy(true)
    setError("")
    try {
      await action()
    } catch (err) {
      setError(toErrorMessage(err))
    } finally {
      setBusy(false)
    }
  }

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
              onClick={() => void update(load)}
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
          onSubmit={(event) => {
            event.preventDefault()
            if (!needsConnect || editingDisabled || !serverUrl.trim()) return
            void update(async () => {
              const status = await hephaestusApi.setConfig({
                ...config,
                server_url: serverUrl.trim(),
                enabled: true,
              })
              setConnection(status)
              setDraftUrl(undefined)
            })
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
              onClick={() =>
                void update(async () => {
                  await hephaestusApi.logout()
                  setConnection({ config, signed_in: false })
                })
              }
            >
              {t("logout")}
            </Button>
          ) : (
            <Button
              size="sm"
              type="button"
              disabled={editingDisabled}
              onClick={() =>
                void update(async () => {
                  const { authorization_url: url } = await hephaestusApi.login()
                  setAuthorizationUrl(url)
                  if (isDesktop()) await openUrl(url)
                })
              }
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
                void update(async () => {
                  setConnection(
                    await hephaestusApi.setConfig({
                      ...config,
                      auto_inject_mcp: autoInject,
                    })
                  )
                })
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
  const [removing, setRemoving] = useState(false)
  const [error, setError] = useState("")
  const [logs, setLogs] = useState<LogTarget>()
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
    if (refreshing || removing) return
    const timer = setTimeout(() => void refresh(), 15_000)
    return () => clearTimeout(timer)
  }, [refresh, refreshing, removing])

  async function remove(kind: Kind, name: string) {
    setRemoving(true)
    setError("")
    try {
      await REMOVE[kind](name)
      await refresh()
    } catch (err) {
      setError(toErrorMessage(err))
    } finally {
      setRemoving(false)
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
        <Button
          size="icon-sm"
          variant="ghost"
          disabled={refreshing || removing}
          aria-label={t("refresh")}
          title={t("refresh")}
          onClick={() => void refresh()}
        >
          <RefreshCw />
        </Button>
      </div>
      {error && (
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
            <TabsList>
              {KINDS.map((kind) => (
                <TabsTrigger key={kind} value={kind}>
                  {t(kind)}
                </TabsTrigger>
              ))}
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
                      const status = resource.status || resource.phase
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
                            <DevpodLinks
                              resource={resource}
                              serverUrl={serverUrl}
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
                            disabled={removing}
                            aria-label={destructive}
                            title={destructive}
                            onClick={() => void remove(kind, resource.name)}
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
          </Tabs>
        </>
      )}
      {logs && <ComputeLogs target={logs} close={() => setLogs(undefined)} />}
    </>
  )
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

function DevpodLinks({
  resource,
  serverUrl,
  onError,
}: {
  resource: HephaestusResource
  serverUrl: string
  onError: (error: string) => void
}) {
  const t = useTranslations("Compute")
  return resource.ports?.map((entry) => {
    const port = typeof entry === "number" ? entry : entry.port
    if (!Number.isInteger(port) || port < 1 || port > 65535) return null
    const label =
      (typeof entry === "number" ? undefined : entry.name) || String(port)
    const url = `${serverUrl.replace(/\/+$/, "")}/api/v1/devpods/${encodeURIComponent(resource.name)}/proxy/${port}/`
    return (
      <Button
        key={port}
        size="sm"
        variant="ghost"
        title={t("openPort", { port: label })}
        onClick={() =>
          void openUrl(url).catch((err) => onError(toErrorMessage(err)))
        }
      >
        <ExternalLink />
        {label}
      </Button>
    )
  })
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
