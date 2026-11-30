import { memo, useId, useState, useSyncExternalStore } from "react"

import type { AgentType } from "@/lib/types"
import {
  getAgentColor,
  getAgentIconUrl,
  getAgentInitial,
  getCustomAgentDisplayVersion,
  isCustomAgentType,
  isMonochromeSvgDataUrl,
  subscribeCustomAgentDisplay,
} from "@/lib/custom-agents"
import { cn } from "@/lib/utils"

interface AgentIconProps {
  agentType: AgentType
  className?: string
}

interface IconProps {
  size?: string | number
}

const baseSvgStyle = { flex: "none", lineHeight: 1 } as const

const OpenCodeMonoIcon = memo(function OpenCodeMonoIcon({
  size = "1em",
}: IconProps) {
  return (
    <svg
      fill="currentColor"
      fillRule="evenodd"
      height={size}
      style={baseSvgStyle}
      viewBox="0 0 24 24"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>OpenCode</title>
      <path d="M16 6H8v12h8V6zm4 16H4V2h16v20z" />
    </svg>
  )
})

const CodexColorIcon = memo(function CodexColorIcon({
  size = "1em",
}: {
  size?: string | number
}) {
  const id = useId()
  return (
    <svg
      height={size}
      style={{ flex: "none", lineHeight: 1 }}
      viewBox="2 2 20 20"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>Codex</title>
      <path
        d="M9.064 3.344a4.578 4.578 0 012.285-.312c1 .115 1.891.54 2.673 1.275.01.01.024.017.037.021a.09.09 0 00.043 0 4.55 4.55 0 013.046.275l.047.022.116.057a4.581 4.581 0 012.188 2.399c.209.51.313 1.041.315 1.595a4.24 4.24 0 01-.134 1.223.123.123 0 00.03.115c.594.607.988 1.33 1.183 2.17.289 1.425-.007 2.71-.887 3.854l-.136.166a4.548 4.548 0 01-2.201 1.388.123.123 0 00-.081.076c-.191.551-.383 1.023-.74 1.494-.9 1.187-2.222 1.846-3.711 1.838-1.187-.006-2.239-.44-3.157-1.302a.107.107 0 00-.105-.024c-.388.125-.78.143-1.204.138a4.441 4.441 0 01-1.945-.466 4.544 4.544 0 01-1.61-1.335c-.152-.202-.303-.392-.414-.617a5.81 5.81 0 01-.37-.961 4.582 4.582 0 01-.014-2.298.124.124 0 00.006-.056.085.085 0 00-.027-.048 4.467 4.467 0 01-1.034-1.651 3.896 3.896 0 01-.251-1.192 5.189 5.189 0 01.141-1.6c.337-1.112.982-1.985 1.933-2.618.212-.141.413-.251.601-.33.215-.089.43-.164.646-.227a.098.098 0 00.065-.066 4.51 4.51 0 01.829-1.615 4.535 4.535 0 011.837-1.388zm3.482 10.565a.637.637 0 000 1.272h3.636a.637.637 0 100-1.272h-3.636zM8.462 9.23a.637.637 0 00-1.106.631l1.272 2.224-1.266 2.136a.636.636 0 101.095.649l1.454-2.455a.636.636 0 00.005-.64L8.462 9.23z"
        fill={`url(#${id})`}
      />
      <defs>
        <linearGradient
          gradientUnits="userSpaceOnUse"
          id={id}
          x1="12"
          x2="12"
          y1="3"
          y2="21"
        >
          <stop stopColor="#B1A7FF" />
          <stop offset=".5" stopColor="#7A9DFF" />
          <stop offset="1" stopColor="#3941FF" />
        </linearGradient>
      </defs>
    </svg>
  )
})

const ClaudeCodeColorIcon = memo(function ClaudeCodeColorIcon({
  size = "1em",
}: {
  size?: string | number
}) {
  return (
    <svg
      height={size}
      style={{ flex: "none", lineHeight: 1 }}
      viewBox="0 0 24 24"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>Claude Code</title>
      <path
        clipRule="evenodd"
        d="M20.998 10.949H24v3.102h-3v3.028h-1.487V20H18v-2.921h-1.487V20H15v-2.921H9V20H7.488v-2.921H6V20H4.487v-2.921H3V14.05H0V10.95h3V5h17.998v5.949zM6 10.949h1.488V8.102H6v2.847zm10.51 0H18V8.102h-1.49v2.847z"
        fill="#D97757"
        fillRule="evenodd"
      />
    </svg>
  )
})

const KimiCodeColorIcon = memo(function KimiCodeColorIcon({
  size = "1em",
}: IconProps) {
  // Official Kimi mark: a bold white "K" on a black squircle with the Kimi-blue
  // tittle dot at the top-right (sampled #1783FF from the brand asset).
  return (
    <svg
      height={size}
      style={baseSvgStyle}
      viewBox="0 0 24 24"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>Kimi Code</title>
      <rect width="24" height="24" rx="5.3" fill="#000000" />
      <path
        d="M7.2 6.5V17.5M7.2 12l7-5.3M7.2 12l7.6 5.5"
        stroke="#FFFFFF"
        strokeWidth="2.6"
        strokeLinecap="round"
        strokeLinejoin="round"
        fill="none"
      />
      <circle cx="17.95" cy="6.7" r="1.9" fill="#1783FF" />
    </svg>
  )
})

const DeepSeekColorIcon = memo(function DeepSeekColorIcon({
  size = "1em",
}: IconProps) {
  // DeepSeek's whale mark in the official brand blue (#4D6BFE), bare — no
  // plate behind it, so it reads at the same visual weight as the other marks
  // (Codex fills its whole `2 2 20 20` box the same way). The glyph is the
  // 24-box path published by simple-icons, drawn at its natural size: it spans
  // the full width and its bounding box centers on (11.9, 12.0), so the plain
  // 24-box viewBox already centers it — an inset transform would only shrink
  // it relative to its neighbours.
  return (
    <svg
      height={size}
      style={baseSvgStyle}
      viewBox="0 0 24 24"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>DeepSeek Harness</title>
      <path
        fill="#4D6BFE"
        d="M23.748 4.651c-.254-.124-.364.113-.512.233-.051.04-.094.09-.137.137-.372.397-.806.657-1.373.626-.829-.046-1.537.214-2.163.848-.133-.782-.575-1.248-1.247-1.548-.352-.155-.708-.311-.955-.65-.172-.24-.219-.509-.305-.774-.055-.16-.11-.323-.293-.35-.2-.031-.278.136-.356.276-.313.572-.434 1.202-.422 1.84.027 1.436.633 2.58 1.838 3.393.137.094.172.187.129.323-.082.28-.18.553-.266.833-.055.179-.137.218-.328.14a5.5 5.5 0 0 1-1.737-1.179c-.857-.828-1.631-1.743-2.597-2.46a12 12 0 0 0-.689-.47c-.985-.957.13-1.743.387-1.836.27-.098.094-.433-.778-.428-.872.003-1.67.295-2.687.685a3 3 0 0 1-.465.136 9.6 9.6 0 0 0-2.883-.101c-1.885.21-3.39 1.1-4.497 2.622C.082 8.776-.231 10.854.152 13.02c.403 2.284 1.568 4.175 3.36 5.653 1.857 1.533 3.997 2.284 6.438 2.14 1.482-.085 3.132-.284 4.994-1.86.47.234.962.328 1.78.398.629.058 1.235-.031 1.705-.129.735-.155.684-.836.418-.961-2.155-1.004-1.682-.595-2.112-.926 1.095-1.295 2.768-3.598 3.284-6.733.05-.346.115-.834.108-1.114-.004-.171.035-.238.23-.257a4.2 4.2 0 0 0 1.545-.475c1.397-.763 1.96-2.016 2.093-3.517.02-.23-.004-.467-.247-.588M11.58 18.168c-2.088-1.642-3.101-2.183-3.52-2.16-.39.024-.32.472-.234.763.09.288.207.487.371.74.114.167.192.416-.113.603-.673.416-1.842-.14-1.897-.168-1.361-.801-2.5-1.86-3.301-3.306-.775-1.393-1.225-2.888-1.299-4.482-.02-.385.094-.522.477-.592a4.7 4.7 0 0 1 1.53-.038c2.131.311 3.946 1.264 5.467 2.774.868.86 1.525 1.887 2.202 2.89.72 1.066 1.494 2.082 2.48 2.915.348.291.626.513.892.677-.802.09-2.14.109-3.055-.615zm1.001-6.44a.306.306 0 0 1 .415-.287.3.3 0 0 1 .113.074.3.3 0 0 1 .086.214c0 .17-.136.307-.308.307a.303.303 0 0 1-.306-.307m3.11 1.596c-.2.081-.4.151-.591.16a1.25 1.25 0 0 1-.798-.254c-.274-.23-.47-.358-.551-.758a1.7 1.7 0 0 1 .015-.588c.07-.327-.007-.537-.238-.727-.188-.156-.426-.199-.689-.199a.6.6 0 0 1-.254-.078.253.253 0 0 1-.114-.358 1 1 0 0 1 .192-.21c.356-.202.767-.136 1.146.016.352.144.618.408 1.001.782.392.451.462.576.685.915.176.264.336.536.446.848.066.194-.02.353-.25.45"
      />
    </svg>
  )
})

const GrokMonoIcon = memo(function GrokMonoIcon({ size = "1em" }: IconProps) {
  // xAI's Grok mark — the two-stroke glyph from the official favicon
  // (grok.com/images/favicon.svg). Rendered frameless (no squircle) and in
  // currentColor so it sits inline like the other boxless marks; the viewBox is
  // cropped to the glyph's ~400px bounds so it fills the box at the same visual
  // size as those icons instead of sitting inset within the original squircle.
  return (
    <svg
      fill="currentColor"
      height={size}
      style={baseSvgStyle}
      viewBox="48 48 416 416"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>Grok</title>
      <path d="M210.484 312.759L343.465 210.383C349.984 205.364 359.302 207.322 362.408 215.117C378.758 256.231 371.454 305.64 338.925 339.563C306.397 373.487 261.137 380.927 219.768 363.983L174.577 385.803C239.394 432.008 318.104 420.581 367.289 369.251C406.303 328.564 418.386 273.104 407.088 223.091L407.19 223.198C390.807 149.726 411.218 120.359 453.03 60.3072C454.02 58.8833 455.01 57.4595 456 56L400.978 113.382V113.204L210.45 312.794" />
      <path d="M183.042 337.641C136.519 291.294 144.54 219.567 184.236 178.203C213.59 147.59 261.683 135.096 303.666 153.464L348.755 131.75C340.632 125.627 330.221 119.042 318.275 114.414C264.277 91.2407 199.63 102.774 155.735 148.516C113.513 192.549 100.236 260.254 123.036 318.027C140.069 361.206 112.148 391.748 84.0229 422.575C74.0561 433.503 64.0553 444.431 56 456L183.007 337.677" />
    </svg>
  )
})

const AntigravityMonoIcon = memo(function AntigravityMonoIcon({
  size = "1em",
}: IconProps) {
  // Antigravity's arch mark — the official glyph from the ACP registry
  // (cdn.agentclientprotocol.com/registry/v1/latest/antigravity-acp.svg),
  // already authored in currentColor so it renders frameless like the other
  // mono marks (Qoder's and Cursor's come from the same registry CDN).
  return (
    <svg
      fill="none"
      height={size}
      style={baseSvgStyle}
      viewBox="0 0 16 16"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>Google Antigravity</title>
      <path
        d="M14.1452 14.6818C14.9937 15.3182 16.2664 14.894 15.0997 13.7273C11.5998 10.3333 12.3421 1 7.99366 1C3.64518 1 4.3876 10.3333 0.887603 13.7273C-0.385123 15 0.993664 15.3182 1.84215 14.6818C5.13002 12.4545 4.9179 8.5303 7.99366 8.5303C11.0694 8.5303 10.8573 12.4545 14.1452 14.6818Z"
        fill="currentColor"
      />
    </svg>
  )
})

const ZCodeColorIcon = memo(function ZCodeColorIcon({
  size = "1em",
}: IconProps) {
  // ZCode's Z mark, white on a dark squircle like the official app icon
  // (zai-org/ZCode public/logo/icons, also zcode.z.ai's favicon). The three
  // paths are the logo inlined in zcode.z.ai's header, verbatim in its
  // 256×218 viewBox; the transform scales the mark to the app icon's
  // proportion (68.75% of the icon's width) and centers it in the 24-box. The
  // plate keeps the app icon's top-to-bottom #151718 → #000000 gradient on the
  // 5.3 corner of the other plated marks (Kimi Code, Pi).
  const id = useId()
  return (
    <svg
      height={size}
      style={baseSvgStyle}
      viewBox="0 0 24 24"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>ZCode</title>
      <rect width="24" height="24" rx="5.3" fill={`url(#${id})`} />
      <g fill="#FFFFFF" transform="translate(3.75 4.9831) scale(0.064453)">
        <path d="M134.4 0.130152L116.48 25.6022C113.665 29.5699 109.054 32.0019 104.064 32.0019H6.3999V0C6.3999 0.130149 134.4 0.130152 134.4 0.130152Z" />
        <path d="M256 0.130127L102.401 217.732H0L153.599 0.130127H256Z" />
        <path d="M121.601 217.732L139.65 192.134C142.465 188.166 147.076 185.734 152.067 185.734H249.604V217.736H121.601V217.732Z" />
      </g>
      <defs>
        <linearGradient
          gradientUnits="userSpaceOnUse"
          id={id}
          x1="12"
          x2="12"
          y1="0"
          y2="24"
        >
          <stop stopColor="#151718" />
          <stop offset="1" stopColor="#000000" />
        </linearGradient>
      </defs>
    </svg>
  )
})

const CursorMonoIcon = memo(function CursorMonoIcon({
  size = "1em",
}: IconProps) {
  // Cursor's cube mark — the official glyph from the ACP registry
  // (cdn.agentclientprotocol.com/registry/v1/latest/cursor.svg), already
  // authored in currentColor so it renders frameless like the other mono marks.
  return (
    <svg
      fill="currentColor"
      height={size}
      style={baseSvgStyle}
      viewBox="0 0 466.73 532.09"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>Cursor</title>
      <path d="M457.43,125.94L244.42,2.96c-6.84-3.95-15.28-3.95-22.12,0L9.3,125.94c-5.75,3.32-9.3,9.46-9.3,16.11v247.99c0,6.65,3.55,12.79,9.3,16.11l213.01,122.98c6.84,3.95,15.28,3.95,22.12,0l213.01-122.98c5.75-3.32,9.3-9.46,9.3-16.11v-247.99c0-6.65-3.55-12.79-9.3-16.11h-.01ZM444.05,151.99l-205.63,356.16c-1.39,2.4-5.06,1.42-5.06-1.36v-233.21c0-4.66-2.49-8.97-6.53-11.31L24.87,145.67c-2.4-1.39-1.42-5.06,1.36-5.06h411.26c5.84,0,9.49,6.33,6.57,11.39h-.01Z" />
    </svg>
  )
})

const MiniMaxCodeColorIcon = memo(function MiniMaxCodeColorIcon({
  size = "1em",
}: IconProps) {
  return (
    <svg
      height={size}
      style={baseSvgStyle}
      viewBox="0 0 24 24"
      width={size}
      xmlns="http://www.w3.org/2000/svg"
    >
      <title>MiniMax Code</title>
      <rect width="24" height="24" rx="6" fill="#F23F5D" />
      <path d="M5 17V7h3l4 6 4-6h3v10h-3v-5l-4 6-4-6v5H5Z" fill="#FFFFFF" />
    </svg>
  )
})

// eslint-disable-next-line @typescript-eslint/no-explicit-any
type AnyIcon = React.ComponentType<any>

const COLOR_ICONS: Partial<Record<AgentType, AnyIcon>> = {
  claude_code: ClaudeCodeColorIcon,
  codex: CodexColorIcon,
  kimi_code: KimiCodeColorIcon,
  minimax_code: MiniMaxCodeColorIcon,
  deepseek: DeepSeekColorIcon,
  zcode: ZCodeColorIcon,
}

const MONO_ICONS: Partial<Record<AgentType, AnyIcon>> = {
  open_code: OpenCodeMonoIcon,
  grok: GrokMonoIcon,
  cursor: CursorMonoIcon,
  antigravity: AntigravityMonoIcon,
}

// Per-agent color override for mono marks, layered on top of the default
// `text-foreground` below. Empty today — mono icons render at full foreground
// strength unless a specific brand tint is ever needed here.
const AGENT_TEXT_COLORS: Partial<Record<AgentType, string>> = {}

export function AgentIcon({ agentType, className }: AgentIconProps) {
  // The mark fills its box — unless the icon sits in a control that sizes
  // every SVG without a `size-*` class itself (Button, SelectItem, menu
  // items), which can leave it smaller or larger than the box. Centered, it
  // still shares the box's center line with the label beside it, rather than
  // hanging off the box's top corner.
  const ColorIcon = COLOR_ICONS[agentType]
  if (ColorIcon) {
    return (
      <span
        className={cn(
          "inline-flex shrink-0 items-center justify-center",
          className
        )}
      >
        <ColorIcon size="100%" />
      </span>
    )
  }

  const MonoIcon = MONO_ICONS[agentType]
  if (MonoIcon) {
    // Mono marks fill with `currentColor`, so without an explicit color they
    // inherit the parent's text color and look faint in muted contexts (agent
    // pills, status bar, sidebar rows), only brightening on hover/active. Pin
    // them to `text-foreground` so they read at full strength like the
    // hardcoded-color icons; an explicit `text-*` in `className` still wins.
    return (
      <span
        className={cn(
          "inline-flex shrink-0 items-center justify-center text-foreground",
          AGENT_TEXT_COLORS[agentType],
          className
        )}
      >
        <MonoIcon size="100%" />
      </span>
    )
  }

  // Custom ACP agents have no compiled-in mark, but most carry one of their
  // own: the registry's `icon`, downloaded and inlined as a `data:` URL when
  // the agent was added, or a file the user uploaded in the manual form. Agents
  // with neither fall back to a deterministic colored initial.
  if (isCustomAgentType(agentType)) {
    return <CustomAgentIcon agentType={agentType} className={className} />
  }

  return (
    <span
      className={cn(
        "rounded-full shrink-0",
        getAgentColor(agentType),
        className
      )}
    />
  )
}

/**
 * A monochrome custom-agent mark, drawn as a CSS mask filled with
 * `currentColor` so it follows the theme — registry marks are `currentColor`
 * SVGs, which an `<img>` renders black and therefore invisible in dark mode.
 * Pinned to `text-foreground` like the compiled-in mono marks; an explicit
 * `text-*` in `className` still wins.
 */
export function MaskedMonoIcon({
  iconUrl,
  className,
}: {
  iconUrl: string
  className?: string
}) {
  // Only base64 `data:` URLs reach here (see `isMonochromeSvgDataUrl`), whose
  // alphabet is safe inside a CSS `url("…")` verbatim.
  const mask = `url("${iconUrl}")`
  return (
    <span
      aria-hidden
      className={cn(
        "inline-block shrink-0 bg-current text-foreground",
        className
      )}
      style={{
        WebkitMaskImage: mask,
        WebkitMaskRepeat: "no-repeat",
        WebkitMaskPosition: "center",
        WebkitMaskSize: "contain",
        maskImage: mask,
        maskRepeat: "no-repeat",
        maskPosition: "center",
        maskSize: "contain",
      }}
    />
  )
}

function CustomAgentIcon({ agentType, className }: AgentIconProps) {
  // The icon map is hydrated asynchronously from the agent list; re-render when
  // it lands so the mark replaces the placeholder initial on its own.
  useSyncExternalStore(
    subscribeCustomAgentDisplay,
    getCustomAgentDisplayVersion,
    getCustomAgentDisplayVersion
  )
  const iconUrl = getAgentIconUrl(agentType)
  // An icon that fails to decode (a corrupt upload, or a stored URL the webview
  // cannot reach) must degrade to the initial rather than leave a broken image.
  // Tracked by URL rather than as a flag so replacing the icon retries it
  // without needing an effect to clear the flag.
  const [failedUrl, setFailedUrl] = useState<string | null>(null)
  const failed = iconUrl !== null && failedUrl === iconUrl

  if (iconUrl && isMonochromeSvgDataUrl(iconUrl)) {
    return <MaskedMonoIcon iconUrl={iconUrl} className={className} />
  }

  if (iconUrl && !failed) {
    return (
      // eslint-disable-next-line @next/next/no-img-element
      <img
        src={iconUrl}
        alt=""
        aria-hidden
        onError={() => setFailedUrl(iconUrl)}
        // `<img>` never executes script in an SVG, so an untrusted mark is
        // safe here in a way an inline `<svg>` would not be.
        className={cn(
          "inline-block shrink-0 rounded-[0.2em] object-contain",
          className
        )}
      />
    )
  }

  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center justify-center rounded-full text-white",
        getAgentColor(agentType),
        className
      )}
      aria-hidden
    >
      <span className="text-[0.6em] font-semibold leading-none">
        {getAgentInitial(agentType)}
      </span>
    </span>
  )
}
