"use client"

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react"
import Image from "next/image"
import { createAvatar } from "@dicebear/core"
import * as notionists from "@dicebear/notionists"
import {
  ExternalLink,
  FileText,
  Maximize2,
  Play,
  Plus,
  RefreshCw,
  Square,
  Terminal,
  Trash2,
  X,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { ThinkingOrb } from "thinking-orbs"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"
import { useOptionalTerminalContext } from "@/contexts/terminal-context"
import {
  getHephaestusVerification,
  isCurrentHephaestusSession,
  useHephaestusAccount,
} from "@/hooks/use-hephaestus-account"
import { OPEN_CLUSTER_SETTINGS_EVENT } from "./cluster-chrome-actions"
import { ClusterSettingsDialog } from "./cluster-settings-dialog"
import { hephaestusApi } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { DEFAULT_HEPHAESTUS_AVATAR } from "@/lib/hephaestus"
import type {
  HephaestusConfigState,
  HephaestusQueue,
  HephaestusResource,
} from "@/lib/hephaestus"
import { openUrl } from "@/lib/platform"
import { BillingStatus } from "./billing-status"
import { HephaestusLoginDialog } from "./hephaestus-login-dialog"

const KINDS = ["jobs", "devpods", "workflows"] as const
type LogTarget = { kind: "jobs" | "workflows"; name: string }
type ResourceDialog =
  | { kind: "volume" }
  | {
      kind: "resize"
      pod: HephaestusResource
      flavors?: string[] | null
      error?: string
    }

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
  const { connection, resourceSession, busy, error, refresh } = account
  const [loginOpen, setLoginOpen] = useState(false)
  const [initialCheckDone, setInitialCheckDone] = useState(false)
  const [settingsTrigger, setSettingsTrigger] =
    useState<HTMLButtonElement | null>(null)
  const signInButton = useRef<HTMLButtonElement>(null)
  const showResources = !!(connection?.config.enabled && connection.signed_in)
  if (!showResources && settingsTrigger) setSettingsTrigger(null)

  useEffect(() => {
    if (!initialCheckDone || !showResources) return
    const open = (event: Event) => {
      if (
        event instanceof CustomEvent &&
        event.detail instanceof HTMLButtonElement
      ) {
        setSettingsTrigger(event.detail)
      }
    }
    window.addEventListener(OPEN_CLUSTER_SETTINGS_EVENT, open)
    return () => window.removeEventListener(OPEN_CLUSTER_SETTINGS_EVENT, open)
  }, [initialCheckDone, showResources])

  useLayoutEffect(() => {
    let active = true
    const revalidate = () => void refresh()
    void refresh().then(() => {
      if (active) setInitialCheckDone(true)
    })
    window.addEventListener("focus", revalidate)
    return () => {
      active = false
      window.removeEventListener("focus", revalidate)
    }
  }, [refresh])

  if (!connection) {
    return busy ? (
      <div className="flex h-full">
        <ClusterLoading />
      </div>
    ) : (
      <div className="p-4 text-sm" role="status">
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
      </div>
    )
  }

  return (
    <div className="h-full min-h-0 overflow-y-auto">
      <div className="mx-auto flex min-h-full max-w-5xl flex-col gap-3 p-3 sm:p-4">
        {!showResources && (
          <div className="m-auto flex flex-col items-center gap-3 text-center">
            <Image
              alt=""
              src={DEFAULT_HEPHAESTUS_AVATAR}
              width={64}
              height={64}
              unoptimized
              className="rounded-full"
            />
            <p className="text-sm font-medium">{t("signInPrompt")}</p>
            <Button
              ref={signInButton}
              size="sm"
              disabled={busy}
              onClick={() => setLoginOpen(true)}
            >
              {t("login")}
            </Button>
          </div>
        )}
        {loginOpen && (
          <HephaestusLoginDialog
            account={account}
            onClose={() => setLoginOpen(false)}
          />
        )}
        {showResources && settingsTrigger && (
          <ClusterSettingsDialog
            account={account}
            onClose={() => setSettingsTrigger(null)}
            onCloseAutoFocus={(event) => {
              const target = settingsTrigger.isConnected
                ? settingsTrigger
                : signInButton.current
              if (!target?.isConnected || target.disabled) return
              target.focus()
              if (document.activeElement === target) event.preventDefault()
            }}
          />
        )}
        {showResources && resourceSession && (
          <ComputeOverview
            key={getResourceCache(resourceSession).id}
            session={resourceSession}
            connection={connection}
            verified={initialCheckDone && !busy}
          />
        )}
      </div>
    </div>
  )
}

const LOAD = {
  quota: hephaestusApi.getQuota,
  jobs: hephaestusApi.listJobs,
  devpods: hephaestusApi.listDevpods,
  workflows: hephaestusApi.listWorkflows,
  volumes: hephaestusApi.listVolumes,
  secrets: hephaestusApi.listSecrets,
}

type Resource = keyof typeof LOAD
type RequestState<T> = { data?: T; pending: boolean; error?: string }
type Resources = {
  [K in Resource]?: RequestState<Awaited<ReturnType<(typeof LOAD)[K]>>>
}
const TABS = [...KINDS, "volumes", "secrets"] as const
const RESOURCES = ["quota", ...TABS] as const
const resourceCaches = new WeakMap<
  object,
  {
    id: number
    results: Resources
    dirty: Set<Resource>
    flush?: () => void
  }
>()
let nextCacheId = 0

function getResourceCache(session: object) {
  let cache = resourceCaches.get(session)
  if (!cache) {
    cache = { id: ++nextCacheId, results: {}, dirty: new Set() }
    resourceCaches.set(session, cache)
  }
  return cache
}

function ComputeOverview({
  session,
  connection,
  verified,
}: {
  session: object
  connection: HephaestusConfigState
  verified: boolean
}) {
  const t = useTranslations("Compute")
  const serverUrl = connection.config.server_url
  const cache = getResourceCache(session)
  const [resources, setResources] = useState<Resources>(() => cache.results)
  const [updating, setUpdating] = useState(false)
  const [error, setError] = useState("")
  const [logs, setLogs] = useState<LogTarget>()
  const [dialog, setDialog] = useState<ResourceDialog>()
  const requests = useRef(new Map<Resource, symbol>())
  const canRequest = useRef(false)
  const started = useRef(false)
  const inFlight = useRef(0)
  const pollAt = useRef<number | undefined>(undefined)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const onIdle = useRef<(() => void) | undefined>(undefined)
  useLayoutEffect(() => {
    canRequest.current = verified
    return () => {
      canRequest.current = false
    }
  }, [verified])

  const refresh = useCallback(
    async (kind: Resource, replace = false) => {
      const verification = getHephaestusVerification(session)
      if (!canRequest.current || verification === undefined) return
      if (!replace && requests.current.has(kind)) return
      clearTimeout(timer.current)
      inFlight.current++
      const id = Symbol()
      requests.current.set(kind, id)
      setResources((current) => ({
        ...current,
        [kind]: { ...current[kind], pending: true },
      }))
      const accept = () =>
        requests.current.get(kind) === id &&
        canRequest.current &&
        getHephaestusVerification(session) === verification
      const settle = (
        result: RequestState<Awaited<ReturnType<(typeof LOAD)[Resource]>>>
      ) => {
        cache.results = { ...cache.results, [kind]: result }
        setResources((current) => ({ ...current, [kind]: result }))
      }
      try {
        const data = await LOAD[kind]()
        if (accept()) settle({ data, pending: false })
      } catch (err) {
        if (accept()) {
          settle({
            data: cache.results[kind]?.data,
            error: toErrorMessage(err),
            pending: false,
          })
        }
      } finally {
        if (requests.current.get(kind) === id) {
          const accepted = accept()
          requests.current.delete(kind)
          if (accepted) {
            cache.dirty.delete(kind)
          } else {
            setResources((current) => ({
              ...current,
              [kind]: cache.results[kind],
            }))
            // The first Jobs response unblocks the Cluster content. Retry it
            // after revalidation even if other resource requests are pending.
            if (kind === "jobs" && !cache.results.jobs) {
              cache.dirty.add(kind)
              cache.flush?.()
            }
          }
        }
        if (--inFlight.current === 0) {
          pollAt.current = Date.now() + 15_000
          onIdle.current?.()
        }
      }
    },
    [cache, session]
  )

  useLayoutEffect(() => {
    const active = requests.current
    return () => {
      active.clear()
      started.current = false
      clearTimeout(timer.current)
      onIdle.current = undefined
      pollAt.current = undefined
    }
  }, [])

  useLayoutEffect(() => {
    if (!verified) return
    const load = () => RESOURCES.forEach((kind) => void refresh(kind))
    const schedule = () => {
      clearTimeout(timer.current)
      if (
        inFlight.current !== 0 ||
        getHephaestusVerification(session) === undefined
      )
        return
      const remaining = (pollAt.current ?? Date.now()) - Date.now()
      if (remaining <= 0) load()
      else timer.current = setTimeout(load, remaining)
    }
    const flush = () => {
      if (getHephaestusVerification(session) === undefined) return
      for (const kind of cache.dirty) {
        void refresh(kind, true)
      }
    }
    onIdle.current = () => {
      if (cache.dirty.size) flush()
      else schedule()
    }
    cache.flush = flush
    if (
      !started.current ||
      (inFlight.current === 0 && (pollAt.current ?? Infinity) <= Date.now())
    ) {
      started.current = true
      load()
    } else if (cache.dirty.size) {
      flush()
    } else {
      schedule()
    }
    return () => {
      clearTimeout(timer.current)
      onIdle.current = undefined
      delete cache.flush
    }
  }, [cache, refresh, session, verified])

  async function openResize(pod: HephaestusResource) {
    if (!canRequest.current) return
    setError("")
    const target: ResourceDialog = { kind: "resize", pod }
    setDialog(target)
    try {
      const flavors = await hephaestusApi.listFlavors()
      const choices =
        flavors
          ?.filter((flavor) => flavor.supported_kinds?.includes("devpod"))
          .map((flavor) => flavor.name) ?? null
      setDialog((current) =>
        current === target ? { ...target, flavors: choices } : current
      )
    } catch (err) {
      setDialog((current) =>
        current === target
          ? { ...target, flavors: null, error: toErrorMessage(err) }
          : current
      )
    }
  }

  async function mutate(kind: Resource, action: () => Promise<unknown>) {
    if (!canRequest.current) return
    setUpdating(true)
    setError("")
    try {
      await action()
      setDialog(undefined)
      if (isCurrentHephaestusSession(session)) {
        cache.dirty.add(kind)
        cache.flush?.()
      }
    } catch (err) {
      setError(toErrorMessage(err))
    } finally {
      setUpdating(false)
    }
  }

  if (isResourceLoading(resources.jobs)) return <ClusterLoading />

  const avatar =
    connection.avatar_data_url ||
    (connection.avatar_source === "notionists" && connection.avatar_seed
      ? createAvatar(notionists, {
          seed: connection.avatar_seed.trim(),
          backgroundColor: ["f4f4f5"],
        }).toDataUri()
      : DEFAULT_HEPHAESTUS_AVATAR)

  return (
    <>
      <div className="flex min-h-7 flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
        <div className="flex items-center gap-2">
          <Image
            alt=""
            src={avatar}
            width={24}
            height={24}
            unoptimized
            className="rounded-full"
          />
          <span>{connection.username || t("signedIn")}</span>
        </div>
        <div className="flex items-center gap-2">
          {connection.billing && <BillingStatus billing={connection.billing} />}
          <Button
            size="icon-sm"
            variant="ghost"
            disabled={!verified}
            aria-busy={RESOURCES.some((kind) => resources[kind]?.pending)}
            aria-label={t("refresh")}
            title={t("refresh")}
            onClick={() =>
              RESOURCES.forEach((kind) => void refresh(kind, true))
            }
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
      <div className="grid gap-2 border-y py-2 sm:grid-cols-2">
        <QueueSummary
          label={t("localQueue")}
          queue={resources.quota?.data?.local_queue}
          state={resources.quota}
        />
        <QueueSummary
          label={t("clusterQueue")}
          queue={resources.quota?.data?.cluster_queue}
          state={resources.quota}
        />
      </div>
      <Tabs defaultValue="jobs" className="flex-1">
        <TabsList className="h-auto max-w-full flex-wrap">
          {TABS.map((kind) => (
            <TabsTrigger key={kind} value={kind}>
              {t(kind)}
            </TabsTrigger>
          ))}
        </TabsList>
        {KINDS.map((kind) => (
          <ResourceTabContent value={kind} state={resources[kind]} key={kind}>
            {resources[kind]?.data?.length === 0 ? (
              <p className="px-2 py-3 text-xs text-muted-foreground">
                {t("empty")}
              </p>
            ) : (
              <ul className="divide-y border-y">
                {resources[kind]?.data?.map((resource) => {
                  const stopReason = kind === "devpods" && resource.stop_reason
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
                      {kind === "jobs" && (
                        <Badge variant="outline">
                          {resource.kind === "jobset" ? "JobSet" : "Job"}
                        </Badge>
                      )}
                      {resource.flavor && (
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
                          updating={updating || !verified}
                          onStartStop={(stopped) =>
                            void mutate(kind, () =>
                              stopped
                                ? hephaestusApi.startDevpod(resource.name)
                                : hephaestusApi.stopDevpod(resource.name)
                            )
                          }
                          onResize={() => void openResize(resource)}
                          onError={setError}
                        />
                      ) : (
                        <Button
                          size="icon-sm"
                          variant="ghost"
                          aria-label={t("logs")}
                          disabled={!verified}
                          title={t("logs")}
                          onClick={() => setLogs({ kind, name: resource.name })}
                        >
                          <FileText />
                        </Button>
                      )}
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        className="text-destructive"
                        disabled={updating || !verified}
                        aria-label={destructive}
                        title={destructive}
                        onClick={() =>
                          void mutate(kind, () => REMOVE[kind](resource.name))
                        }
                      >
                        <RemoveIcon />
                      </Button>
                    </li>
                  )
                })}
              </ul>
            )}
          </ResourceTabContent>
        ))}
        <ResourceTabContent value="volumes" state={resources.volumes}>
          {resources.volumes?.data && (
            <>
              <div className="flex justify-end pb-2">
                <Button
                  size="sm"
                  variant="outline"
                  disabled={updating || !verified}
                  onClick={() => {
                    setError("")
                    setDialog({ kind: "volume" })
                  }}
                >
                  <Plus />
                  {t("createVolume")}
                </Button>
              </div>
              <StorageList empty={!resources.volumes.data.length}>
                {resources.volumes.data.map((volume) => (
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
                      disabled={updating || !verified}
                      aria-label={t("delete")}
                      title={t("delete")}
                      onClick={() =>
                        void mutate("volumes", () =>
                          hephaestusApi.deleteVolume(volume.name)
                        )
                      }
                    >
                      <Trash2 />
                    </Button>
                  </li>
                ))}
              </StorageList>
            </>
          )}
        </ResourceTabContent>
        <ResourceTabContent value="secrets" state={resources.secrets}>
          {resources.secrets?.data && (
            <>
              <StorageList empty={!resources.secrets.data.length}>
                {resources.secrets.data.map((secret) => (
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
            </>
          )}
        </ResourceTabContent>
      </Tabs>
      {logs && (
        <ComputeLogs
          target={logs}
          verified={verified}
          close={() => setLogs(undefined)}
        />
      )}
      {dialog && (
        <ComputeResourceDialog
          dialog={dialog}
          updating={updating}
          verified={verified}
          error={error}
          close={() => {
            setDialog(undefined)
            setError("")
          }}
          mutate={(action) =>
            mutate(dialog.kind === "resize" ? "devpods" : "volumes", action)
          }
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

function isResourceLoading(state?: RequestState<unknown>) {
  return !state || (state.pending && state.data === undefined && !state.error)
}

function ClusterLoading() {
  const t = useTranslations("Compute")
  return (
    <div role="status" className="grid min-h-40 flex-1 place-items-center">
      <div className="size-24 sm:size-32">
        <ThinkingOrb
          state="searching"
          size={64}
          style={{ width: "100%", height: "100%" }}
          aria-hidden="true"
        />
      </div>
      <span className="sr-only">{t("loading")}</span>
    </div>
  )
}

function ResourceTabContent({
  value,
  state,
  children,
}: {
  value: (typeof TABS)[number]
  state?: RequestState<unknown>
  children: ReactNode
}) {
  return (
    <TabsContent value={value} className="flex flex-col">
      {isResourceLoading(state) ? (
        <ClusterLoading />
      ) : (
        <>
          <ResourceStatus state={state} />
          {children}
        </>
      )}
    </TabsContent>
  )
}

function ResourceStatus({ state }: { state?: RequestState<unknown> }) {
  const t = useTranslations("Compute")
  if (state?.error)
    return (
      <p role="alert" className="text-sm text-destructive">
        {state.error}
      </p>
    )
  if (isResourceLoading(state))
    return (
      <p role="status" className="text-xs text-muted-foreground">
        {t("loading")}
      </p>
    )
  if (state?.data === null)
    return (
      <p role="status" className="text-xs text-muted-foreground">
        {t("unavailable")}
      </p>
    )
  return null
}

function QueueSummary({
  label,
  queue,
  state,
}: {
  label: string
  queue?: HephaestusQueue
  state?: RequestState<unknown>
}) {
  const t = useTranslations("Compute")
  const flavors = new Set([
    ...Object.keys(queue?.usage ?? {}),
    ...Object.keys(queue?.nominal_quota ?? {}),
    ...Object.keys(queue?.reservation ?? {}),
  ])
  return (
    <div className="min-w-0 rounded-lg bg-muted/50 px-2.5 py-2 text-xs">
      <div className="flex flex-wrap gap-x-2">
        <span className="font-medium">{label}</span>
        <span
          className="min-w-0 truncate text-muted-foreground"
          title={queue?.name}
        >
          {queue?.name}
        </span>
      </div>
      <ResourceStatus state={state} />
      {queue && (
        <>
          <div className="mt-1 flex flex-wrap gap-x-3 text-muted-foreground">
            <span>{t("queuedCount", { count: queue.pending_workloads })}</span>
            <span>
              {t("admittedCount", { count: queue.admitted_workloads })}
            </span>
          </div>
          {[...flavors].map((flavor) => {
            const usage = queue.usage?.[flavor] ?? {}
            const quota = queue.nominal_quota?.[flavor] ?? {}
            const reservation = queue.reservation?.[flavor] ?? {}
            const keys = new Set([
              ...Object.keys(quota),
              ...Object.keys(usage),
              ...Object.keys(reservation),
            ])
            return (
              <div
                key={flavor}
                className="mt-1 flex flex-wrap items-baseline gap-x-3 gap-y-1"
              >
                <span className="font-medium">{flavor}</span>
                {[...keys].map((key) => (
                  <span
                    key={key}
                    title={key}
                    className="inline-flex items-baseline gap-1"
                  >
                    <span className="text-muted-foreground">
                      {key === "cpu"
                        ? t("cpu")
                        : key === "memory"
                          ? t("memory")
                          : key === "nvidia.com/gpu" || key === "gpu"
                            ? t("gpu")
                            : key}
                    </span>
                    <span className="font-mono tabular-nums">
                      {quota[key] == null
                        ? (usage[key] ?? "0")
                        : `${usage[key] ?? "0"} / ${quota[key]}`}
                    </span>
                    {reservation[key] != null && (
                      <span className="text-muted-foreground">
                        ({t("reservedQuantity", { quantity: reservation[key] })}
                        )
                      </span>
                    )}
                  </span>
                ))}
              </div>
            )
          })}
        </>
      )}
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
  const createDevpodTerminal =
    useOptionalTerminalContext()?.createDevpodTerminal
  const stopped =
    !!resource.stop_reason || resource.status?.toLowerCase() === "stopped"
  const supportsLifecycle = typeof resource.stop_reason === "string"
  const held = resource.stop_reason === "billing_hold"
  const canOpen =
    (!stopped && resource.status?.toLowerCase() === "running") ||
    resource.stop_reason === "idle"
  const startStopLabel = stopped ? t("startDevpod") : t("stopDevpod")
  const baseUrl = serverUrl.replace(/\/+$/, "")

  return (
    <>
      {canOpen && createDevpodTerminal && (
        <Button
          size="icon-sm"
          variant="ghost"
          aria-label={t("openTerminal")}
          title={t("openTerminal")}
          disabled={updating}
          onClick={() =>
            void createDevpodTerminal(resource.name).catch((err) =>
              onError(toErrorMessage(err))
            )
          }
        >
          <Terminal />
        </Button>
      )}
      {canOpen &&
        resource.ports?.map((entry) => {
          const port = typeof entry === "number" ? entry : entry.port
          if (!Number.isInteger(port) || port < 1024 || port > 65535)
            return null
          const label =
            (typeof entry === "number" ? undefined : entry.name) ||
            (port === 6006
              ? "TensorBoard"
              : port === 8888
                ? "Jupyter"
                : String(port))
          // The proxy needs a browser cookie independent of Heph Work's ID token.
          const redirect = `/auth/app-redirect?${new URLSearchParams({
            devpod: resource.name,
            port: String(port),
          })}`
          const url = `${baseUrl}/auth/login?${new URLSearchParams({ next: redirect })}`
          const action = t("openPort", { port: label })
          return (
            <Button
              key={port}
              size="sm"
              variant="ghost"
              aria-label={action}
              title={action}
              disabled={updating}
              onClick={() => {
                void openUrl(url).catch((err) => onError(toErrorMessage(err)))
              }}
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
  verified,
  error,
  close,
  mutate,
}: {
  dialog: ResourceDialog
  updating: boolean
  verified: boolean
  error: string
  close: () => void
  mutate: (action: () => Promise<unknown>) => Promise<void>
}) {
  const t = useTranslations("Compute")
  const title = dialog.kind === "volume" ? t("createVolume") : t("resizeDevpod")
  const choices =
    dialog.kind === "resize"
      ? (dialog.flavors ?? []).filter((flavor) => flavor !== dialog.pod.flavor)
      : []
  const [name, setName] = useState("")
  const [size, setSize] = useState("")
  const [selectedFlavor, setFlavor] = useState("")
  const flavor = selectedFlavor || choices[0] || ""
  const canResize =
    dialog.kind === "resize" &&
    Boolean(flavor.trim()) &&
    flavor.trim() !== dialog.pod.flavor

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
            if (updating || !verified) return
            if (dialog.kind === "volume" && name.trim() && size.trim()) {
              void mutate(() =>
                hephaestusApi.createVolume({
                  name: name.trim(),
                  size: size.trim(),
                })
              )
            } else if (dialog.kind === "resize" && canResize) {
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
                <>
                  <ResourceStatus
                    state={{
                      pending: dialog.flavors === undefined,
                      data: dialog.flavors,
                      error: dialog.error,
                    }}
                  />
                  {dialog.flavors !== undefined && (
                    <Input
                      aria-label={t("flavor")}
                      required
                      value={flavor}
                      onChange={(event) => setFlavor(event.target.value)}
                    />
                  )}
                </>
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
            disabled={
              updating || !verified || (dialog.kind === "resize" && !canResize)
            }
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
  verified,
  close,
}: {
  target: LogTarget
  verified: boolean
  close: () => void
}) {
  const t = useTranslations("Compute")
  const [output, setOutput] = useState<string>()
  const [error, setError] = useState("")
  useEffect(() => {
    if (!verified) return
    let active = true
    let timer: ReturnType<typeof setTimeout>
    const load =
      target.kind === "jobs"
        ? hephaestusApi.getJobLogs
        : hephaestusApi.getWorkflowLogs
    async function refresh() {
      try {
        const value = await load(target.name)
        if (active) {
          setOutput(value)
          setError("")
        }
      } catch (err) {
        if (active) setError(toErrorMessage(err))
      } finally {
        if (active) timer = setTimeout(() => void refresh(), 2_000)
      }
    }
    void refresh()
    return () => {
      active = false
      clearTimeout(timer)
    }
  }, [target, verified])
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
