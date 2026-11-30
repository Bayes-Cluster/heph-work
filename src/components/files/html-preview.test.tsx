import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { expect, it, vi } from "vitest"

import type { FileWorkspaceTab } from "@/contexts/workspace-context"
vi.mock("@/lib/api", () => ({
  readWorkspaceFileBase64: () => Promise.resolve(""),
}))

import enMessages from "@/i18n/messages/en.json"

import { HtmlPreview } from "./html-preview"

function tab(id = "file:%2Ftmp%2Fa.html"): FileWorkspaceTab {
  return {
    id,
    kind: "file",
    folderId: null,
    title: "a.html",
    description: null,
    path: "/tmp/a.html",
    language: "html",
    content: "<!doctype html><title>Hello</title><p>hi</p>",
    loading: false,
  }
}

function renderPreview(t = tab()) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <HtmlPreview tab={t} rootPath={null} />
    </NextIntlClientProvider>
  )
}

it("renders HTML in a sandboxed iframe with scripts disabled", async () => {
  renderPreview()
  const frame = await screen.findByTitle("HTML preview")
  expect(frame).toHaveAttribute("sandbox", "")
  expect(frame.getAttribute("srcdoc")).toContain("<p>hi</p>")
})

it("enables scripts while keeping the iframe isolated", async () => {
  renderPreview()
  await screen.findByTitle("HTML preview")
  fireEvent.click(screen.getByRole("button", { name: "Enable scripts" }))
  const sandbox = screen.getByTitle("HTML preview").getAttribute("sandbox")
  expect(sandbox).toContain("allow-scripts")
  expect(sandbox).not.toContain("allow-same-origin")
})
