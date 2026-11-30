export const HEPH_WORK_WS_PROTOCOL = "codeg-events"
const HEPH_WORK_WS_TOKEN_PROTOCOL_PREFIX = "codeg-token."

function base64UrlEncode(value: string): string {
  const bytes = new TextEncoder().encode(value)
  let binary = ""
  for (const byte of bytes) {
    binary += String.fromCharCode(byte)
  }
  return btoa(binary)
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/g, "")
}

export function buildHephWorkWebSocketProtocols(token: string): string[] {
  const trimmed = token.trim()
  if (!trimmed) return [HEPH_WORK_WS_PROTOCOL]
  return [
    HEPH_WORK_WS_PROTOCOL,
    `${HEPH_WORK_WS_TOKEN_PROTOCOL_PREFIX}${base64UrlEncode(trimmed)}`,
  ]
}
