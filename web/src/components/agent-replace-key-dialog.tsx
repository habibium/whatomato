import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { NumberInput } from '@astryxdesign/core/NumberInput'
import { RadioList, RadioListItem } from '@astryxdesign/core/RadioList'

import type { components } from '@/api/schema'

import { api } from '@/api/client'
import {
  ConfirmPasswordDialog,
  toReauthProblem,
} from '@/components/confirm-password-dialog'
import type {
  ConfirmOutcome,
  Reauth,
} from '@/components/confirm-password-dialog'
import type { AgentConnectionDetail } from '@/lib/agent-activity'
import { EXPIRY_DAYS_MAX, agentsQuery } from '@/lib/agents'
import type { AgentKeyIssued } from '@/lib/agents'
import { formatWhen } from '@/lib/format'
import { toFieldErrors } from '@/lib/form-errors'
import { retryAfterSeconds } from '@/lib/retry-after'
import { connectionProblem, toWriteProblem } from '@/lib/write-problem'
import type { WriteProblem } from '@/lib/write-problem'

interface Expiry {
  /** `keep` leaves the date the connection has now. */
  choice: 'keep' | 'never' | 'days'
  days: number
}

interface ReplaceKeyDialogProps {
  connection: AgentConnectionDetail
  isOpen: boolean
  onOpenChange: (isOpen: boolean) => void
  onIssued: (issued: AgentKeyIssued) => void
  onProblem: (problem: WriteProblem) => void
}

/** Swaps a connection's access key for a new one, which also brings an expired connection back. */
export function ReplaceKeyDialog({
  connection,
  isOpen,
  onOpenChange,
  onIssued,
  onProblem,
}: ReplaceKeyDialogProps) {
  const queryClient = useQueryClient()
  const [chosen, setChosen] = useState<Expiry | null>(null)
  const isExpired = connection.status === 'expired'
  const expiry = chosen ?? currentExpiry(connection)

  const replace = async (reauth: Reauth): Promise<ConfirmOutcome> => {
    const failed = "Couldn't replace the key."
    let result
    try {
      result = await api.POST('/api/agents/{id}/rotate-key', {
        params: { path: { id: connection.id } },
        body: { expiry: toRequest(expiry), ...reauth },
      })
    } catch {
      onProblem(connectionProblem(failed))
      return 'confirmed'
    }
    if (result.data) {
      await queryClient.invalidateQueries({ queryKey: agentsQuery.queryKey })
      onIssued(result.data)
      return 'confirmed'
    }
    const { response, error } = result
    if (response.status === 429) {
      return { kind: 'rate-limited', retryAfter: retryAfterSeconds(response) }
    }
    const reauthProblem = toReauthProblem(error)
    if (reauthProblem) return reauthProblem
    // It expired while this was open, so the date it had is no longer a choice
    const [expired] = toFieldErrors(error, ['expiry'] as const)?.expiry ?? []
    if (expired) {
      await queryClient.invalidateQueries({ queryKey: agentsQuery.queryKey })
    }
    onProblem(
      expired
        ? { title: failed, description: expired.message }
        : toWriteProblem(result, failed),
    )
    return 'confirmed'
  }

  return (
    <ConfirmPasswordDialog
      isOpen={isOpen}
      onOpenChange={(open) => {
        if (!open) setChosen(null)
        onOpenChange(open)
      }}
      title="Replace the access key?"
      description={`${consequence(connection)} You’ll see the new key once. Enter your password to copy messages it may read onto the new key. A passkey replaces the key and leaves those messages unreadable to it.`}
      confirmLabel="Replace the key"
      confirmVariant={isExpired ? 'primary' : 'destructive'}
      onConfirm={replace}
    >
      <RadioList
        label="Expires"
        value={expiry.choice}
        onChange={(choice) =>
          setChosen({ ...expiry, choice: choice as Expiry['choice'] })
        }
      >
        {connection.expires_at && !isExpired ? (
          <RadioListItem
            value="keep"
            label={formatWhen(connection.expires_at)}
          />
        ) : null}
        <RadioListItem value="never" label="Never" />
        <RadioListItem value="days" label="After some days" />
      </RadioList>
      {expiry.choice === 'days' ? (
        <NumberInput
          label="Days until it expires"
          width={240}
          units="days"
          min={1}
          max={EXPIRY_DAYS_MAX}
          isIntegerOnly
          isWheelEnabled={false}
          value={expiry.days}
          onChange={(days) => setChosen({ ...expiry, days })}
        />
      ) : null}
    </ConfirmPasswordDialog>
  )
}

function currentExpiry(connection: AgentConnectionDetail): Expiry {
  const choice = !connection.expires_at
    ? 'never'
    : connection.status === 'expired'
      ? 'days'
      : 'keep'
  return { choice, days: 30 }
}

function toRequest({
  choice,
  days,
}: Expiry): components['schemas']['ReplaceKey']['expiry'] {
  switch (choice) {
    case 'keep':
      return null
    case 'never':
      return 'never'
    case 'days':
      return { in_days: days }
  }
}

function consequence(connection: AgentConnectionDetail) {
  if (connection.status !== 'expired') {
    return `The key ending ${connection.key_hint} stops working as soon as you confirm.`
  }
  const back = `A new key brings ${connection.name} back with the permissions it had`
  if (connection.paused_at) return `${back}, paused until you resume it.`
  return connection.schedules > 0
    ? `${back}, and the messages it scheduled go out again.`
    : `${back}.`
}
