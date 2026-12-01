import { act, renderHook, waitFor } from "@testing-library/react"
import { expect, it, vi } from "vitest"
import { hephaestusApi } from "@/lib/api"
import type { HephaestusConfigState } from "@/lib/hephaestus"
import { useHephaestusAccount } from "./use-hephaestus-account"

vi.mock("next-intl", () => ({ useTranslations: () => (key: string) => key }))
vi.mock("@/lib/platform", () => ({ isDesktop: () => true, openUrl: vi.fn() }))
vi.mock("@/lib/api", () => ({
  hephaestusApi: {
    getConfig: vi.fn(),
    logout: vi.fn(),
    login: vi.fn(),
    setConfig: vi.fn(),
    setAutoInjectMcp: vi.fn(),
  },
}))

function deferredConfig() {
  let resolve!: (config: HephaestusConfigState) => void
  const promise = new Promise<HephaestusConfigState>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

it("shares account reads and merges saved settings without reviving an old session", async () => {
  const signedIn: HephaestusConfigState = {
    config: {
      server_url: "https://compute.example",
      heph_bin: "heph",
      enabled: true,
      auto_inject_mcp: false,
    },
    signed_in: true,
    username: "first",
    avatar_seed: "first",
    avatar_data_url: "data:image/png;base64,AA==",
    billing: {
      balance_micros: 500,
      currency: "USD",
      billing_state: "active",
      billing_mode: "prepaid",
    },
  }
  const initial = deferredConfig()
  vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(initial.promise)
  const first = renderHook(useHephaestusAccount)
  const second = renderHook(useHephaestusAccount)
  await waitFor(() => expect(hephaestusApi.getConfig).toHaveBeenCalledTimes(1))
  await act(async () => initial.resolve(signedIn))
  expect(second.result.current.connection).toBe(first.result.current.connection)
  const later = renderHook(useHephaestusAccount)
  expect(later.result.current.connection).toEqual(signedIn)

  const beforeSave = deferredConfig()
  vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(beforeSave.promise)
  act(() => void first.result.current.refresh())
  vi.mocked(hephaestusApi.setAutoInjectMcp).mockResolvedValue(true)
  await act(async () => {
    expect(await first.result.current.setAutoInjectMcp(true)).toBe(true)
  })
  const withFlag = {
    ...signedIn,
    config: { ...signedIn.config, auto_inject_mcp: true },
  }
  expect(second.result.current.connection).toEqual(withFlag)
  await act(async () => beforeSave.resolve(signedIn))
  expect(second.result.current.connection).toEqual(withFlag)
  expect(hephaestusApi.getConfig).toHaveBeenCalledTimes(2)

  const stale = deferredConfig()
  vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(stale.promise)
  act(() => void first.result.current.refresh())
  await act(async () => {
    expect(await second.result.current.logout()).toBe(true)
  })
  expect(later.result.current.connection).toEqual({
    config: withFlag.config,
    signed_in: false,
  })
  const switched = {
    config: { ...signedIn.config, server_url: "https://other.example" },
    signed_in: true,
    username: "second",
  }
  vi.mocked(hephaestusApi.setConfig).mockResolvedValue(switched)
  await act(async () => {
    expect(await first.result.current.save(switched.config)).toBe(true)
  })
  await act(async () => stale.resolve(signedIn))
  expect(later.result.current.connection).toEqual(switched)

  const newConfig = { ...switched.config, server_url: "https://new.example" }
  vi.mocked(hephaestusApi.setConfig).mockResolvedValue({
    config: newConfig,
    signed_in: false,
  })
  vi.mocked(hephaestusApi.logout).mockRejectedValueOnce(
    new Error("Logout failed")
  )
  await act(async () => {
    expect(await first.result.current.connect(newConfig)).toBe(false)
  })
  expect(later.result.current.connection).toEqual({
    config: newConfig,
    signed_in: false,
  })
  expect(later.result.current.error).toBe("Logout failed")

  const saving = deferredConfig()
  vi.mocked(hephaestusApi.setConfig).mockReturnValueOnce(saving.promise)
  vi.mocked(hephaestusApi.getConfig).mockResolvedValueOnce(switched)
  const reads = vi.mocked(hephaestusApi.getConfig).mock.calls.length
  await act(async () => {
    const save = first.result.current.save(newConfig)
    const refresh = second.result.current.refresh()
    expect(later.result.current.refresh()).toBe(refresh)
    expect(hephaestusApi.getConfig).toHaveBeenCalledTimes(reads)
    saving.resolve({ config: newConfig, signed_in: false })
    await save
    await refresh
  })
  expect(hephaestusApi.getConfig).toHaveBeenCalledTimes(reads + 1)
  expect(later.result.current.connection).toEqual(switched)

  vi.mocked(hephaestusApi.login).mockResolvedValue({
    authorization_url: "https://auth.example",
  })
  vi.mocked(hephaestusApi.getConfig).mockResolvedValueOnce(switched)
  vi.useFakeTimers()
  try {
    await act(async () => {
      const connect = first.result.current.connect(newConfig)
      await vi.advanceTimersByTimeAsync(2_000)
      expect(await connect).toBe(false)
    })
    expect(later.result.current.connection).toEqual(switched)
    expect(later.result.current.error).toBe("loginExpired")
  } finally {
    vi.useRealTimers()
  }
})
