import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/api", () => ({
  getFeedbackSettings: vi.fn(),
  setFeedbackSettings: vi.fn(),
  getQuestionSettings: vi.fn(),
  setQuestionSettings: vi.fn(),
  getSessionInfoSettings: vi.fn(),
  setSessionInfoSettings: vi.fn(),
  getChatAuthoringSettings: vi.fn(),
  setChatAuthoringSettings: vi.fn(),
}))

vi.mock("@/lib/computer/computer-api", () => ({
  getComputerToolsSettings: vi.fn(),
  setComputerToolsEnabled: vi.fn(),
  useComputerAvailable: () => false,
}))

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

// Capture the change-event handlers so a test can play a remote write back.
// Keyed by event: the panel listens for two broadcasts (create-from-chat and
// Computer Use), and a single slot would quietly hand one test's payload to
// the other one's handler.
const handlers = new Map<string, (p: unknown) => void>()
const unsubscribeSpy = vi.fn()
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn((event: string, handler: (p: unknown) => void) => {
    handlers.set(event, handler)
    return Promise.resolve(unsubscribeSpy)
  }),
}))
const authoringHandler = () => handlers.get("chat-authoring-settings://changed")
const computerToolsHandler = () =>
  handlers.get("computer-tools-settings://changed")

// Avoid mutating the shared module cache across tests.
vi.mock("@/hooks/use-feedback-enabled", () => ({
  primeFeedbackEnabled: vi.fn(),
}))

import { AgentToolsSettingsSection } from "./agent-tools-settings"
import enMessages from "@/i18n/messages/en.json"
import {
  getChatAuthoringSettings,
  getFeedbackSettings,
  getQuestionSettings,
  getSessionInfoSettings,
  setChatAuthoringSettings,
  setFeedbackSettings,
  setQuestionSettings,
  setSessionInfoSettings,
} from "@/lib/api"
import { primeFeedbackEnabled } from "@/hooks/use-feedback-enabled"
import {
  getComputerToolsSettings,
  setComputerToolsEnabled,
} from "@/lib/computer/computer-api"

const mockGetFeedback = vi.mocked(getFeedbackSettings)
const mockSetFeedback = vi.mocked(setFeedbackSettings)
const mockGetQuestion = vi.mocked(getQuestionSettings)
const mockSetQuestion = vi.mocked(setQuestionSettings)
const mockGetSessionInfo = vi.mocked(getSessionInfoSettings)
const mockSetSessionInfo = vi.mocked(setSessionInfoSettings)
const mockGetChat = vi.mocked(getChatAuthoringSettings)
const mockSetChat = vi.mocked(setChatAuthoringSettings)
const mockPrime = vi.mocked(primeFeedbackEnabled)
const mockGetComputer = vi.mocked(getComputerToolsSettings)
const mockSetComputer = vi.mocked(setComputerToolsEnabled)

const LABELS = {
  feedback: "Live Feedback",
  question: "Ask user question",
  sessionInfo: "Get session info",
  computer: "See and use your desktop's windows",
  automations: "Create automations",
  workTasks: "Create to-do tasks",
} as const

function renderWithIntl() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AgentToolsSettingsSection />
    </NextIntlClientProvider>
  )
}

/**
 * Waits for the initial load to land. The switches are on screen from the
 * first render, showing the defaults and locked, so finding one says nothing
 * about the load, and a click on a locked one is dropped. Whether the load's
 * render beats a `findBy*` is down to event-loop timing, which a busy CI
 * runner loses now and then. The feedback switch hangs off no other switch,
 * so only the load or a save locks it.
 */
function loaded() {
  return waitFor(() =>
    expect(screen.getByLabelText(LABELS.feedback)).toBeEnabled()
  )
}

/** Every endpoint resolves; each `set*` echoes what it was handed. */
function primeBackend(
  overrides: {
    feedback?: boolean
    question?: boolean
    sessionInfo?: boolean
    computer?: boolean
    automations?: boolean
    workTasks?: boolean
  } = {}
) {
  const {
    feedback = false,
    question = true,
    sessionInfo = true,
    computer = false,
    automations = false,
    workTasks = false,
  } = overrides
  mockGetFeedback.mockResolvedValue({ enabled: feedback })
  mockGetQuestion.mockResolvedValue({ enabled: question })
  mockGetSessionInfo.mockResolvedValue({ enabled: sessionInfo })
  mockGetChat.mockResolvedValue({
    automations_enabled: automations,
    work_tasks_enabled: workTasks,
  })
  mockSetFeedback.mockImplementation(async (next) => next)
  mockSetQuestion.mockImplementation(async (next) => next)
  mockSetSessionInfo.mockImplementation(async (next) => next)
  mockSetChat.mockImplementation(async (next) => next)
  // The computer record carries two more settings this panel never edits;
  // they come back as stored.
  mockGetComputer.mockResolvedValue({
    enabled: computer,
    grantTtlMinutes: 45,
    blocklist: ["com.example.vault"],
    blocklistRemoved: [],
    blocklistDefaults: [],
    stopShortcut: "Control+Alt+Escape",
    showIndicator: true,
    allowForeground: false,
    defaultDelivery: "background",
  })
  mockSetComputer.mockImplementation(async (enabled) => ({
    enabled,
    grantTtlMinutes: 45,
    blocklist: ["com.example.vault"],
    blocklistRemoved: [],
    blocklistDefaults: [],
    stopShortcut: "Control+Alt+Escape",
    showIndicator: true,
    allowForeground: false,
    defaultDelivery: "background",
  }))
}

beforeEach(() => {
  vi.clearAllMocks()
  // The handlers belong to the unmounted render, not to the next one.
  handlers.clear()
})

describe("AgentToolsSettingsSection", () => {
  it("shows one switch per tool, each reflecting its own endpoint", async () => {
    primeBackend({ feedback: true, sessionInfo: false, workTasks: true })

    renderWithIntl()
    await loaded()

    expect(screen.getByLabelText(LABELS.feedback)).toHaveAttribute(
      "data-state",
      "checked"
    )
    expect(screen.getByLabelText(LABELS.question)).toHaveAttribute(
      "data-state",
      "checked"
    )
    expect(screen.getByLabelText(LABELS.sessionInfo)).toHaveAttribute(
      "data-state",
      "unchecked"
    )
    expect(screen.getByLabelText(LABELS.automations)).toHaveAttribute(
      "data-state",
      "unchecked"
    )
    expect(screen.getByLabelText(LABELS.workTasks)).toHaveAttribute(
      "data-state",
      "checked"
    )
  })

  it("saves only the group the user changed", async () => {
    primeBackend()

    renderWithIntl()
    await loaded()

    fireEvent.click(screen.getByLabelText(LABELS.question))
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => {
      expect(mockSetQuestion).toHaveBeenCalledWith({ enabled: false })
    })
    // The other three endpoints hold values this panel never touched; writing
    // them back would republish state the user didn't ask to change.
    expect(mockSetFeedback).not.toHaveBeenCalled()
    expect(mockSetSessionInfo).not.toHaveBeenCalled()
    expect(mockSetChat).not.toHaveBeenCalled()
  })

  it("writes both create-from-chat flags together and primes the feedback cache", async () => {
    primeBackend()

    renderWithIntl()
    await loaded()

    fireEvent.click(screen.getByLabelText(LABELS.feedback))
    fireEvent.click(screen.getByLabelText(LABELS.automations))
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => {
      expect(mockSetChat).toHaveBeenCalledWith({
        automations_enabled: true,
        work_tasks_enabled: false,
      })
    })
    expect(mockSetFeedback).toHaveBeenCalledWith({ enabled: true })
    // Open conversations show/hide the feedback bar off this cached flag.
    expect(mockPrime).toHaveBeenCalledWith(true)
  })

  /** The status-bar heph-work-mcp popover writes these same two flags one key at a
   * time. Save here writes the PAIR whenever either is dirty, so a form left
   * open across such a write must adopt the new value for the switch the user
   * never touched — otherwise saving the other one reverts it. */
  it("adopts a remote create-from-chat write instead of reverting it on save", async () => {
    primeBackend({ feedback: true })
    renderWithIntl()
    await waitFor(() =>
      expect(screen.getByLabelText(LABELS.feedback)).toBeChecked()
    )

    // Elsewhere (the popover), automations is switched on.
    act(() =>
      authoringHandler()?.({
        automations_enabled: true,
        work_tasks_enabled: false,
      })
    )
    await waitFor(() =>
      expect(screen.getByLabelText(LABELS.automations)).toBeChecked()
    )

    // The user now flips the OTHER switch here and saves.
    fireEvent.click(screen.getByLabelText(LABELS.workTasks))
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() =>
      expect(mockSetChat).toHaveBeenCalledWith({
        automations_enabled: true,
        work_tasks_enabled: true,
      })
    )
  })

  /** A switch the user already moved must not be yanked out from under them by
   * a remote write; their pending edit still wins on save. */
  it("keeps a pending local edit when a remote write lands", async () => {
    // `feedback: true` differs from the render-time default, so its switch
    // flipping on is the signal that the initial load has settled.
    primeBackend({ feedback: true })
    renderWithIntl()
    await waitFor(() =>
      expect(screen.getByLabelText(LABELS.feedback)).toBeChecked()
    )

    fireEvent.click(screen.getByLabelText(LABELS.automations))
    expect(screen.getByLabelText(LABELS.automations)).toBeChecked()

    act(() =>
      authoringHandler()?.({
        automations_enabled: false,
        work_tasks_enabled: false,
      })
    )
    await waitFor(() =>
      expect(screen.getByLabelText(LABELS.automations)).toBeChecked()
    )

    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() =>
      expect(mockSetChat).toHaveBeenCalledWith({
        automations_enabled: true,
        work_tasks_enabled: false,
      })
    )
    // Let the save settle before unmount, so its trailing state updates land
    // inside the test rather than after it.
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Save" })).toBeDisabled()
    )
  })

  /** A broadcast that lands while the initial reads are still in flight is the
   * newer fact — the load must not restore what it sampled before it. */
  it("does not let a slow initial load overwrite a broadcast", async () => {
    let releaseChat: (v: {
      automations_enabled: boolean
      work_tasks_enabled: boolean
    }) => void = () => {}
    primeBackend()
    mockGetChat.mockReturnValue(
      new Promise((resolve) => {
        releaseChat = resolve
      })
    )

    renderWithIntl()
    await waitFor(() => expect(authoringHandler()).toBeDefined())

    // The popover writes while the form's own reads are still pending.
    act(() =>
      authoringHandler()?.({
        automations_enabled: true,
        work_tasks_enabled: false,
      })
    )
    // ...and only now does the (older) read land.
    await act(async () => {
      releaseChat({ automations_enabled: false, work_tasks_enabled: false })
    })

    await waitFor(() =>
      expect(screen.getByLabelText(LABELS.automations)).toBeChecked()
    )
    fireEvent.click(screen.getByLabelText(LABELS.workTasks))
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() =>
      expect(mockSetChat).toHaveBeenCalledWith({
        automations_enabled: true,
        work_tasks_enabled: true,
      })
    )
  })

  it("keeps Save inert until something actually changes", async () => {
    primeBackend()

    renderWithIntl()
    await loaded()

    const save = screen.getByRole("button", { name: "Save" })
    expect(save).toBeDisabled()

    fireEvent.click(screen.getByLabelText(LABELS.sessionInfo))
    expect(save).toBeEnabled()
  })

  it("reports a failed group without blanking the rest, and won't write it back", async () => {
    primeBackend({ feedback: true })
    mockGetQuestion.mockRejectedValue(new Error("boom"))

    renderWithIntl()

    expect(await screen.findByRole("alert")).toHaveTextContent("boom")
    // Loaded groups still show what is stored…
    expect(screen.getByLabelText(LABELS.feedback)).toHaveAttribute(
      "data-state",
      "checked"
    )

    fireEvent.click(screen.getByLabelText(LABELS.sessionInfo))
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => {
      expect(mockSetSessionInfo).toHaveBeenCalledWith({ enabled: false })
    })
    // …and the group whose load failed is showing a default, not stored state,
    // so an untouched switch must not overwrite the backend with it.
    expect(mockSetQuestion).not.toHaveBeenCalled()
  })

  /** The computer switch rides its own narrow endpoint: saving it moves the
   * switch alone, never the grant timeout or blocklist stored beside it. */
  it("saves the computer switch through the switch-only writer", async () => {
    primeBackend({ computer: false })

    renderWithIntl()
    await loaded()

    const row = screen.getByLabelText(LABELS.computer)
    expect(row).toHaveAttribute("data-state", "unchecked")
    fireEvent.click(row)
    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => expect(mockSetComputer).toHaveBeenCalledWith(true))
    expect(mockSetComputer).toHaveBeenCalledTimes(1)
  })

  /** A popover toggle elsewhere moves this form's switch too, unless the
   * user has an edit of their own pending on it. */
  it("follows a computer switch flipped elsewhere", async () => {
    primeBackend({ computer: false })

    renderWithIntl()
    await loaded()

    const row = screen.getByLabelText(LABELS.computer)
    await waitFor(() => expect(computerToolsHandler()).toBeDefined())
    act(() => {
      computerToolsHandler()!({
        enabled: true,
        grantTtlMinutes: 45,
        blocklist: [],
        blocklistRemoved: [],
        blocklistDefaults: [],
      })
    })
    await waitFor(() => expect(row).toHaveAttribute("data-state", "checked"))
    // Converged, not dirty: nothing to save.
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled()
  })

  /** A broadcast about one record says nothing about another's read: a
   * computer-use write that lands during the initial load must not throw
   * away the chat authoring switches that load read. */
  it("yields only the broadcast record's fields to it during the initial load", async () => {
    let releaseChat: (v: {
      automations_enabled: boolean
      work_tasks_enabled: boolean
    }) => void = () => {}
    primeBackend()
    mockGetChat.mockReturnValue(
      new Promise((resolve) => {
        releaseChat = resolve
      })
    )

    renderWithIntl()
    await waitFor(() => expect(computerToolsHandler()).toBeDefined())
    act(() =>
      computerToolsHandler()?.({
        enabled: true,
        grantTtlMinutes: 45,
        blocklist: [],
        blocklistRemoved: [],
        blocklistDefaults: [],
      })
    )
    await act(async () => {
      releaseChat({ automations_enabled: true, work_tasks_enabled: false })
    })

    await waitFor(() =>
      expect(screen.getByLabelText(LABELS.automations)).toBeChecked()
    )
    expect(screen.getByLabelText(LABELS.computer)).toBeChecked()
  })

  /** A switch cannot move while a save is on its way — the answer would
   * overwrite the move without a trace. */
  it("locks the switches while saving", async () => {
    let finish: () => void = () => {}
    primeBackend({ computer: false })
    mockSetComputer.mockImplementationOnce(
      (enabled) =>
        new Promise((resolve) => {
          finish = () =>
            resolve({
              enabled,
              grantTtlMinutes: 45,
              blocklist: [],
              blocklistRemoved: [],
              blocklistDefaults: [],
              stopShortcut: "",
              showIndicator: true,
              allowForeground: false,
              defaultDelivery: "background",
            })
        })
    )

    renderWithIntl()
    await loaded()
    const row = screen.getByLabelText(LABELS.computer)
    fireEvent.click(row)
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() => expect(row).toBeDisabled())
    await act(async () => finish())
    await waitFor(() => expect(row).not.toBeDisabled())
    expect(row).toBeChecked()
  })
})
