"use client"

import { useEffect, useSyncExternalStore } from "react"
import { useTranslations } from "next-intl"
import { hephaestusApi } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { HephaestusConfig, HephaestusConfigState } from "@/lib/hephaestus"
import { isDesktop, openUrl } from "@/lib/platform"

interface AccountSnapshot {
  connection?: HephaestusConfigState
  resourceSession?: object
  loading: boolean
  updating: boolean
  error: string
}

const initialSnapshot: AccountSnapshot = {
  loading: true,
  updating: false,
  error: "",
}
let snapshot = initialSnapshot
let verificationRevision = 0
let pendingRefresh: Promise<void> | undefined
let updateFinished: Promise<void> | undefined
let queuedRefresh: Promise<void> | undefined
let savedAutoInjectMcp: { value: boolean } | undefined
const listeners = new Set<() => void>()

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function publish(patch: Partial<AccountSnapshot>) {
  snapshot = { ...snapshot, ...patch }
  listeners.forEach((listener) => listener())
}

function publishAccount(connection: HephaestusConfigState) {
  const previous = snapshot.connection
  const resourceSession =
    connection.signed_in && connection.config.enabled
      ? (previous?.config.server_url === connection.config.server_url &&
          previous.username === connection.username &&
          snapshot.resourceSession) ||
        {}
      : undefined
  publish({ connection, resourceSession, loading: false, error: "" })
}

export function isCurrentHephaestusSession(session: object) {
  return snapshot.resourceSession === session
}

export function getHephaestusVerification(session: object) {
  if (
    isCurrentHephaestusSession(session) &&
    !snapshot.loading &&
    !snapshot.updating
  ) {
    return verificationRevision
  }
}

function refresh(): Promise<void> {
  if (updateFinished) {
    queuedRefresh ??= updateFinished.then(() => {
      queuedRefresh = undefined
      return refresh()
    })
    return queuedRefresh
  }
  if (pendingRefresh) return pendingRefresh
  const previousFlag = savedAutoInjectMcp
  const request = Promise.resolve().then(async () => {
    try {
      const status = await hephaestusApi.getConfig()
      if (pendingRefresh !== request) return
      const flag = savedAutoInjectMcp
      if (flag && flag !== previousFlag) {
        publishAccount({
          ...status,
          config: { ...status.config, auto_inject_mcp: flag.value },
        })
      } else {
        publishAccount(status)
      }
    } catch (err) {
      if (pendingRefresh !== request) return
      publish({
        connection: undefined,
        resourceSession: undefined,
        loading: false,
        error: toErrorMessage(err),
      })
    } finally {
      if (pendingRefresh === request) pendingRefresh = undefined
    }
  })
  pendingRefresh = request
  verificationRevision++
  publish({ loading: true })
  return request
}

async function update(action: () => Promise<void>, changesAccount = true) {
  if (snapshot.updating) return false
  verificationRevision++
  if (changesAccount) pendingRefresh = undefined
  let finish!: () => void
  updateFinished = new Promise<void>((resolve) => {
    finish = resolve
  })
  publish({
    updating: true,
    error: "",
    ...(changesAccount && { resourceSession: undefined }),
  })
  try {
    await action()
    return true
  } catch (err) {
    publish({ error: toErrorMessage(err) })
    return false
  } finally {
    updateFinished = undefined
    if (changesAccount && snapshot.connection && !snapshot.resourceSession) {
      const { signed_in, config } = snapshot.connection
      if (signed_in && config.enabled) publish({ resourceSession: {} })
    }
    publish({ updating: false, ...(changesAccount && { loading: false }) })
    finish()
  }
}

export function useHephaestusAccount() {
  const t = useTranslations("Compute")
  const { connection, resourceSession, loading, updating, error } =
    useSyncExternalStore(
      subscribe,
      () => snapshot,
      () => initialSnapshot
    )
  useEffect(() => {
    if (snapshot.loading) void refresh()
  }, [])

  const loginExpired = t("loginExpired")
  return {
    connection,
    resourceSession,
    loading,
    busy: loading || updating,
    error,
    refresh,
    save: (config: HephaestusConfig) =>
      update(async () => publishAccount(await hephaestusApi.setConfig(config))),
    setAutoInjectMcp: (autoInjectMcp: boolean) =>
      update(async () => {
        const value = await hephaestusApi.setAutoInjectMcp(autoInjectMcp)
        savedAutoInjectMcp = { value }
        const current = snapshot.connection
        if (current) {
          publish({
            connection: {
              ...current,
              config: { ...current.config, auto_inject_mcp: value },
            },
          })
        }
      }, false),
    connect: async (config: HephaestusConfig) => {
      return update(async () => {
        // Reserve the Web tab while the submit gesture is still active.
        const desktop = isDesktop()
        const tab = desktop ? null : window.open("about:blank", "_blank")
        if (!desktop && !tab) throw new Error(t("loginPopupBlocked"))
        try {
          if (tab) tab.opener = null
          const saved = await hephaestusApi.setConfig(config)
          publishAccount({ config: saved.config, signed_in: false })
          await hephaestusApi.logout()
          const { authorization_url: url } = await hephaestusApi.login()
          if (tab) {
            if (tab.closed) throw new Error(t("loginPopupBlocked"))
            tab.location.replace(url)
          } else {
            await openUrl(url)
          }
          const deadline = Date.now() + 300_000
          do {
            await new Promise((resolve) => setTimeout(resolve, 2_000))
            const status = await hephaestusApi.getConfig()
            if (status.config.server_url !== saved.config.server_url) {
              publishAccount(status)
              throw new Error(loginExpired)
            }
            if (status.signed_in) {
              publishAccount(status)
              return
            }
          } while (Date.now() < deadline)
          throw new Error(loginExpired)
        } catch (err) {
          tab?.close()
          throw err
        }
      })
    },
    logout: () =>
      update(async () => {
        await hephaestusApi.logout()
        const current = snapshot.connection
        if (current) {
          publishAccount({ config: current.config, signed_in: false })
        }
      }),
  }
}
