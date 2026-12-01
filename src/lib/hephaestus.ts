import {
  getServerBaseUrl,
  getTransport,
  isDesktop,
  isRemoteDesktopMode,
} from "./transport"

export const DEFAULT_HEPHAESTUS_AVATAR = "/avatars/default.svg"

export interface HephaestusConfig {
  server_url: string
  heph_bin: string
  auto_inject_mcp: boolean
  enabled: boolean
}

export interface HephaestusConfigState {
  config: HephaestusConfig
  signed_in: boolean
  username?: string | null
  avatar_url?: string | null
  avatar_seed?: string | null
  avatar_source?: string | null
  avatar_data_url?: string | null
  billing?: HephaestusBilling | null
}

export interface HephaestusBilling {
  balance_micros: number
  currency: string
  billing_state: string
  billing_mode: string
}

export interface HephaestusVolumeRequest {
  name: string
  size: string
  storage_class?: string
  access_mode?: string
}

export interface HephaestusVolume {
  name: string
  size: string
  storage_class: string
  access_mode: string
  phase: string
  created_at: string
  mounted_by: { kind: string; name: string }[] | null
}

export interface HephaestusSecret {
  name: string
  keys: string[] | null
  created_at: string
  updated_at: string
}

export interface HephaestusQueue {
  name: string
  nominal_quota?: Record<string, Record<string, string>>
  usage?: Record<string, Record<string, string>>
  reservation?: Record<string, Record<string, string>>
  pending_workloads: number
  reserving_workloads: number
  admitted_workloads: number
}

export interface HephaestusResource {
  name: string
  kind?: string
  status?: string
  phase?: string
  flavor?: string
  stop_reason?: string
  ports?: (number | { port: number; name?: string })[] | null
}

export interface HephaestusQuota {
  local_queue: HephaestusQueue
  cluster_queue: HephaestusQueue
}

export interface HephaestusFlavor {
  name: string
  supported_kinds?: string[] | null
}

export interface HephaestusOverview {
  me: { username: string; groups: string[] | null; namespace: string }
  quota: HephaestusQuota
  jobs: HephaestusResource[]
  devpods: HephaestusResource[]
  workflows: HephaestusResource[]
  billing?: HephaestusBilling | null
  volumes?: HephaestusVolume[] | null
  secrets?: HephaestusSecret[] | null
  flavors?: HephaestusFlavor[] | null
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
  setAutoInjectMcp: (autoInjectMcp: boolean) =>
    call<boolean>("set_auto_inject_mcp", { autoInjectMcp }),
  login: () =>
    call<{ authorization_url: string }>(
      "login",
      localDesktop()
        ? undefined
        : { callbackUrl: `${getServerBaseUrl()}/api/hephaestus/callback` }
    ),
  logout: () => call<void>("logout"),
  getOverview: () => call<HephaestusOverview>("get_overview"),
  getQuota: () => call<HephaestusQuota>("get_quota"),
  listJobs: () => call<HephaestusResource[]>("list_jobs"),
  listDevpods: () => call<HephaestusResource[]>("list_devpods"),
  listWorkflows: () => call<HephaestusResource[]>("list_workflows"),
  listVolumes: () => call<HephaestusVolume[] | null>("list_volumes"),
  listSecrets: () => call<HephaestusSecret[] | null>("list_secrets"),
  listFlavors: () => call<HephaestusFlavor[] | null>("list_flavors"),
  getJobLogs: (name: string) => call<string>("get_job_logs", { name }),
  getWorkflowLogs: (name: string) =>
    call<string>("get_workflow_logs", { name }),
  cancelJob: (name: string) => call<void>("cancel_job", { name }),
  deleteDevpod: (name: string) => call<void>("delete_devpod", { name }),
  stopDevpod: (name: string) => call<void>("stop_devpod", { name }),
  startDevpod: (name: string) => call<void>("start_devpod", { name }),
  openDevpodTerminal: (name: string, terminalId: string) =>
    call<void>("open_devpod_terminal", { name, terminalId }),
  resizeDevpod: (name: string, flavor: string) =>
    call<void>("resize_devpod", { name, flavor }),
  createVolume: (volume: HephaestusVolumeRequest) =>
    call<HephaestusVolume>("create_volume", { volume }),
  deleteVolume: (name: string) => call<void>("delete_volume", { name }),
  deleteWorkflow: (name: string) => call<void>("delete_workflow", { name }),
}
