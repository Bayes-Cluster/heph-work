import { expect, it, vi } from "vitest"
import { hephaestusApi } from "./hephaestus"
import { isDesktop, isRemoteDesktopMode } from "./transport"

const call = vi.hoisted(() => vi.fn())
vi.mock("./transport", () => ({
  getTransport: () => ({ call }),
  isDesktop: vi.fn(),
  isRemoteDesktopMode: vi.fn(),
}))

it.each([
  [true, false, "hephaestus_set_auto_inject_mcp"],
  [false, false, "hephaestus/set_auto_inject_mcp"],
  [true, true, "hephaestus/set_auto_inject_mcp"],
])(
  "sends only the persisted flag through the selected transport",
  async (desktop, remote, command) => {
    vi.mocked(isDesktop).mockReturnValue(desktop)
    vi.mocked(isRemoteDesktopMode).mockReturnValue(remote)
    call.mockReset().mockResolvedValue(false)

    await expect(hephaestusApi.setAutoInjectMcp(false)).resolves.toBe(false)
    expect(call).toHaveBeenCalledExactlyOnceWith(command, {
      autoInjectMcp: false,
    })
  }
)
