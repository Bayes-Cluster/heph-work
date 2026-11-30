"use client"

/**
 * The extra tools Heph Work hands an agent inside a conversation, as one panel:
 * live feedback, ask-user-question, get-session-info, Computer Use, and the
 * two create-from-chat writers. All of
 * them are injected by `heph-work-mcp` when an agent starts, so what the user is
 * really deciding here is one thing — how much of the app an agent may reach
 * from a conversation.
 *
 * They used to be four sections, each with its own heading, description, card
 * and Save bar: four times the chrome for five switches, which is what made
 * `/settings/general` read as far longer than it configures. It now sits on
 * `/settings/collaboration` under the delegation panel it shares a companion
 * process with.
 *
 * The names, one-liners and icons come from `lib/agent-tool-groups`, shared
 * with the status-bar heph-work-mcp popover — the two lists are the same switches
 * and had drifted into calling three of them by different names.
 *
 * Persistence stays split the way the backend has it — `feedback.enabled`,
 * `question.enabled`, `session_info.enabled`,
 * `computer_tools.enabled` and `chat_authoring.*` remain five endpoints. Save
 * writes only the groups whose value actually moved, so a
 * failing endpoint can't roll back its neighbours, and a group whose *load*
 * failed (its switch is showing a default, not what is stored) is left alone
 * unless the user touched it.
 */

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Wrench } from "lucide-react"
import { toast } from "sonner"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import {
  SettingsError,
  SettingsSaveBar,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Switch } from "@/components/ui/switch"
import {
  AGENT_TOOLS_NAMESPACE,
  AGENT_TOOL_GROUPS,
} from "@/lib/agent-tool-groups"
import { subscribe } from "@/lib/platform"
import { CHAT_AUTHORING_SETTINGS_CHANGED_EVENT } from "@/lib/types"
import {
  getComputerToolsSettings,
  setComputerToolsEnabled,
} from "@/lib/computer/computer-api"
import {
  COMPUTER_TOOLS_SETTINGS_CHANGED_EVENT,
  type ComputerToolsSettings,
} from "@/lib/computer/types"
import {
  getChatAuthoringSettings,
  getFeedbackSettings,
  getQuestionSettings,
  getSessionInfoSettings,
  setChatAuthoringSettings,
  setFeedbackSettings,
  setQuestionSettings,
  setSessionInfoSettings,
  type ChatAuthoringSettings,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { primeFeedbackEnabled } from "@/hooks/use-feedback-enabled"

/** One field per switch, flattened across the five backend groups. */
interface AgentToolValues {
  feedback: boolean
  question: boolean
  sessionInfo: boolean
  computer: boolean
  automations: boolean
  workTasks: boolean
}

/**
 * What the switches show until the load lands — and what a group that failed to
 * load keeps showing. Mirrors the Rust-side defaults (the two read-only lookups
 * ship on; feedback and the two writers ship off), so the panel doesn't flip
 * under the user a beat after it opens.
 */
const DEFAULTS: AgentToolValues = {
  feedback: false,
  question: true,
  sessionInfo: true,
  computer: false,
  automations: false,
  workTasks: false,
}

/** The rows, in the order they read: what an agent may say to you, what it may
 *  look up, what it may do with shared windows, what it may write.
 *
 *  Presentation (name, one-liner, paragraph, icon)
 *  comes from `lib/agent-tool-groups`, which the status-bar heph-work-mcp popover
 *  reads too — the two surfaces had drifted into calling three of the same
 *  switches by different names, and one table is the only fix that stays
 *  fixed. What lives here is the half that is this panel's own: which field of
 *  the form each slug edits, and the element id its label points at. */
const TOOL_ROWS = [
  { key: "feedback", slug: "feedback", id: "agent-tools-feedback" },
  { key: "question", slug: "ask", id: "agent-tools-question" },
  { key: "sessionInfo", slug: "sessions", id: "agent-tools-session-info" },
  { key: "computer", slug: "computer", id: "agent-tools-computer" },
  { key: "automations", slug: "automations", id: "agent-tools-automations" },
  { key: "workTasks", slug: "taskboard", id: "agent-tools-work-tasks" },
] as const satisfies ReadonlyArray<{
  key: keyof AgentToolValues
  slug: string
  id: string
}>

export function AgentToolsSettingsSection() {
  const t = useTranslations("AgentToolsSettings")
  const tools = useTranslations(AGENT_TOOLS_NAMESPACE)
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [values, setValues] = useState<AgentToolValues>(DEFAULTS)
  // Last known-good values: set from a successful load, and per group from a
  // successful write. The diff against `values` is what Save acts on.
  const [baseline, setBaseline] = useState<AgentToolValues>(DEFAULTS)
  const [loadError, setLoadError] = useState<string | null>(null)
  // Read through refs so the subscription below can compare `values` against
  // `baseline` without re-subscribing on every state change.
  const valuesRef = useRef(values)
  const baselineRef = useRef(baseline)
  useEffect(() => {
    valuesRef.current = values
    baselineRef.current = baseline
  }, [values, baseline])
  /** Bumped by every broadcast, one count per settings record. The initial
   * load samples them before its reads and, for a record whose count moved
   * while they were in flight, yields that record's fields to the broadcast —
   * that read is older than it. A broadcast about one record says nothing
   * about another's read. */
  const remoteGenRef = useRef({ chat: 0, computer: 0 })

  useEffect(() => {
    let cancelled = false
    void (async () => {
      const gen = { ...remoteGenRef.current }
      const [feedback, question, sessionInfo, computer, chat] =
        await Promise.allSettled([
          getFeedbackSettings(),
          getQuestionSettings(),
          getSessionInfoSettings(),
          getComputerToolsSettings(),
          getChatAuthoringSettings(),
        ])
      if (cancelled) return

      // One endpoint being down shouldn't blank the other four switches, so
      // each group lands on its own and only the failures are reported.
      const next = { ...DEFAULTS }
      const failures: string[] = []
      if (feedback.status === "fulfilled")
        next.feedback = feedback.value.enabled
      else failures.push(toErrorMessage(feedback.reason))
      if (question.status === "fulfilled")
        next.question = question.value.enabled
      else failures.push(toErrorMessage(question.reason))
      if (sessionInfo.status === "fulfilled")
        next.sessionInfo = sessionInfo.value.enabled
      else failures.push(toErrorMessage(sessionInfo.reason))
      if (computer.status === "fulfilled")
        next.computer = computer.value.enabled
      else failures.push(toErrorMessage(computer.reason))
      if (chat.status === "fulfilled") {
        next.automations = chat.value.automations_enabled
        next.workTasks = chat.value.work_tasks_enabled
      } else failures.push(toErrorMessage(chat.reason))

      const moved = remoteGenRef.current
      // `prev` already holds the broadcast's value for the fields a broadcast
      // carried (or the user's pending edit, in `values`), so keeping it is
      // the merge. These are exactly the switches the status-bar popover can
      // also write — a read that started before that write is older than it.
      const keepBroadcast = (prev: AgentToolValues): AgentToolValues => ({
        ...next,
        ...(moved.chat !== gen.chat
          ? { automations: prev.automations, workTasks: prev.workTasks }
          : {}),
        ...(moved.computer !== gen.computer ? { computer: prev.computer } : {}),
      })
      setValues(keepBroadcast)
      setBaseline(keepBroadcast)
      setLoadError(failures.length > 0 ? failures.join("; ") : null)
      setLoading(false)
    })()
    return () => {
      cancelled = true
    }
  }, [])

  /**
   * Converge on a create-from-chat write that happened elsewhere.
   *
   * The status-bar heph-work-mcp popover carries the same two switches, and the
   * save below writes the pair whenever *either* is dirty. Without this, a
   * form left open since before that popover toggle would submit its stale
   * value for the switch the user never touched and silently revert it.
   *
   * A switch the user *has* moved keeps their pending value — only the
   * baseline follows the remote, so the row stays dirty and their edit still
   * wins on save.
   */
  useEffect(() => {
    let disposed = false
    let unsubscribe: (() => void) | undefined
    void subscribe<ChatAuthoringSettings>(
      CHAT_AUTHORING_SETTINGS_CHANGED_EVENT,
      (remote) => {
        remoteGenRef.current.chat += 1
        const incoming = {
          automations: remote.automations_enabled,
          workTasks: remote.work_tasks_enabled,
        }
        const current = valuesRef.current
        const base = baselineRef.current
        setValues((prev) => ({
          ...prev,
          ...(current.automations === base.automations
            ? { automations: incoming.automations }
            : {}),
          ...(current.workTasks === base.workTasks
            ? { workTasks: incoming.workTasks }
            : {}),
        }))
        setBaseline((prev) => ({ ...prev, ...incoming }))
      }
    )
      .then((fn) => {
        if (disposed) fn()
        else unsubscribe = fn
      })
      // Transport not ready is not a reason to break the form; it just means
      // this window keeps whatever it loaded.
      .catch(() => {})
    return () => {
      disposed = true
      unsubscribe?.()
    }
  }, [])

  /**
   * And for the computer-use switch, which the popover writes too. Only the
   * switch is this form's: the grant timeout and the blocklist in the same
   * record belong to the Computer use section and are never sent from here.
   */
  useEffect(() => {
    let disposed = false
    let unsubscribe: (() => void) | undefined
    void subscribe<ComputerToolsSettings>(
      COMPUTER_TOOLS_SETTINGS_CHANGED_EVENT,
      (remote) => {
        remoteGenRef.current.computer += 1
        const current = valuesRef.current
        const base = baselineRef.current
        setValues((prev) =>
          current.computer === base.computer
            ? { ...prev, computer: remote.enabled }
            : prev
        )
        setBaseline((prev) => ({ ...prev, computer: remote.enabled }))
      }
    )
      .then((fn) => {
        if (disposed) fn()
        else unsubscribe = fn
      })
      .catch(() => {})
    return () => {
      disposed = true
      unsubscribe?.()
    }
  }, [])

  const dirty =
    values.feedback !== baseline.feedback ||
    values.question !== baseline.question ||
    values.sessionInfo !== baseline.sessionInfo ||
    values.computer !== baseline.computer ||
    values.automations !== baseline.automations ||
    values.workTasks !== baseline.workTasks

  const save = useCallback(async () => {
    setSaving(true)
    try {
      const writes: Array<Promise<Partial<AgentToolValues>>> = []

      if (values.feedback !== baseline.feedback) {
        writes.push(
          setFeedbackSettings({ enabled: values.feedback }).then((applied) => {
            // Refresh the module-cached flag so open conversations show/hide
            // the feedback bar without a full reload.
            primeFeedbackEnabled(applied.enabled)
            return { feedback: applied.enabled }
          })
        )
      }
      if (values.question !== baseline.question) {
        writes.push(
          setQuestionSettings({ enabled: values.question }).then((applied) => ({
            question: applied.enabled,
          }))
        )
      }
      if (values.sessionInfo !== baseline.sessionInfo) {
        writes.push(
          setSessionInfoSettings({ enabled: values.sessionInfo }).then(
            (applied) => ({ sessionInfo: applied.enabled })
          )
        )
      }
      if (values.computer !== baseline.computer) {
        // The switch alone: the same record's timeout and blocklist are the
        // Computer use section's to write.
        writes.push(
          setComputerToolsEnabled(values.computer).then((applied) => ({
            computer: applied.enabled,
          }))
        )
      }
      if (
        values.automations !== baseline.automations ||
        values.workTasks !== baseline.workTasks
      ) {
        writes.push(
          setChatAuthoringSettings({
            automations_enabled: values.automations,
            work_tasks_enabled: values.workTasks,
          }).then((applied) => ({
            automations: applied.automations_enabled,
            workTasks: applied.work_tasks_enabled,
          }))
        )
      }

      const results = await Promise.allSettled(writes)
      // Mirror what each endpoint actually persisted (it may clamp or filter)
      // and promote it to the new baseline; a group that failed keeps its old
      // baseline, so the next Save retries exactly that group.
      const applied = results.reduce<Partial<AgentToolValues>>(
        (acc, result) =>
          result.status === "fulfilled" ? { ...acc, ...result.value } : acc,
        {}
      )
      setValues((prev) => ({ ...prev, ...applied }))
      setBaseline((prev) => ({ ...prev, ...applied }))

      const failures = results
        .filter((result) => result.status === "rejected")
        .map((result) => toErrorMessage(result.reason))
      if (failures.length > 0) {
        toast.error(t("saveFailed"), { description: failures.join("; ") })
      } else {
        toast.success(t("saved"))
      }
    } finally {
      setSaving(false)
    }
  }, [values, baseline, t])

  return (
    <SettingsSection
      icon={Wrench}
      title={t("title")}
      description={t("description")}
    >
      {loadError && (
        <SettingsError>{t("loadFailed", { detail: loadError })}</SettingsError>
      )}

      <SettingCard>
        {TOOL_ROWS.map((row) => {
          const meta = AGENT_TOOL_GROUPS[row.slug]
          if (!meta) return null
          return (
            <SettingRow
              key={row.key}
              icon={meta.icon}
              title={tools(meta.label)}
              description={tools(meta.hint)}
              htmlFor={row.id}
              control={
                <Switch
                  id={row.id}
                  checked={values[row.key]}
                  onCheckedChange={(next) =>
                    setValues((prev) => ({ ...prev, [row.key]: next }))
                  }
                  // Not while a save is on its way: its answer replaces the
                  // switches it wrote, and a flip made meanwhile would be
                  // overwritten without a trace.
                  disabled={loading || saving}
                />
              }
            />
          )
        })}
      </SettingCard>

      <SettingsSaveBar
        onSave={() => void save()}
        saving={saving}
        disabled={loading || !dirty}
        label={t("save")}
        savingLabel={t("saving")}
      />
    </SettingsSection>
  )
}
