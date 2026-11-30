import { describe, expect, it } from "vitest"

import {
  buildEmbeddedReferenceUri,
  embeddedReferenceUriFor,
  isEmbeddedReferenceUri,
  parseHephWorkReferenceUri,
  refOfEmbeddedReferenceUri,
} from "./reference-uri"

describe("parseHephWorkReferenceUri", () => {
  it("returns null for non-reference schemes", () => {
    expect(parseHephWorkReferenceUri("https://example.com", "x")).toBeNull()
    expect(parseHephWorkReferenceUri("data:text/plain,abc", "x")).toBeNull()
    expect(parseHephWorkReferenceUri("heph-work://unknown/1", "x")).toBeNull()
  })

  it("parses a file uri, falling back to the basename when label is empty", () => {
    expect(
      parseHephWorkReferenceUri("file:///repo/deep/name.ts", "")
    ).toMatchObject({
      refType: "file",
      id: "name.ts",
      label: "name.ts",
      uri: "file:///repo/deep/name.ts",
      meta: { fileKind: "file" },
    })
  })

  it("parses an agent uri, stripping a leading @ from the label", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://agent/codex", "@Codex")
    ).toMatchObject({
      refType: "agent",
      id: "codex",
      label: "Codex",
      uri: "heph-work://agent/codex",
      meta: { agentType: "codex" },
    })
  })

  it("falls back to the agent type when the agent label is empty", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://agent/claude_code", "")
    ).toMatchObject({
      refType: "agent",
      id: "claude_code",
      label: "claude_code",
      meta: { agentType: "claude_code" },
    })
  })

  it("parses an assistant uri, stripping a leading @ from the label", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://assistant/3", "@Code Reviewer")
    ).toEqual({
      refType: "assistant",
      id: "3",
      label: "Code Reviewer",
      uri: "heph-work://assistant/3",
      meta: { assistantId: 3 },
    })
    expect(
      parseHephWorkReferenceUri("heph-work://assistant/12", "")?.label
    ).toBe("#12")
  })

  it("takes only the assistant ids the backend routes", () => {
    for (const uri of [
      "heph-work://assistant/0",
      "heph-work://assistant/03",
      "heph-work://assistant/abc",
      "heph-work://assistant/12345678901",
      "heph-work://assistant/3/extra",
    ]) {
      expect(parseHephWorkReferenceUri(uri, "@x")).toBeNull()
    }
  })

  it("parses a new-format session uri, recovering the agent type", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://session/codex_abc123", "My chat")
    ).toMatchObject({
      refType: "session",
      id: "codex_abc123",
      label: "My chat",
      uri: "heph-work://session/codex_abc123",
      meta: { agentType: "codex" },
    })
  })

  it("never splits an agent type on its first underscore", () => {
    // claude_code / open_code / kimi_code contain underscores; a naive first-`_`
    // split would yield "claude" / "open". The whole `<type>_<external_id>` is
    // the id and the full type is recovered by prefix match.
    expect(
      parseHephWorkReferenceUri("heph-work://session/claude_code_sess-9", "")
    ).toMatchObject({
      id: "claude_code_sess-9",
      meta: { agentType: "claude_code" },
    })
    expect(
      parseHephWorkReferenceUri("heph-work://session/open_code_x", "")?.meta
    ).toEqual({ agentType: "open_code" })
    expect(
      parseHephWorkReferenceUri("heph-work://session/kimi_code_y", "")?.meta
    ).toEqual({ agentType: "kimi_code" })
  })

  it("treats a legacy numeric session id as opaque (no agent icon)", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://session/123", "Login")
    ).toMatchObject({
      refType: "session",
      id: "123",
      label: "Login",
      uri: "heph-work://session/123",
      meta: null,
    })
  })

  it("treats a non-agent-prefixed token as a plain session id", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://session/randomtoken", "")
    ).toMatchObject({ refType: "session", id: "randomtoken", meta: null })
  })

  it("falls back to #id for an empty session label", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://session/123", "")?.label
    ).toBe("#123")
  })

  it("parses a commit uri, deriving the short hash", () => {
    expect(
      parseHephWorkReferenceUri(
        "heph-work://commit/%2Frepo@abc1234def5678",
        "abc1234"
      )
    ).toMatchObject({
      refType: "commit",
      id: "abc1234def5678",
      label: "abc1234",
      uri: "heph-work://commit/%2Frepo@abc1234def5678",
      meta: { shortHash: "abc1234" },
    })
  })

  it("parses a skill uri, moving the label's leading `/`·`$` into the prefix", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://skill/review", "/review")
    ).toMatchObject({
      refType: "skill",
      id: "review",
      label: "review",
      uri: "heph-work://skill/review",
      // The stripped trigger is kept so re-serializing the badge emits the
      // same `/review` token it was parsed from.
      meta: { invocationPrefix: "/" },
    })
    // The `$` prefix ($skill / Codex expert) is stripped — and kept — the same
    // way, so a `$deploy` token never re-serializes to `/deploy`.
    expect(
      parseHephWorkReferenceUri("heph-work://skill/deploy", "$deploy")
    ).toMatchObject({
      label: "deploy",
      meta: { invocationPrefix: "$" },
    })
  })

  it("falls back to the bare id for an empty skill label", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://skill/deploy", "")
    ).toMatchObject({
      label: "deploy",
      // No literal token to read a trigger from → serializer's `/` default.
      meta: null,
    })
  })

  it("parses an embedded-attachment uri as an inert file badge", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://embedded/9f3c-uuid", "report.pdf")
    ).toMatchObject({
      refType: "file",
      label: "report.pdf",
      uri: "heph-work://embedded/9f3c-uuid",
      meta: { fileKind: "file" },
    })
  })

  it("falls back to a generic label for an empty embedded-attachment label", () => {
    expect(
      parseHephWorkReferenceUri("heph-work://embedded/9f3c-uuid", "")?.label
    ).toBe("resource")
  })

  it("recognizes a freshly minted embedded reference uri", () => {
    const uri = buildEmbeddedReferenceUri()
    expect(isEmbeddedReferenceUri(uri)).toBe(true)
    expect(isEmbeddedReferenceUri("file:///heph-work-embedded/real.ts")).toBe(
      false
    )
    expect(isEmbeddedReferenceUri("heph-work://session/abc")).toBe(false)
  })
})

describe("an embedded reference uri that carries its ref", () => {
  const page = "https://shop.test/a b/(1)?q=x&y=%20#top"

  it("gives back the ref it was minted with, whatever is in it", () => {
    const uri = buildEmbeddedReferenceUri(page)
    expect(isEmbeddedReferenceUri(uri)).toBe(true)
    expect(refOfEmbeddedReferenceUri(uri)).toBe(page)
  })

  // Two badges for one page each hold their own block until send, keyed by
  // their display uri — the same uri twice would hand both the second block.
  it("still mints a uri of its own for every badge", () => {
    const first = buildEmbeddedReferenceUri(page)
    const second = buildEmbeddedReferenceUri(page)
    expect(first).not.toBe(second)
    expect(first.startsWith(`${embeddedReferenceUriFor(page)}#`)).toBe(true)
    expect(second.startsWith(`${embeddedReferenceUriFor(page)}#`)).toBe(true)
  })

  // What the transcript rebuilds from an agent's record names it the same way.
  it("reads the ref out of the form a transcript rebuilds", () => {
    expect(refOfEmbeddedReferenceUri(embeddedReferenceUriFor(page))).toBe(page)
  })

  it("carries no ref for a badge minted without one", () => {
    expect(refOfEmbeddedReferenceUri(buildEmbeddedReferenceUri())).toBeNull()
    expect(refOfEmbeddedReferenceUri(buildEmbeddedReferenceUri(""))).toBeNull()
    expect(
      refOfEmbeddedReferenceUri("heph-work://embedded/9f3c-uuid")
    ).toBeNull()
    expect(
      refOfEmbeddedReferenceUri("heph-work://embedded/%E0%A4%A")
    ).toBeNull()
    expect(refOfEmbeddedReferenceUri("heph-work://session/abc")).toBeNull()
  })

  it("is still an inert file badge with the label it was given", () => {
    const uri = buildEmbeddedReferenceUri(page)
    expect(parseHephWorkReferenceUri(uri, "Page screenshot")).toMatchObject({
      refType: "file",
      label: "Page screenshot",
      uri,
    })
  })
})

it("preserves MiniMax Code agent and session references", () => {
  expect(
    parseHephWorkReferenceUri("heph-work://agent/minimax_code", "@MiniMax Code")
  ).toMatchObject({
    refType: "agent",
    label: "MiniMax Code",
    meta: { agentType: "minimax_code" },
  })
  expect(
    parseHephWorkReferenceUri(
      "heph-work://session/minimax_code_session-123",
      ""
    )
  ).toMatchObject({
    refType: "session",
    id: "minimax_code_session-123",
    meta: { agentType: "minimax_code" },
  })
})
