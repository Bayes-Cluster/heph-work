import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import { hephaestusApi } from "@/lib/hephaestus"
import { openUrl } from "@/lib/platform"
let StatusBarHephaestus: typeof import("./status-bar-hephaestus").StatusBarHephaestus

const setRoute = vi.hoisted(() => vi.fn())
const isDesktop = vi.hoisted(() => vi.fn())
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
  isDesktop,
  openUrl: vi.fn().mockResolvedValue(undefined),
}))

const config = {
  server_url: "https://compute.example.org",
  heph_bin: "heph",
  auto_inject_mcp: false,
  enabled: true,
}
const signedOut = { config, signed_in: false }
const png =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jM1sAAAAASUVORK5CYII="
const savedGravatar = {
  config,
  signed_in: true,
  username: "sam",
  avatar_source: "gravatar",
  avatar_url: "/api/v1/tenants/42/avatar",
  avatar_data_url: png,
}

beforeEach(async () => {
  vi.resetModules()
  ;({ StatusBarHephaestus } = await import("./status-bar-hephaestus"))
  vi.clearAllMocks()
  isDesktop.mockReturnValue(true)
  vi.mocked(hephaestusApi.logout).mockResolvedValue(undefined)
  vi.mocked(hephaestusApi.setConfig).mockResolvedValue(signedOut)
  vi.mocked(hephaestusApi.login).mockResolvedValue({
    authorization_url: "https://identity.example.org/authorize",
  })
  vi.mocked(openUrl).mockResolvedValue(undefined)
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue(signedOut)
})

function renderAccount() {
  render(
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
      <StatusBarHephaestus />
    </NextIntlClientProvider>
  )
  return userEvent.setup()
}

it("shows the avatar only in the signed-in menu, keeps the balance and signs out", async () => {
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    ...savedGravatar,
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

  const user = renderAccount()
  const trigger = screen.getByRole("button", { name: "Hephaestus Account" })
  expect(document.querySelector("img")).toBeNull()
  await user.click(trigger)
  expect(await screen.findByText("$12.50 · Warning")).toBeVisible()
  expect(trigger.textContent).toBe("")
  expect(trigger.querySelector("svg")).not.toBeNull()
  expect(trigger.querySelector("img")).toBeNull()
  expect(screen.queryByText("sam")).toBeNull()
  const avatar = screen.getByRole("menu").querySelector("img")
  expect(avatar).toHaveAttribute("src", png)
  fireEvent.error(avatar!)
  expect(avatar).toHaveAttribute("src", "/avatars/default.svg")
  await user.click(screen.getByRole("menuitem", { name: "Sign out" }))
  await waitFor(() => expect(hephaestusApi.logout).toHaveBeenCalledOnce())
  expect(await screen.findByText("Please sign in")).toBeVisible()
  expect(screen.getByRole("menu").querySelector("img")).toBeNull()
  await user.click(screen.getByRole("menuitem", { name: "Sign in" }))
  expect(screen.getByRole("textbox", { name: "Server URL" })).toHaveValue(
    config.server_url
  )
})

it("renders a saved Notionists avatar even without billing", async () => {
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    config,
    signed_in: true,
    avatar_source: "notionists",
    avatar_seed: "saved-seed",
  })
  const user = renderAccount()
  await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
  await screen.findByRole("menuitem", { name: "Sign out" })
  expect(screen.getByRole("menu").querySelector("img")).toHaveAttribute(
    "src",
    expect.stringMatching(/^data:image\/svg\+xml/)
  )
})

it("opens sign-in in the system browser", async () => {
  const url = "https://identity.example.org/authorize"
  vi.mocked(hephaestusApi.login).mockResolvedValue({ authorization_url: url })
  const user = renderAccount()
  const trigger = screen.getByRole("button", { name: "Hephaestus Account" })
  expect(trigger.textContent).toBe("")
  expect(trigger.querySelector("svg")).not.toBeNull()
  expect(trigger.querySelector("img")).toBeNull()
  await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
  expect(screen.getByText("Please sign in")).toBeVisible()
  expect(screen.queryByRole("switch")).toBeNull()
  await user.click(await screen.findByRole("menuitem", { name: "Sign in" }))
  expect(screen.getByRole("textbox", { name: "Server URL" })).toHaveValue(
    config.server_url
  )
  vi.mocked(hephaestusApi.setConfig).mockResolvedValue(signedOut)
  await user.click(screen.getByRole("button", { name: "Connect" }))
  expect(screen.getByRole("button", { name: "Connect" })).toBeDisabled()
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    config,
    signed_in: true,
    username: "sam",
  })
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull(), {
    timeout: 4000,
  })
  expect(openUrl).toHaveBeenCalledWith(url)
})

it("opens the Compute panel and the web console", async () => {
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    config,
    signed_in: true,
    username: "sam",
  })
  const user = renderAccount()
  const account = screen.getByRole("button", { name: "Hephaestus Account" })
  await user.click(account)
  await user.click(
    await screen.findByRole("menuitem", { name: "Open Cluster" })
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
  vi.mocked(openUrl).mockRejectedValueOnce(new Error("Browser unavailable"))
  await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
  await user.click(await screen.findByRole("menuitem", { name: "Sign in" }))
  const input = screen.getByRole("textbox", { name: "Server URL" })
  await user.clear(input)
  await user.type(input, serverUrl)
  await user.click(screen.getByRole("button", { name: "Connect" }))
  await waitFor(() =>
    expect(hephaestusApi.setConfig).toHaveBeenCalledWith(next)
  )
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Browser unavailable"
  )
  await user.click(screen.getByRole("button", { name: "Connect" }))
  await waitFor(() => expect(openUrl).toHaveBeenCalledTimes(2))
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    config: next,
    signed_in: true,
    username: "sam",
  })
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull(), {
    timeout: 4000,
  })
})

it("keeps the Cluster entry without an MCP switch", async () => {
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue(savedGravatar)
  const user = renderAccount()
  await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
  expect(await screen.findByText("Open Cluster")).toBeVisible()
  expect(screen.queryByRole("switch")).toBeNull()
})

it("opens Web OAuth on Connect when the integration was disabled", async () => {
  isDesktop.mockReturnValue(false)
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    ...signedOut,
    config: { ...config, enabled: false },
  })
  const tab = { opener: window, closed: false, location: { replace: vi.fn() } }
  const openTab = vi
    .spyOn(window, "open")
    .mockReturnValue(tab as unknown as Window)
  try {
    const user = renderAccount()
    await user.click(screen.getByRole("button", { name: "Hephaestus Account" }))
    await user.click(await screen.findByRole("menuitem", { name: "Sign in" }))
    await user.click(screen.getByRole("button", { name: "Connect" }))
    expect(openTab).toHaveBeenCalledWith("about:blank", "_blank")
    expect(tab.opener).toBeNull()
    expect(hephaestusApi.setConfig).toHaveBeenCalledWith(config)
    expect(tab.location.replace).toHaveBeenCalledWith(
      "https://identity.example.org/authorize"
    )
    vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
      config,
      signed_in: true,
    })
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull(), {
      timeout: 4000,
    })
  } finally {
    openTab.mockRestore()
  }
})
