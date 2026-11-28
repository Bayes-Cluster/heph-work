import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import { hephaestusApi } from "@/lib/hephaestus"
import { ComputePanel } from "./compute-panel"

vi.mock("@/lib/hephaestus", () => ({
  hephaestusApi: {
    getConfig: vi.fn(),
    getOverview: vi.fn(),
    cancelJob: vi.fn(),
    getJobLogs: vi.fn(),
  },
}))

it("shows the quota and refreshes the job list after cancellation", async () => {
  const user = userEvent.setup()
  const queue = {
    name: "queue",
    pending_workloads: 0,
    reserving_workloads: 0,
    admitted_workloads: 0,
  }
  const overview = {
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
  vi.mocked(hephaestusApi.getConfig).mockResolvedValue({
    config: {
      server_url: "https://compute.example.org",
      heph_bin: "heph",
      auto_inject_mcp: false,
      enabled: true,
    },
    signed_in: true,
  })
  vi.mocked(hephaestusApi.getOverview)
    .mockResolvedValueOnce(overview)
    .mockResolvedValue({ ...overview, jobs: [] })
  vi.mocked(hephaestusApi.getJobLogs).mockResolvedValue("example output")

  render(
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
      <ComputePanel />
    </NextIntlClientProvider>
  )

  expect(await screen.findByText("example-job")).toBeVisible()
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
