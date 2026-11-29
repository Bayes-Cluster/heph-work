"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { hephaestusApi } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { HephaestusConfig, HephaestusConfigState } from "@/lib/hephaestus"
import { isDesktop, openUrl } from "@/lib/platform"

const ACCOUNT_CHANGED = "hephaestus-account-changed"

export function useHephaestusAccount() {
  const t = useTranslations("Compute")
  const [connection, setConnection] = useState<HephaestusConfigState>()
  const [authorizationUrl, setAuthorizationUrl] = useState<string>()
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
          publishAccount(status)
          setAuthorizationUrl(undefined)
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
    authorizationUrl,
    busy: loading || updating,
    error,
    refresh,
    save: (config: HephaestusConfig) =>
      update(async () => publishAccount(await hephaestusApi.setConfig(config))),
    login: () =>
      update(async () => {
        const { authorization_url: url } = await hephaestusApi.login()
        setAuthorizationUrl(url)
        if (isDesktop()) await openUrl(url)
      }),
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
