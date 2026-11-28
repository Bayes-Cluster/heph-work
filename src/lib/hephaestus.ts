import {
  getServerBaseUrl,
  getTransport,
  isDesktop,
  isRemoteDesktopMode,
} from "./transport"

export interface HephaestusConfig {
  server_url: string
  heph_bin: string
  auto_inject_mcp: boolean
  enabled: boolean
}

export interface HephaestusConfigState {
  config: HephaestusConfig
  signed_in: boolean
}

export interface HephaestusQueue {
  name: string
  nominal_quota?: Record<string, Record<string, string>>
  usage?: Record<string, Record<string, string>>
  pending_workloads: number
  reserving_workloads: number
  admitted_workloads: number
}

export interface HephaestusResource {
  name: string
  status?: string
  phase?: string
  ports?: (number | { port: number; name?: string })[] | null
}

export interface HephaestusOverview {
  me: { username: string; groups: string[] | null; namespace: string }
  quota: { local_queue: HephaestusQueue; cluster_queue: HephaestusQueue }
  jobs: HephaestusResource[]
  devpods: HephaestusResource[]
  workflows: HephaestusResource[]
}

function localDesktop() {
  return isDesktop() && !isRemoteDesktopMode()
}

function call<T>(action: string, args?: Record<string, unknown>) {
  const command = localDesktop()
    ? `hephaestus_${action}`
    : `hephaestus/${action}`
  return getTransport().call<T>(command, args)
}

export const hephaestusApi = {
  getConfig: () => call<HephaestusConfigState>("get_config"),
  setConfig: (config: HephaestusConfig) =>
    call<HephaestusConfigState>("set_config", { config }),
  login: () =>
    call<{ authorization_url: string }>(
      "login",
      localDesktop()
        ? undefined
        : { callbackUrl: `${getServerBaseUrl()}/api/hephaestus/callback` }
    ),
  logout: () => call<void>("logout"),
  getOverview: () => call<HephaestusOverview>("get_overview"),
  getJobLogs: (name: string) => call<string>("get_job_logs", { name }),
  getWorkflowLogs: (name: string) =>
    call<string>("get_workflow_logs", { name }),
  cancelJob: (name: string) => call<void>("cancel_job", { name }),
  deleteDevpod: (name: string) => call<void>("delete_devpod", { name }),
  deleteWorkflow: (name: string) => call<void>("delete_workflow", { name }),
}
