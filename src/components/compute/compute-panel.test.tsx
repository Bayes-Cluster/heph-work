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
import { beforeEach, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import { hephaestusApi, type HephaestusOverview } from "@/lib/hephaestus"
import { openUrl } from "@/lib/platform"
let ComputePanel: typeof import("./compute-panel").ComputePanel
let ClusterChromeActions: typeof import("./cluster-chrome-actions").ClusterChromeActions
let useHephaestusAccount: typeof import("@/hooks/use-hephaestus-account").useHephaestusAccount

vi.mock("@/lib/hephaestus", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/hephaestus")>()),
  hephaestusApi: {
    getConfig: vi.fn(),
    setAutoInjectMcp: vi.fn(),
    getOverview: vi.fn(),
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
const overview: HephaestusOverview = {
  me: { username: "user", groups: [], namespace: "compute" },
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
  ;({ ComputePanel } = await import("./compute-panel"))
  ;({ ClusterChromeActions } = await import("./cluster-chrome-actions"))
  ;({ useHephaestusAccount } = await import("@/hooks/use-hephaestus-account"))
  vi.clearAllMocks()
  vi.mocked(hephaestusApi.getConfig)
    .mockReset()
    .mockResolvedValue({
      config: {
        server_url: server,
        heph_bin: "heph",
        auto_inject_mcp: false,
        enabled: true,
      },
      signed_in: true,
    })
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

it("discards Cluster settings drafts and retries a failed local save", async () => {
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue(overview)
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
  expect(hephaestusApi.getOverview).toHaveBeenCalledTimes(1)
})

it("keeps settings mounted during revalidation and focuses sign-in after logout", async () => {
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue(overview)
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
  expect(hephaestusApi.getOverview).toHaveBeenCalledTimes(1)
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

it("revalidates on reentry and recovers from a failed account refresh", async () => {
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue(overview)
  const first = renderPanel()
  expect(await screen.findByText("example-job")).toBeVisible()
  first.unmount()

  vi.mocked(hephaestusApi.getConfig).mockRejectedValueOnce(
    new Error("Account unavailable")
  )
  const second = renderPanel()
  expect(await screen.findByText("Account unavailable")).toBeVisible()
  expect(screen.queryByText("example-job")).toBeNull()
  expect(hephaestusApi.getOverview).toHaveBeenCalledTimes(1)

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
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue(overview)

  const user = renderPanel()
  expect(await screen.findByText("Please sign in")).toBeVisible()
  expect(
    document.querySelector('img[src="/avatars/default.svg"]')
  ).toBeVisible()
  expect(screen.queryByRole("textbox", { name: "Server URL" })).toBeNull()
  expect(hephaestusApi.getOverview).not.toHaveBeenCalled()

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
  vi.mocked(hephaestusApi.getOverview)
    .mockResolvedValueOnce({
      ...overview,
      billing: null,
      volumes: null,
      secrets: null,
    })
    .mockResolvedValue({ ...overview, jobs: [] })
  vi.mocked(hephaestusApi.getJobLogs).mockResolvedValue("example output")

  const user = renderPanel()

  expect(await screen.findByText("example-job")).toBeVisible()
  expect(screen.getByText("Job")).toBeVisible()
  expect(screen.queryByRole("tab", { name: "Volumes" })).toBeNull()
  expect(screen.queryByRole("tab", { name: "Secrets" })).toBeNull()
  expect(screen.getByText("2 / 8")).toBeVisible()
  await user.click(screen.getByRole("button", { name: "Logs" }))
  expect(await screen.findByText("example output")).toBeVisible()
  const account = await hephaestusApi.getConfig()
  vi.mocked(hephaestusApi.getConfig).mockResolvedValueOnce(account)
  await act(async () => window.dispatchEvent(new Event("focus")))
  expect(screen.getByText("example output")).toBeVisible()
  expect(hephaestusApi.getJobLogs).toHaveBeenCalledTimes(1)
  await user.keyboard("{Escape}")
  await user.click(screen.getByRole("button", { name: "Cancel job" }))
  expect(hephaestusApi.cancelJob).toHaveBeenCalledWith("example-job")
  await waitFor(() =>
    expect(screen.queryByText("example-job")).not.toBeInTheDocument()
  )
})

it("shows queued JobSets and HAMi reservations from Kueue", async () => {
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue({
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
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue(overview)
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
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue(modern)
  vi.mocked(hephaestusApi.deleteVolume).mockImplementation(async () => {
    vi.mocked(hephaestusApi.getOverview).mockResolvedValue({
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
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue(modern)
  vi.mocked(hephaestusApi.stopDevpod).mockImplementation(async () => {
    vi.mocked(hephaestusApi.getOverview).mockResolvedValue({
      ...modern,
      devpods: [{ ...pod, status: "Stopped", stop_reason: "manual" }],
    })
  })
  vi.mocked(hephaestusApi.startDevpod).mockImplementation(async () => {
    vi.mocked(hephaestusApi.getOverview).mockResolvedValue(modern)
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
  vi.mocked(hephaestusApi.getOverview).mockResolvedValue({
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
