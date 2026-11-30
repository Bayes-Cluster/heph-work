import { getTransport } from "@/lib/transport"

export interface DetectedService {
  url: string
  origin: string
  authority: string
  ownerWindow: string
  source: "terminal" | "agent"
  terminalId: string
}

export const TERMINAL_SERVICE_DETECTED_EVENT = "terminal://service-detected"

export function listDetectedServices(): Promise<DetectedService[]> {
  return getTransport().call<DetectedService[]>("list_detected_services", {})
}
