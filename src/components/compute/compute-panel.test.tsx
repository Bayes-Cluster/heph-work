import {
  act,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import {
  hephaestusApi,
  type HephaestusQuota,
  type HephaestusResource,
  type HephaestusVolume,
  type HephaestusSecret,
  type HephaestusFlavor,
} from "@/lib/hephaestus"
import { openUrl } from "@/lib/platform"
let ClusterChromeActions: typeof import("./cluster-chrome-actions").ClusterChromeActions
let ComputePanel: typeof import("./compute-panel").ComputePanel
let useHephaestusAccount: typeof import("@/hooks/use-hephaestus-account").useHephaestusAccount

vi.mock("@/lib/hephaestus", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/hephaestus")>()),
  hephaestusApi: {
    getConfig: vi.fn(),
    setAutoInjectMcp: vi.fn(),
    getQuota: vi.fn(),
    listJobs: vi.fn(),
    listDevpods: vi.fn(),
    listWorkflows: vi.fn(),
    listVolumes: vi.fn(),
    listSecrets: vi.fn(),
    listFlavors: vi.fn(),
    cancelJob: vi.fn(),
    getJobLogs: vi.fn(),
    stopDevpod: vi.fn(),
    startDevpod: vi.fn(),
    resizeDevpod: vi.fn(),
    deleteVolume: vi.fn(),
    createVolume: vi.fn(),
  },
}))

vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  openUrl: vi.fn().mockResolvedValue(undefined),
}))

const server = "https://compute.example.org"
const createDevpodTerminal = vi.fn().mockResolvedValue(undefined)

vi.mock("@/contexts/terminal-context", () => ({
  useOptionalTerminalContext: () => ({ createDevpodTerminal }),
}))

const queue = {
  name: "queue",
  pending_workloads: 0,
  reserving_workloads: 0,
  admitted_workloads: 0,
}
type Fixture = {
  quota: HephaestusQuota
  jobs: HephaestusResource[]
  devpods: HephaestusResource[]
  workflows: HephaestusResource[]
  volumes?: HephaestusVolume[] | null
  secrets?: HephaestusSecret[] | null
  flavors?: HephaestusFlavor[] | null
}

function mockResources(data: Fixture) {
  vi.mocked(hephaestusApi.getQuota).mockResolvedValue(data.quota)
  vi.mocked(hephaestusApi.listJobs).mockResolvedValue(data.jobs)
  vi.mocked(hephaestusApi.listDevpods).mockResolvedValue(data.devpods)
  vi.mocked(hephaestusApi.listWorkflows).mockResolvedValue(data.workflows)
  vi.mocked(hephaestusApi.listVolumes).mockResolvedValue(data.volumes ?? null)
  vi.mocked(hephaestusApi.listSecrets).mockResolvedValue(data.secrets ?? null)
  vi.mocked(hephaestusApi.listFlavors).mockResolvedValue(data.flavors ?? null)
}

const overview: Fixture = {
  quota: {
    local_queue: { ...queue, name: "local" },
    cluster_queue: {
      ...queue,
      name: "cluster",
      usage: { standard: { cpu: "2" } },
      nominal_quota: { standard: { cpu: "8" } },
    },
  },
  jobs: [{ name: "example-job", status: "Running" }],
  devpods: [],
  workflows: [],
}

beforeEach(async () => {
  vi.resetModules()
  ;({ ClusterChromeActions } = await import("./cluster-chrome-actions"))
  ;({ ComputePanel } = await import("./compute-panel"))
  ;({ useHephaestusAccount } = await import("@/hooks/use-hephaestus-account"))
  vi.resetAllMocks()
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null)
  mockResources(overview)
  vi.mocked(openUrl).mockResolvedValue(undefined)
  createDevpodTerminal.mockResolvedValue(undefined)
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    config: {
      server_url: server,
      heph_bin: "heph",
      auto_inject_mcp: false,
      enabled: true,
    },
    signed_in: true,
    username: "snapshot-user",
  })
})

afterEach(() => {
  vi.restoreAllMocks()
})

function renderPanel() {
  const panel = render(
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
      <ClusterChromeActions buttonClassName="" iconClassName="" />
      <ComputePanel />
    </NextIntlClientProvider>
  )
  return Object.assign(userEvent.setup(), { unmount: panel.unmount })
}

it("paints a large loading orb while checking the account", () => {
  vi.mocked(hephaestusApi.getConfig).mockReturnValue(new Promise(() => {}))
  const context = {
    setTransform: vi.fn(),
    clearRect: vi.fn(),
    beginPath: vi.fn(),
    arc: vi.fn(),
    fill: vi.fn(),
    moveTo: vi.fn(),
    lineTo: vi.fn(),
    stroke: vi.fn(),
  }
  vi.mocked(HTMLCanvasElement.prototype.getContext).mockReturnValueOnce(
    context as unknown as CanvasRenderingContext2D
  )
  renderPanel()
  const loading = screen.getByRole("status")
  const canvas = loading.querySelector("canvas")
  expect(loading).toHaveTextContent(enMessages.Compute.loading)
  expect(loading).toHaveClass("place-items-center")
  expect(canvas).toHaveAttribute("aria-hidden", "true")
  expect(canvas?.parentElement).toHaveClass("size-24", "sm:size-32")
  expect(context.fill).toHaveBeenCalled()
})

it("shows one centered orb until Jobs first settles", async () => {
  let finishJobs!: (jobs: typeof overview.jobs) => void
  vi.mocked(hephaestusApi.listJobs).mockReturnValueOnce(
    new Promise((resolve) => {
      finishJobs = resolve
    })
  )
  renderPanel()
  await waitFor(() => expect(hephaestusApi.listJobs).toHaveBeenCalledOnce())
  const loading = screen.getByRole("status")
  expect(loading).toHaveClass("place-items-center")
  expect(loading.querySelector("canvas")?.parentElement).toHaveClass(
    "sm:size-32"
  )
  expect(screen.queryByRole("tablist")).not.toBeInTheDocument()
  expect(screen.queryByText("Local queue")).not.toBeInTheDocument()

  await act(async () => finishJobs(overview.jobs))
  expect(screen.getByRole("tablist")).toBeVisible()
  expect(screen.getByText("example-job")).toBeVisible()
  expect(screen.queryByRole("status")).not.toBeInTheDocument()
})

it("keeps the tabs visible and centers the orb for a pending tab", async () => {
  let finishDevpods!: (devpods: typeof overview.devpods) => void
  vi.mocked(hephaestusApi.listDevpods).mockReturnValueOnce(
    new Promise((resolve) => {
      finishDevpods = resolve
    })
  )
  const user = renderPanel()
  await screen.findByText("example-job")
  await user.click(screen.getByRole("tab", { name: "DevPods" }))
  expect(screen.getByRole("tablist")).toBeVisible()
  const panel = within(screen.getByRole("tabpanel"))
  const loading = panel.getByRole("status")
  expect(loading).toHaveClass("place-items-center")
  expect(loading.querySelector("canvas")?.parentElement).toHaveClass(
    "sm:size-32"
  )
  await user.click(screen.getByRole("tab", { name: "Jobs" }))
  expect(screen.getByText("example-job")).toBeVisible()

  await act(async () => finishDevpods([]))
  await user.click(screen.getByRole("tab", { name: "DevPods" }))
  expect(screen.queryByRole("status")).not.toBeInTheDocument()
  expect(screen.getByText(enMessages.Compute.empty)).toBeVisible()
})

it("renders the account and all tabs while resources are pending", async () => {
  vi.mocked(hephaestusApi.getQuota).mockReturnValue(new Promise(() => {}))
  vi.mocked(hephaestusApi.listWorkflows).mockRejectedValue(
    new Error("Workflows failed")
  )
  const user = renderPanel()
  expect(await screen.findByText("Local queue")).toBeVisible()
  expect(screen.getByText("snapshot-user")).toBeVisible()
  expect(screen.getAllByRole("tab")).toHaveLength(5)
  const loading = screen
    .getAllByRole("status")
    .filter((status) =>
      status.textContent?.includes(enMessages.Compute.loading)
    )
  expect(loading.length).toBeGreaterThanOrEqual(2)
  expect(loading[0].querySelector("canvas")).toBeNull()
  expect(await screen.findByText("example-job")).toBeVisible()
  await user.click(screen.getByRole("tab", { name: "Workflows" }))
  expect(screen.getByRole("alert")).toHaveTextContent("Workflows failed")
  await user.click(screen.getByRole("tab", { name: "Jobs" }))
  await user.click(screen.getByRole("button", { name: "Cancel job" }))
  expect(hephaestusApi.cancelJob).toHaveBeenCalledWith("example-job")
  expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(2)
  expect(hephaestusApi.listWorkflows).toHaveBeenCalledTimes(1)
  await user.click(screen.getByRole("button", { name: "Refresh" }))
  expect(hephaestusApi.getConfig).toHaveBeenCalledTimes(1)
})

it("shows loading, failure and unavailable states when opening Resize", async () => {
  vi.mocked(hephaestusApi.listDevpods).mockResolvedValue([
    { name: "studio", status: "Running", stop_reason: "" },
  ])
  let rejectFlavors!: (reason: Error) => void
  vi.mocked(hephaestusApi.listFlavors).mockReturnValueOnce(
    new Promise((_, reject) => {
      rejectFlavors = reject
    })
  )
  const user = renderPanel()
  await user.click(await screen.findByRole("tab", { name: "DevPods" }))
  const resize = await screen.findByRole("button", { name: "Resize DevPod" })
  expect(hephaestusApi.listFlavors).not.toHaveBeenCalled()
  await user.click(resize)
  let dialog = within(screen.getByRole("dialog"))
  expect(dialog.getByRole("status")).toHaveTextContent(
    enMessages.Compute.loading
  )
  expect(dialog.getByRole("button", { name: "Resize DevPod" })).toBeDisabled()
  await act(async () => rejectFlavors(new Error("Flavors failed")))
  expect(dialog.getByRole("alert")).toHaveTextContent("Flavors failed")
  await user.keyboard("{Escape}")
  await user.click(resize)
  dialog = within(screen.getByRole("dialog"))
  expect(dialog.getByRole("status")).toHaveTextContent(
    enMessages.Compute.unavailable
  )
  await user.type(dialog.getByRole("textbox", { name: "Flavor" }), "custom")
  await user.click(dialog.getByRole("button", { name: "Resize DevPod" }))
  expect(hephaestusApi.resizeDevpod).toHaveBeenCalledWith("studio", "custom")
})

it("shows the cached shell and pauses resource actions during revalidation", async () => {
  const first = renderPanel()
  await screen.findByText("example-job")
  first.unmount()

  const snapshot = await hephaestusApi.getConfig()
  let verify: (() => void) | undefined
  vi.mocked(hephaestusApi.getConfig).mockImplementation(
    () =>
      new Promise((resolve) => {
        verify = () => resolve(snapshot)
      })
  )
  const user = renderPanel()
  expect(screen.getByText("snapshot-user")).toBeVisible()
  expect(screen.getAllByRole("tab")).toHaveLength(5)
  expect(screen.getByRole("button", { name: "Refresh" })).toBeDisabled()
  expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(1)
  await waitFor(() => expect(verify).toBeTypeOf("function"))
  await act(async () => verify?.())
  await screen.findByText("example-job")
  const devpods = screen.getByRole("tab", { name: "DevPods" })
  await user.click(devpods)
  verify = undefined
  await act(async () => window.dispatchEvent(new Event("focus")))
  expect(devpods).toHaveAttribute("aria-selected", "true")
  expect(screen.getByRole("button", { name: "Refresh" })).toBeDisabled()
  await waitFor(() => expect(verify).toBeTypeOf("function"))
  await act(async () => verify?.())
  expect(devpods).toHaveAttribute("aria-selected", "true")
  expect(screen.getByRole("button", { name: "Refresh" })).toBeEnabled()
  expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(2)
})

it("discards Cluster settings drafts and retries a failed local save", async () => {
  const save = vi
    .mocked(hephaestusApi.setAutoInjectMcp)
    .mockRejectedValueOnce(new Error("Write failed"))
    .mockResolvedValueOnce(true)
  const user = renderPanel()
  await screen.findByText("example-job")
  const trigger = screen.getByRole("button", { name: "Cluster settings" })
  const open = () => {
    screen.getByRole("button", { name: "Refresh" }).focus()
    fireEvent.click(trigger)
  }
  const configReads = vi.mocked(hephaestusApi.getConfig).mock.calls.length
  await open()
  await user.click(screen.getByRole("switch", { name: "MCP & Skills" }))
  await user.keyboard("{Escape}")
  expect(screen.queryByRole("dialog")).toBeNull()
  await waitFor(() => expect(trigger).toHaveFocus())
  await open()
  expect(screen.getByRole("switch")).not.toBeChecked()
  await user.click(screen.getByRole("switch", { name: "MCP & Skills" }))
  await user.click(screen.getByRole("button", { name: "Cancel" }))
  await waitFor(() => expect(trigger).toHaveFocus())
  expect(save).not.toHaveBeenCalled()
  await open()
  const toggle = screen.getByRole("switch", { name: "MCP & Skills" })
  expect(toggle).not.toBeChecked()
  await user.click(toggle)
  await user.click(screen.getByRole("button", { name: "Save" }))
  expect(await screen.findByText("Write failed")).toBeVisible()
  expect(toggle).toBeChecked()
  await user.click(screen.getByRole("button", { name: "Save" }))
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  await waitFor(() => expect(trigger).toHaveFocus())
  expect(save.mock.calls).toEqual([[true], [true]])
  await open()
  expect(screen.getByRole("switch")).toBeChecked()
  expect(hephaestusApi.getConfig).toHaveBeenCalledTimes(configReads)
  expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(1)
})

it("keeps settings mounted during revalidation and focuses sign-in after logout", async () => {
  const signedIn = await hephaestusApi.getConfig()
  const user = renderPanel()
  await screen.findByText("example-job")
  await user.click(screen.getByRole("button", { name: "Cluster settings" }))
  const toggle = screen.getByRole("switch", { name: "MCP & Skills" })
  await user.click(toggle)

  let finishRefresh!: (status: typeof signedIn) => void
  vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(
    new Promise((resolve) => {
      finishRefresh = resolve
    })
  )
  await act(async () => window.dispatchEvent(new Event("focus")))
  expect(toggle).toBeChecked()
  expect(screen.getByRole("switch")).toBe(toggle)
  await act(async () => finishRefresh(signedIn))
  expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(1)
  expect(screen.getByRole("switch")).toBe(toggle)

  vi.mocked(hephaestusApi.getConfig).mockResolvedValueOnce({
    ...signedIn,
    signed_in: false,
  })
  await act(async () => window.dispatchEvent(new Event("focus")))
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Sign in" })).toHaveFocus()
  )
  expect(screen.queryByRole("button", { name: "Cluster settings" })).toBeNull()
  expect(hephaestusApi.setAutoInjectMcp).not.toHaveBeenCalled()
})

it("restores cached results on reentry while the account is being checked", async () => {
  const first = renderPanel()
  expect(await screen.findByText("example-job")).toBeVisible()
  first.unmount()

  const account = await hephaestusApi.getConfig()
  let verify!: (state: typeof account) => void
  vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(
    new Promise((resolve) => {
      verify = resolve
    })
  )
  vi.mocked(hephaestusApi.listJobs).mockRejectedValueOnce(
    new Error("Jobs offline")
  )
  renderPanel()
  expect(screen.getByText("example-job")).toBeVisible()
  await act(async () => verify(account))
  expect(await screen.findByText("Jobs offline")).toBeVisible()
  expect(screen.getByText("example-job")).toBeVisible()
})

it.each([true, false])(
  "retries the first Jobs load invalidated by focus with verification pending=%s",
  async (verificationPending) => {
    const account = await hephaestusApi.getConfig()
    let finishJobs!: (jobs: typeof overview.jobs) => void
    let verify!: (state: typeof account) => void
    vi.mocked(hephaestusApi.getQuota).mockReturnValue(new Promise(() => {}))
    vi.mocked(hephaestusApi.listJobs).mockReturnValueOnce(
      new Promise((resolve) => {
        finishJobs = resolve
      })
    )
    renderPanel()
    await waitFor(() => expect(hephaestusApi.listJobs).toHaveBeenCalledOnce())
    vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(
      new Promise((resolve) => {
        verify = resolve
      })
    )
    await act(async () => window.dispatchEvent(new Event("focus")))
    if (!verificationPending) await act(async () => verify(account))
    await act(async () =>
      finishJobs([{ name: "stale-job", status: "Running" }])
    )
    if (verificationPending) {
      expect(hephaestusApi.listJobs).toHaveBeenCalledOnce()
      await act(async () => verify(account))
    }
    expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(2)
    expect(await screen.findByText("example-job")).toBeVisible()
    expect(screen.queryByText("stale-job")).not.toBeInTheDocument()
  }
)

it("polls 15 seconds after the last request settles and stops on exit", async () => {
  vi.useFakeTimers()
  try {
    let fail!: (error: Error) => void
    vi.mocked(hephaestusApi.listJobs).mockReturnValueOnce(
      new Promise((_, reject) => {
        fail = reject
      })
    )
    const panel = renderPanel()
    await act(async () => vi.advanceTimersByTimeAsync(45_000))
    expect(hephaestusApi.listVolumes).toHaveBeenCalledTimes(1)
    await act(async () => fail(new Error("Jobs offline")))
    expect(screen.getByRole("alert")).toHaveTextContent("Jobs offline")
    expect(screen.getByRole("tablist")).toBeVisible()
    await act(async () => vi.advanceTimersByTimeAsync(14_999))
    expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(1)
    await act(async () => vi.advanceTimersByTimeAsync(1))
    expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(2)
    expect(screen.getByText("example-job")).toBeVisible()
    panel.unmount()
    await act(async () => vi.advanceTimersByTimeAsync(30_000))
    expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(2)
  } finally {
    vi.useRealTimers()
  }
})

it("retains results while refreshing and ignores superseded and old-account responses", async () => {
  const panel = renderPanel()
  await screen.findByText("example-job")
  type Jobs = Awaited<ReturnType<typeof hephaestusApi.listJobs>>
  let finishOld!: (jobs: Jobs) => void
  let finishAccount!: (jobs: Jobs) => void
  const jobs = vi.mocked(hephaestusApi.listJobs)
  jobs.mockReturnValueOnce(
    new Promise((resolve) => {
      finishOld = resolve
    })
  )
  const refresh = () =>
    panel.click(screen.getByRole("button", { name: "Refresh" }))
  await refresh()
  expect(screen.getByText("example-job")).toBeVisible()
  expect(screen.getByRole("tablist")).toBeVisible()
  expect(within(screen.getByRole("tabpanel")).queryByRole("status")).toBeNull()
  jobs.mockResolvedValueOnce([{ name: "new-job", status: "Running" }])
  await refresh()
  expect(await screen.findByText("new-job")).toBeVisible()
  await act(async () => finishOld(overview.jobs))
  expect(screen.queryByText("example-job")).toBeNull()

  jobs.mockReturnValueOnce(
    new Promise((resolve) => {
      finishAccount = resolve
    })
  )
  await refresh()
  const account = await hephaestusApi.getConfig()
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    ...account,
    username: "another-user",
  })
  jobs.mockResolvedValue([])
  await act(async () => window.dispatchEvent(new Event("focus")))
  expect(await screen.findByText("another-user")).toBeVisible()
  expect(screen.queryByText("new-job")).toBeNull()
  await act(async () => finishAccount(overview.jobs))
  expect(screen.queryByText("example-job")).toBeNull()
})

it("refreshes the current view when a resource action completes after reentry", async () => {
  const first = renderPanel()
  await screen.findByText("example-job")
  let finish!: () => void
  vi.mocked(hephaestusApi.cancelJob).mockImplementationOnce(
    () =>
      new Promise<void>((resolve) => {
        finish = resolve
      })
  )
  await first.click(screen.getByRole("button", { name: "Cancel job" }))
  first.unmount()
  renderPanel()
  await waitFor(() => expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(2))
  expect(screen.getByText("example-job")).toBeVisible()
  vi.mocked(hephaestusApi.listJobs).mockResolvedValue([])
  await act(async () => finish())
  expect(screen.queryByText("example-job")).toBeNull()
})

it("waits for account verification before refreshing after a mutation", async () => {
  const panel = renderPanel()
  await screen.findByText("example-job")
  const account = await hephaestusApi.getConfig()
  let finish!: () => void
  let verify!: (value: typeof account) => void
  vi.mocked(hephaestusApi.cancelJob).mockReturnValueOnce(
    new Promise<void>((resolve) => {
      finish = resolve
    })
  )
  await panel.click(screen.getByRole("button", { name: "Cancel job" }))
  const jobs = vi.mocked(hephaestusApi.listJobs)
  // Start a read before revalidation so its response can arrive during it.
  let finishRead!: () => void
  jobs.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finishRead = () => resolve([{ name: "stale-job", status: "Running" }])
      })
  )
  await panel.click(screen.getByRole("button", { name: "Refresh" }))
  vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(
    new Promise((resolve) => {
      verify = resolve
    })
  )
  await act(async () => window.dispatchEvent(new Event("focus")))
  jobs.mockResolvedValue([{ name: "other-job", status: "Running" }])
  await act(async () => finishRead())
  expect(screen.queryByText("stale-job")).toBeNull()
  expect(screen.getByText("example-job")).toBeVisible()
  await act(async () => finish())
  expect(jobs).toHaveBeenCalledTimes(2)
  expect(screen.queryByText("other-job")).toBeNull()
  await act(async () => verify({ ...account, username: "another-user" }))
  expect(await screen.findByText("other-job")).toBeVisible()
  expect(screen.queryByText("example-job")).toBeNull()
  expect(jobs).toHaveBeenCalledTimes(3)
})

it("preserves the polling deadline across focus checks and polls when an overdue check finishes", async () => {
  vi.useFakeTimers()
  try {
    renderPanel()
    const advance = (ms: number) =>
      act(async () => vi.advanceTimersByTimeAsync(ms))
    const focus = () =>
      act(async () => window.dispatchEvent(new Event("focus")))
    const jobs = vi.mocked(hephaestusApi.listJobs)
    await advance(0)
    const account = await hephaestusApi.getConfig()
    for (let i = 0; i < 2; i++) {
      await advance(5_000)
      await focus()
    }
    await advance(5_000)
    expect(jobs).toHaveBeenCalledTimes(2)
    let verify!: (value: typeof account) => void
    vi.mocked(hephaestusApi.getConfig).mockReturnValueOnce(
      new Promise((resolve) => {
        verify = resolve
      })
    )
    await advance(14_000)
    await focus()
    await advance(2_000)
    expect(jobs).toHaveBeenCalledTimes(2)
    await act(async () => verify(account))
    expect(jobs).toHaveBeenCalledTimes(3)
  } finally {
    vi.useRealTimers()
  }
})

it("revalidates on reentry and recovers from a failed account refresh", async () => {
  const first = renderPanel()
  expect(await screen.findByText("example-job")).toBeVisible()
  first.unmount()

  vi.mocked(hephaestusApi.getConfig).mockRejectedValueOnce(
    new Error("Account unavailable")
  )
  const second = renderPanel()
  expect(await screen.findByText("Account unavailable")).toBeVisible()
  expect(screen.queryByText("example-job")).toBeNull()
  expect(hephaestusApi.listJobs).toHaveBeenCalledTimes(1)

  await second.click(screen.getByRole("button", { name: "Refresh" }))
  expect(await screen.findByText("example-job")).toBeVisible()

  const current = await hephaestusApi.getConfig()
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    ...current,
    config: { ...current.config, server_url: "https://other.example" },
    signed_in: false,
  })
  act(() => window.dispatchEvent(new Event("focus")))
  expect(await screen.findByText("Please sign in")).toBeVisible()
  expect(screen.queryByText("example-job")).toBeNull()
  expect(screen.queryByRole("button", { name: "Cluster settings" })).toBeNull()
})

it("opens the shared sign-in dialog and updates the panel on account changes", async () => {
  const signedIn = await hephaestusApi.getConfig()
  const signedOut = { ...signedIn, signed_in: false }
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue(signedOut)
  mockResources(overview)

  const user = renderPanel()
  expect(await screen.findByText("Please sign in")).toBeVisible()
  expect(
    document.querySelector('img[src="/avatars/default.svg"]')
  ).toBeVisible()
  expect(screen.queryByRole("textbox", { name: "Server URL" })).toBeNull()
  expect(hephaestusApi.getQuota).not.toHaveBeenCalled()

  await user.click(screen.getByRole("button", { name: "Sign in" }))
  const dialog = within(screen.getByRole("dialog", { name: "Sign in" }))
  expect(dialog.getByRole("textbox", { name: "Server URL" })).toHaveValue(
    server
  )
  expect(dialog.getByRole("button", { name: "Connect" })).toBeEnabled()
  await user.keyboard("{Escape}")

  const { result } = renderHook(useHephaestusAccount, {
    wrapper: ({ children }) => (
      <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
        {children}
      </NextIntlClientProvider>
    ),
  })
  async function changeAccount(detail: typeof signedIn) {
    vi.mocked(hephaestusApi.getConfig).mockResolvedValue(detail)
    await act(() => result.current.refresh())
  }

  await changeAccount(signedIn)
  expect(await screen.findByText("example-job")).toBeVisible()
  expect(screen.queryByText("Please sign in")).toBeNull()
  expect(screen.queryByRole("textbox", { name: "Server URL" })).toBeNull()
  expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull()
  expect(screen.queryByRole("switch")).toBeNull()

  await changeAccount(signedOut)
  expect(screen.getByRole("button", { name: "Sign in" })).toBeVisible()
  expect(screen.queryByText("example-job")).toBeNull()
})

it("shows the quota and refreshes the job list on a server without storage or billing", async () => {
  vi.mocked(hephaestusApi.listJobs)
    .mockResolvedValueOnce(overview.jobs)
    .mockResolvedValue([])
  vi.mocked(hephaestusApi.getJobLogs).mockResolvedValue("example output")

  const user = renderPanel()

  expect(await screen.findByText("example-job")).toBeVisible()
  expect(screen.getByText("Job")).toBeVisible()
  for (const name of ["Volumes", "Secrets"]) {
    await user.click(screen.getByRole("tab", { name }))
    expect(screen.getByText(enMessages.Compute.unavailable)).toBeVisible()
  }
  await user.click(screen.getByRole("tab", { name: "Jobs" }))
  expect(screen.getByText("2 / 8")).toBeVisible()
  await user.click(screen.getByRole("button", { name: "Logs" }))
  expect(await screen.findByText("example output")).toBeVisible()
  await user.keyboard("{Escape}")
  await user.click(screen.getByRole("button", { name: "Cancel job" }))
  expect(hephaestusApi.cancelJob).toHaveBeenCalledWith("example-job")
  await waitFor(() =>
    expect(screen.queryByText("example-job")).not.toBeInTheDocument()
  )
})

it("shows queued JobSets and HAMi reservations from Kueue", async () => {
  mockResources({
    ...overview,
    quota: {
      ...overview.quota,
      cluster_queue: {
        ...overview.quota.cluster_queue,
        pending_workloads: 3,
        admitted_workloads: 2,
        nominal_quota: { shared: { "nvidia.com/gpumem": "16384" } },
        reservation: { shared: { "nvidia.com/gpumem": "4096" } },
      },
    },
    jobs: [
      {
        name: "distributed-train",
        kind: "jobset",
        status: "Queued",
        flavor: "shared",
      },
    ],
  })

  renderPanel()

  const job = await screen.findByRole("listitem")
  expect(within(job).getByText("distributed-train")).toBeVisible()
  expect(within(job).getByText("JobSet")).toBeVisible()
  expect(within(job).getByText("Queued")).toBeVisible()
  expect(within(job).getByText("shared")).toBeVisible()
  expect(screen.getByText("3 queued")).toBeVisible()
  expect(screen.getByText("2 admitted")).toBeVisible()
  expect(screen.getByText("nvidia.com/gpumem")).toBeVisible()
  expect(screen.getByText(/4096 reserved/)).toBeVisible()
})

it("updates logs while the dialog is open and stops when it closes", async () => {
  mockResources(overview)
  vi.mocked(hephaestusApi.getJobLogs)
    .mockResolvedValueOnce("first line")
    .mockResolvedValue("first line\nsecond line")

  renderPanel()
  const button = await screen.findByRole("button", { name: "Logs" })

  vi.useFakeTimers()
  try {
    await act(async () => button.click())
    expect(screen.getByText("first line")).toBeVisible()
    await act(async () => vi.advanceTimersByTimeAsync(2_000))
    expect(screen.getByText(/second line/)).toBeVisible()

    await act(async () =>
      within(screen.getByRole("dialog"))
        .getByRole("button", { name: "Close" })
        .click()
    )
    await act(async () => vi.advanceTimersByTimeAsync(2_000))
    expect(hephaestusApi.getJobLogs).toHaveBeenCalledTimes(2)
  } finally {
    vi.useRealTimers()
  }
})

it("shows balance and secret metadata while managing volumes", async () => {
  const volume = {
    name: "training",
    size: "20Gi",
    storage_class: "standard",
    access_mode: "ReadWriteOnce",
    phase: "Bound",
    created_at: "2026-10-01T00:00:00Z",
    mounted_by: null,
  }
  const modern = {
    ...overview,
    billing: {
      balance_micros: -750_000,
      currency: "USD",
      billing_state: "warning",
      billing_mode: "prepaid",
    },
    volumes: [volume],
    secrets: [
      {
        name: "registry",
        keys: ["TOKEN"],
        created_at: "2026-10-01T00:00:00Z",
        updated_at: "2026-10-01T00:00:00Z",
        value: "must never be rendered",
      },
    ],
  }
  mockResources(modern)
  const snapshot = await hephaestusApi.getConfig()
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    ...snapshot,
    billing: modern.billing,
  })
  vi.mocked(hephaestusApi.deleteVolume).mockImplementation(async () => {
    mockResources({
      ...modern,
      volumes: [],
    })
  })
  vi.mocked(hephaestusApi.createVolume).mockResolvedValue(volume)

  const user = renderPanel()
  expect(await screen.findByText("-$0.75 · Warning")).toBeVisible()
  await user.click(screen.getByRole("tab", { name: "Secrets" }))
  expect(screen.getByText("registry")).toBeVisible()
  expect(screen.getByText("TOKEN")).toBeVisible()
  expect(screen.queryByText("must never be rendered")).toBeNull()

  await user.click(screen.getByRole("tab", { name: "Volumes" }))
  expect(screen.getByText("training")).toBeVisible()
  expect(screen.getByText("20Gi")).toBeVisible()
  await user.click(screen.getByRole("button", { name: "Delete" }))
  await waitFor(() => expect(screen.queryByText("training")).toBeNull())
  expect(hephaestusApi.deleteVolume).toHaveBeenCalledWith("training")

  await user.click(screen.getByRole("button", { name: "Create volume" }))
  const form = within(screen.getByRole("dialog"))
  await user.type(form.getByRole("textbox", { name: "Name" }), "data")
  await user.type(form.getByRole("textbox", { name: "Size" }), "10Gi")
  await user.click(form.getByRole("button", { name: "Create volume" }))
  expect(hephaestusApi.createVolume).toHaveBeenCalledWith({
    name: "data",
    size: "10Gi",
  })
})

it("stops, starts and resizes a DevPod and opens its app", async () => {
  const pod = {
    name: "studio",
    status: "Running",
    flavor: "cpu-small",
    stop_reason: "",
    ports: [8888],
  }
  const modern = {
    ...overview,
    devpods: [
      pod,
      {
        name: "inactive",
        status: "Stopped",
        stop_reason: "idle",
        ports: [6006],
      },
    ],
    flavors: [
      { name: "cpu-small", supported_kinds: ["devpod"] },
      { name: "gpu-large", supported_kinds: ["devpod"] },
    ],
  }
  mockResources(modern)
  vi.mocked(hephaestusApi.stopDevpod).mockImplementation(async () => {
    mockResources({
      ...modern,
      devpods: [{ ...pod, status: "Stopped", stop_reason: "manual" }],
    })
  })
  vi.mocked(hephaestusApi.startDevpod).mockImplementation(async () => {
    mockResources(modern)
  })

  const user = renderPanel()
  await user.click(await screen.findByRole("tab", { name: "DevPods" }))
  expect(screen.getByText("Idle stopped")).toBeVisible()
  await user.click(screen.getByRole("button", { name: "Open TensorBoard" }))
  expect(openUrl).toHaveBeenCalledWith(
    `${server}/auth/login?next=%2Fauth%2Fapp-redirect%3Fdevpod%3Dinactive%26port%3D6006`
  )
  await user.click(screen.getByRole("button", { name: "Open Jupyter" }))
  expect(openUrl).toHaveBeenCalledWith(
    `${server}/auth/login?next=%2Fauth%2Fapp-redirect%3Fdevpod%3Dstudio%26port%3D8888`
  )
  await user.click(screen.getByRole("button", { name: "Stop DevPod" }))
  expect(hephaestusApi.stopDevpod).toHaveBeenCalledWith("studio")
  expect(await screen.findByText("Manually stopped")).toBeVisible()
  await user.click(screen.getByRole("button", { name: "Start DevPod" }))
  expect(hephaestusApi.startDevpod).toHaveBeenCalledWith("studio")
  const studio = screen.getByText("studio").closest("li")
  expect(studio).not.toBeNull()
  if (!studio) throw Error("Studio is missing from the DevPod list")
  expect(hephaestusApi.listFlavors).not.toHaveBeenCalled()
  await user.click(
    within(studio).getByRole("button", { name: "Resize DevPod" })
  )
  const form = within(screen.getByRole("dialog"))
  await user.selectOptions(
    form.getByRole("combobox", { name: "Flavor" }),
    "gpu-large"
  )
  await user.click(form.getByRole("button", { name: "Resize DevPod" }))
  expect(hephaestusApi.resizeDevpod).toHaveBeenCalledWith("studio", "gpu-large")
})

it("opens a terminal for a running DevPod and an idle-stopped DevPod", async () => {
  mockResources({
    ...overview,
    devpods: [
      { name: "studio", status: "Running", stop_reason: "" },
      { name: "idle-pod", status: "Stopped", stop_reason: "idle" },
      { name: "queued-pod", status: "Queued", stop_reason: "" },
    ],
  })

  const user = renderPanel()
  await user.click(await screen.findByRole("tab", { name: "DevPods" }))
  const terminalButtons = screen.getAllByRole("button", {
    name: "Open terminal",
  })
  expect(terminalButtons).toHaveLength(2)
  for (const button of terminalButtons) await user.click(button)
  expect(createDevpodTerminal.mock.calls).toEqual([["studio"], ["idle-pod"]])
})
