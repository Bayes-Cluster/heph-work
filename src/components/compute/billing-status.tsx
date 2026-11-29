"use client"

import { useFormatter, useTranslations } from "next-intl"
import type { HephaestusBilling } from "@/lib/hephaestus"

export function BillingStatus({ billing }: { billing: HephaestusBilling }) {
  const t = useTranslations("Compute")
  const format = useFormatter()
  const amount = billing.balance_micros / 1_000_000
  const balance = /^[a-z]{3}$/i.test(billing.currency)
    ? format.number(amount, { style: "currency", currency: billing.currency })
    : `${format.number(amount)} ${billing.currency}`.trim()
  const state = billing.billing_state
  const label =
    state === "normal" || state === "warning" || state === "suspended"
      ? t(`billingState.${state}`)
      : state
  return (
    <span title={t("balance")} className="tabular-nums">
      {label ? `${balance} · ${label}` : balance}
    </span>
  )
}
