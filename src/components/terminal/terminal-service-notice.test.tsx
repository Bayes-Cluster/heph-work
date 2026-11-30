import { fireEvent, render, screen } from "@testing-library/react"
import { afterEach, beforeEach, expect, it, vi } from "vitest"
import { toast } from "sonner"
import { openUrl, subscribe } from "@/lib/platform"
import {
  TERMINAL_SERVICE_DETECTED_EVENT,
  type DetectedService,
} from "@/lib/terminal-services"
import { TerminalServiceNotice } from "./terminal-service-notice"

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))
vi.mock("sonner", () => ({ toast: vi.fn() }))
vi.mock("@/lib/platform", () => ({
  openUrl: vi.fn(),
  subscribe: vi.fn().mockResolvedValue(() => {}),
}))
vi.mock("@/lib/transport", () => ({
  isDesktop: () => false,
  isRemoteDesktopMode: () => false,
}))

const service: DetectedService = {
  url: "http://localhost:5173/app",
  origin: "http://localhost:5173",
  authority: "localhost:5173",
  ownerWindow: "web",
  source: "terminal",
  terminalId: "1",
}

beforeEach(() => vi.clearAllMocks())
afterEach(() => vi.unstubAllGlobals())

it.each([
  ["localhost", true],
  ["workspace.example.com", false],
])(
  "shows Open for web workspace %s only when it is local",
  (hostname, local) => {
    vi.stubGlobal("location", { hostname })
    const { unmount } = render(<TerminalServiceNotice />)
    const [event, onDetected] = vi.mocked(subscribe).mock.calls[0]
    expect(event).toBe(TERMINAL_SERVICE_DETECTED_EVENT)
    onDetected(service)

    expect(openUrl).not.toHaveBeenCalled()
    expect(toast).toHaveBeenCalledTimes(1)
    const action = vi.mocked(toast).mock.calls[0][1]?.action
    if (local) {
      if (!action || typeof action !== "object" || !("onClick" in action)) {
        throw new Error("Expected an Open action for the local service")
      }
      render(<button onClick={action.onClick}>{action.label}</button>)
      fireEvent.click(screen.getByRole("button", { name: "serviceOpen" }))
      expect(openUrl).toHaveBeenCalledWith(service.url)
    } else {
      expect(action).toBeUndefined()
    }
    unmount()
  }
)
