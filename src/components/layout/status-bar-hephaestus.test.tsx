import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import { hephaestusApi } from "@/lib/hephaestus"
import { openUrl } from "@/lib/platform"
import { StatusBarHephaestus } from "./status-bar-hephaestus"

const setRoute = vi.hoisted(() => vi.fn())
vi.mock("@/components/layout/quick-actions-menu", () => ({
  useQuickActions: () => ({ setRoute }),
  QuickActionsItems: () => null,
  QuickActionsDialogs: () => null,
}))
vi.mock("@/lib/hephaestus", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/hephaestus")>()),
  hephaestusApi: {
    getConfig: vi.fn(),
    setConfig: vi.fn(),
    login: vi.fn(),
    logout: vi.fn(),
  },
}))
vi.mock("@/lib/platform", () => ({
  isDesktop: () => true,
  openUrl: vi.fn().mockResolvedValue(undefined),
}))

const config = {
  server_url: "https://compute.example.org",
  heph_bin: "heph",
  auto_inject_mcp: false,
  enabled: true,
}
const signedOut = { config, signed_in: false }

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue(signedOut)
})

function renderAccount(compact = false) {
  render(
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
      <StatusBarHephaestus compact={compact} />
    </NextIntlClientProvider>
  )
  return userEvent.setup()
}

it("shows the account and balance and signs out", async () => {
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    config,
    signed_in: true,
    username: "sam",
    billing: {
      balance_micros: 12_500_000,
      currency: "USD",
      billing_state: "warning",
      billing_mode: "prepaid",
    },
  })
  vi.mocked(hephaestusApi.logout).mockImplementation(async () => {
    vi.mocked(hephaestusApi.getConfig).mockResolvedValue(signedOut)
  })

  const user = renderAccount(true)
  await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
  expect(await screen.findByText("sam")).toBeVisible()
  expect(screen.getByText(config.server_url)).toBeVisible()
  expect(screen.getByText("$12.50 · Warning")).toBeVisible()
  await user.click(screen.getByRole("menuitem", { name: "Sign out" }))
  await waitFor(() => expect(hephaestusApi.logout).toHaveBeenCalledOnce())
  expect(await screen.findByText("Signed out")).toBeVisible()
})

it("opens sign-in in the system browser", async () => {
  const url = "https://identity.example.org/authorize"
  vi.mocked(hephaestusApi.login).mockResolvedValue({ authorization_url: url })
  const user = renderAccount()
  expect(screen.getByText("Hephaestus")).toBeVisible()
  await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
  await user.click(await screen.findByRole("menuitem", { name: "Sign in" }))
  expect(openUrl).toHaveBeenCalledWith(url)
})

it("opens the Compute panel and the web console", async () => {
  const user = renderAccount()
  const account = screen.getByRole("button", { name: "Hephaestus Account" })
  await user.click(account)
  await user.click(
    await screen.findByRole("menuitem", { name: "Open Compute Panel" })
  )
  expect(setRoute).toHaveBeenCalledWith("compute")
  await user.click(account)
  await user.click(
    await screen.findByRole("menuitem", { name: "Open Web Console" })
  )
  expect(openUrl).toHaveBeenCalledWith(config.server_url)
})

it("updates the active server from the account menu", async () => {
  const user = renderAccount()
  const serverUrl = "https://another.example.org"
  const next = { ...config, server_url: serverUrl }
  vi.mocked(hephaestusApi.setConfig).mockImplementation(async () => {
    const status = { ...signedOut, config: next }
    vi.mocked(hephaestusApi.getConfig).mockResolvedValue(status)
    return status
  })
  await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
  await user.click(
    await screen.findByRole("menuitem", { name: "Configure server" })
  )
  const input = screen.getByRole("textbox", { name: "Server URL" })
  await user.clear(input)
  await user.type(input, serverUrl)
  await user.click(screen.getByRole("button", { name: "Connect" }))
  await waitFor(() =>
    expect(hephaestusApi.setConfig).toHaveBeenCalledWith(next)
  )
  expect(screen.queryByRole("dialog")).toBeNull()
})
