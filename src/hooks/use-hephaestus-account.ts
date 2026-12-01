"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { hephaestusApi } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { HephaestusConfig, HephaestusConfigState } from "@/lib/hephaestus"
import { isDesktop, openUrl } from "@/lib/platform"

const ACCOUNT_CHANGED = "hephaestus-account-changed"
let connecting = false

export function useHephaestusAccount() {
  const t = useTranslations("Compute")
  const [connection, setConnection] = useState<HephaestusConfigState>()
  const [loading, setLoading] = useState(true)
  const [updating, setUpdating] = useState(false)
  const [error, setError] = useState("")
  const sequence = useRef(0)

  const refresh = useCallback(async () => {
    const request = ++sequence.current
    try {
      const status = await hephaestusApi.getConfig()
      if (request !== sequence.current) return
      setConnection(status)
      setError("")
    } catch (err) {
      if (request !== sequence.current) return
      setConnection(undefined)
      setError(toErrorMessage(err))
    } finally {
      if (request === sequence.current) setLoading(false)
    }
  }, [])

  useEffect(() => {
    function changed(event: Event) {
      sequence.current += 1
      setLoading(false)
      setConnection((event as CustomEvent<HephaestusConfigState>).detail)
      setError("")
    }
    window.addEventListener(ACCOUNT_CHANGED, changed)
    const timer = setTimeout(() => void refresh(), 0)
    return () => {
      sequence.current += 1
      clearTimeout(timer)
      window.removeEventListener(ACCOUNT_CHANGED, changed)
    }
  }, [refresh])

  const loginExpired = t("loginExpired")
  async function update(action: () => Promise<void>) {
    setUpdating(true)
    setError("")
    try {
      await action()
      return true
    } catch (err) {
      setError(toErrorMessage(err))
      return false
    } finally {
      setUpdating(false)
    }
  }

  return {
    connection,
    busy: loading || updating,
    error,
    refresh,
    save: (config: HephaestusConfig) =>
      update(async () => publishAccount(await hephaestusApi.setConfig(config))),
    connect: async (config: HephaestusConfig) => {
      if (connecting) return false
      connecting = true
      try {
        return await update(async () => {
          // Reserve the Web tab while the submit gesture is still active.
          const desktop = isDesktop()
          const tab = desktop ? null : window.open("about:blank", "_blank")
          if (!desktop && !tab) throw new Error(t("loginPopupBlocked"))
          try {
            if (tab) tab.opener = null
            const saved = await hephaestusApi.setConfig(config)
            await hephaestusApi.logout()
            publishAccount({ config: saved.config, signed_in: false })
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
      } finally {
        connecting = false
      }
    },
    logout: () =>
      update(async () => {
        await hephaestusApi.logout()
        if (connection) {
          publishAccount({ config: connection.config, signed_in: false })
        }
      }),
  }
}

function publishAccount(status: HephaestusConfigState) {
  window.dispatchEvent(new CustomEvent(ACCOUNT_CHANGED, { detail: status }))
}
