import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute, useLocation } from '@tanstack/react-router'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { HStack } from '@astryxdesign/core/HStack'
import { Skeleton } from '@astryxdesign/core/Skeleton'
import { TextInput } from '@astryxdesign/core/TextInput'
import { VStack } from '@astryxdesign/core/VStack'

import type { components } from '@/api/schema'

import { api } from '@/api/client'
import { AgentConsent, NEW_CONNECTION } from '@/components/agent-consent'
import type { ConsentResult, ConsentValues } from '@/components/agent-consent'
import { AppFrame } from '@/components/app-frame'
import { toReauthProblem } from '@/components/confirm-password-dialog'
import type { Reauth } from '@/components/confirm-password-dialog'
import { ListEmpty } from '@/components/list-empty'
import { PageHeading } from '@/components/page-heading'
import { cleanGrant } from '@/lib/agent-grant'
import { agentsQuery, presetsQuery } from '@/lib/agents'
import { toFieldErrors } from '@/lib/form-errors'
import {
  TOO_MANY_ATTEMPTS,
  retryAfterSeconds,
  tryAgainIn,
} from '@/lib/retry-after'
import { stringParam } from '@/lib/search'
import { useSessionExpiry } from '@/lib/use-session-expiry'
import { ApiError } from '@/lib/whatsapp'
import { connectionProblem, toWriteProblem } from '@/lib/write-problem'
import type { WriteProblem } from '@/lib/write-problem'

export const Route = createFileRoute('/_authenticated/device')({
  validateSearch: (search): { code?: string } => ({
    code: stringParam(search.code),
  }),
  component: DevicePage,
})

type DeviceAsk = components['schemas']['DeviceAsk']

function DevicePage() {
  const { code: fromUrl } = Route.useSearch()
  const returnTo = useLocation({ select: (location) => location.href })
  const [lookup, setLookup] = useState<{ code: string; n: number } | null>(
    () => (fromUrl ? { code: fromUrl, n: 1 } : null),
  )
  function submit(code: string) {
    setLookup((current) => ({ code, n: (current?.n ?? 0) + 1 }))
  }

  return (
    <AppFrame>
      {lookup ? (
        <Checked lookup={lookup} returnTo={returnTo} onSubmit={submit} />
      ) : (
        <CodeForm initial="" problem={null} onSubmit={submit} />
      )}
    </AppFrame>
  )
}

function CodeForm({
  initial,
  problem,
  onSubmit,
}: {
  initial: string
  problem: WriteProblem | null
  onSubmit: (code: string) => void
}) {
  const [code, setCode] = useState(initial)
  return (
    <form
      noValidate
      onSubmit={(event) => {
        event.preventDefault()
        const next = code.trim()
        if (next) onSubmit(next)
      }}
    >
      <VStack gap={6}>
        <PageHeading
          title="Connect an app"
          lede="Type the code the app showed you."
        />
        {problem ? (
          <Banner
            status="error"
            title={problem.title}
            description={problem.description}
          />
        ) : null}
        <TextInput
          label="Code"
          size="lg"
          width="100%"
          autoComplete="off"
          value={code}
          onChange={setCode}
        />
        <HStack justify="end">
          <Button type="submit" label="Continue" variant="primary" />
        </HStack>
      </VStack>
    </form>
  )
}

function Checked({
  lookup,
  returnTo,
  onSubmit,
}: {
  lookup: { code: string; n: number }
  returnTo: string
  onSubmit: (code: string) => void
}) {
  const check = useQuery({
    // Not under ['agents']: approving invalidates that prefix, and checking a
    // code that was just approved then looks like an unknown code.
    queryKey: ['device-code', lookup.n, lookup.code],
    queryFn: async () => {
      const { data, response } = await api.POST('/api/agents/device/check', {
        body: { user_code: lookup.code },
      })
      if (response.status === 401) throw new ApiError(401)
      if (!data) {
        throw new CheckFailed(response.status, retryAfterSeconds(response))
      }
      return data
    },
    staleTime: Infinity,
    gcTime: 0,
    refetchOnWindowFocus: false,
    retry: (failures, error) =>
      !(error instanceof ApiError && error.status < 500) &&
      !(error instanceof CheckFailed && error.status < 500) &&
      failures < 2,
  })
  const isOff = check.error instanceof CheckFailed && check.error.status === 404
  const presets = useQuery({
    ...presetsQuery,
    enabled: check.data?.status === 'ask',
  })
  const isSignedOut = useSessionExpiry(check.error ?? presets.error, returnTo)

  if (isOff) {
    return (
      <ListEmpty
        title="Agent access is off on this server"
        description="Whoever runs this Whatomato has turned off connecting AI agents."
        actions={<Button label="Go to messages" href="/messages" />}
      />
    )
  }
  if (check.data?.status === 'unknown') {
    return (
      <CodeForm
        key={lookup.n}
        initial={lookup.code}
        problem={{
          title: 'That code didn’t work.',
          description: check.data.message,
        }}
        onSubmit={onSubmit}
      />
    )
  }
  if (check.data?.status === 'ask' && presets.data) {
    return (
      <Decide ask={check.data} userCode={lookup.code} presets={presets.data} />
    )
  }
  if (check.isPending || (check.data?.status === 'ask' && presets.isPending)) {
    return (
      <VStack gap={4} aria-busy="true">
        {[0, 1, 2].map((index) => (
          <Skeleton key={index} index={index} width="100%" height={160} />
        ))}
      </VStack>
    )
  }
  if (isSignedOut) return null
  const failed = check.error instanceof CheckFailed ? check.error : null
  return (
    <Banner
      status="error"
      title={
        failed?.status === 429 ? TOO_MANY_ATTEMPTS : 'Couldn’t check that code.'
      }
      description={
        failed?.status === 429
          ? tryAgainIn(failed.retryAfter)
          : 'Check your connection and try again.'
      }
      endContent={
        <Button
          label="Try again"
          size="sm"
          clickAction={async () => {
            await check.refetch()
          }}
        />
      }
    />
  )
}

function Decide({
  ask,
  userCode,
  presets,
}: {
  ask: DeviceAsk
  userCode: string
  presets: components['schemas']['AgentPreset'][]
}) {
  const queryClient = useQueryClient()
  const [done, setDone] = useState<{ title: string; lede: string } | null>(null)
  const failed = `Couldn't connect ${ask.client_name}.`

  async function approve(
    pending: ConsentValues,
    reauth: Reauth,
  ): Promise<ConsentResult> {
    const body: components['schemas']['ApproveDevice'] =
      pending.choice === NEW_CONNECTION
        ? {
            user_code: userCode,
            ...reauth,
            name: pending.name.trim(),
            grant: cleanGrant(pending.grant),
          }
        : { user_code: userCode, ...reauth, connection_id: pending.choice }
    let result
    try {
      result = await api.POST('/api/agents/device/approve', { body })
    } catch {
      return { kind: 'stay', problem: connectionProblem(failed) }
    }
    if (result.data) {
      void queryClient.invalidateQueries({ queryKey: agentsQuery.queryKey })
      setDone({ title: 'Allowed', lede: result.data.message })
      return { kind: 'left' }
    }
    return refusal(result, failed)
  }

  async function deny(): Promise<ConsentResult> {
    let result
    try {
      result = await api.POST('/api/agents/device/deny', {
        body: { user_code: userCode },
      })
    } catch {
      return {
        kind: 'stay',
        problem: connectionProblem("Couldn't refuse this app."),
      }
    }
    if (result.data) {
      setDone({ title: 'Not allowed', lede: result.data.message })
      return { kind: 'left' }
    }
    const code = (
      result.error as components['schemas']['ErrorBody'] | undefined
    )?.details?.user_code
    if (code?.length) {
      return {
        kind: 'stay',
        problem: {
          title: "Couldn't refuse this app.",
          description: code.join(' '),
        },
      }
    }
    return {
      kind: 'stay',
      problem: toWriteProblem(result, "Couldn't refuse this app."),
    }
  }

  return (
    <AgentConsent
      idPrefix="device"
      presets={presets}
      ask={{
        clientName: ask.client_name,
        clientHost: ask.client_host,
        code: ask.user_code,
        isLocalOnly: ask.is_local_only,
        connections: ask.connections,
        canAdd: ask.can_add,
      }}
      leaving={
        done ?? {
          title: 'You can close this tab',
          lede: 'The app will hear what you decided.',
        }
      }
      deny={deny}
      submit={approve}
    />
  )
}

function refusal(
  result: { response: Response; error?: unknown },
  failed: string,
): ConsentResult {
  const { response, error } = result
  if (response.status === 429) {
    return {
      kind: 'stay',
      outcome: {
        kind: 'rate-limited',
        retryAfter: retryAfterSeconds(response),
      },
    }
  }
  const reauthProblem = toReauthProblem(error)
  if (reauthProblem) return { kind: 'stay', outcome: reauthProblem }
  if (response.status === 409) {
    return {
      kind: 'stay',
      problem: {
        title: 'You have 20 connections already.',
        description:
          'That’s the most an account can have. Revoke one you no longer use, then connect this app again.',
      },
    }
  }
  if (response.status === 404) {
    return {
      kind: 'stay',
      problem: {
        title: failed,
        description:
          'The connection you chose no longer exists. Reload this page to see what’s there now.',
      },
    }
  }
  const details = (error as components['schemas']['ErrorBody'] | undefined)
    ?.details
  if (details?.user_code?.length) {
    return {
      kind: 'stay',
      problem: { title: failed, description: details.user_code.join(' ') },
    }
  }
  if (details?.request?.length) {
    return {
      kind: 'stay',
      problem: { title: failed, description: details.request.join(' ') },
    }
  }
  const grant = details?.grant ?? []
  const fields = toFieldErrors(error, ['name'] as const)
  if (grant.length || fields) {
    return {
      kind: 'stay',
      grantProblems: grant,
      nameError: fields?.name?.[0]?.message,
    }
  }
  return { kind: 'stay', problem: toWriteProblem(result, failed) }
}

class CheckFailed extends Error {
  readonly status: number
  readonly retryAfter?: number

  constructor(status: number, retryAfter?: number) {
    super(`Request failed with ${status}`)
    this.name = 'CheckFailed'
    this.status = status
    this.retryAfter = retryAfter
  }
}
