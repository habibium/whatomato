import { useEffect, useMemo } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute, useLocation } from '@tanstack/react-router'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { Skeleton } from '@astryxdesign/core/Skeleton'
import { VStack } from '@astryxdesign/core/VStack'

import type { components } from '@/api/schema'

import { api } from '@/api/client'
import { AgentConsent, NEW_CONNECTION } from '@/components/agent-consent'
import type { ConsentResult } from '@/components/agent-consent'
import { AppFrame } from '@/components/app-frame'
import { toReauthProblem } from '@/components/confirm-password-dialog'
import type { Reauth } from '@/components/confirm-password-dialog'
import { ListEmpty } from '@/components/list-empty'
import { PageHeading } from '@/components/page-heading'
import { cleanGrant } from '@/lib/agent-grant'
import { signInCheckQuery, unpackRequest } from '@/lib/agent-sign-in'
import type { AuthorizationRequest, SignInAsk } from '@/lib/agent-sign-in'
import { agentsQuery, presetsQuery } from '@/lib/agents'
import type { AgentPreset } from '@/lib/agents'
import { toFieldErrors } from '@/lib/form-errors'
import { retryAfterSeconds } from '@/lib/retry-after'
import { stringParam } from '@/lib/search'
import { useSessionExpiry } from '@/lib/use-session-expiry'
import { ApiError } from '@/lib/whatsapp'
import { connectionProblem, toWriteProblem } from '@/lib/write-problem'

export const Route = createFileRoute('/_authenticated/agents/sign-in')({
  // A plain function, not zod: route options load with every page
  validateSearch: (search): { request?: string } => ({
    request: stringParam(search.request),
  }),
  component: SignInPage,
})

function SignInPage() {
  const { request: packed } = Route.useSearch()
  const returnTo = useLocation({ select: (location) => location.href })
  const request = useMemo(() => unpackRequest(packed), [packed])

  return (
    <AppFrame>
      {request ? (
        <Asked request={request} returnTo={returnTo} />
      ) : (
        <ListEmpty
          title="Nothing is asking to connect"
          description="This page opens when an app such as Claude or ChatGPT asks to connect to your account. Start from the app, and it brings you here."
          actions={<Button label="Go to agents" href="/agents" />}
        />
      )}
    </AppFrame>
  )
}

function Asked({
  request,
  returnTo,
}: {
  request: AuthorizationRequest
  returnTo: string
}) {
  const check = useQuery(signInCheckQuery(request))
  const isOff = check.error instanceof ApiError && check.error.status === 404
  const presets = useQuery({ ...presetsQuery, enabled: !isOff })
  const isSignedOut = useSessionExpiry(check.error ?? presets.error, returnTo)
  const answer = check.data

  useEffect(() => {
    if (answer?.status === 'redirect') window.location.replace(answer.url)
  }, [answer])

  if (isOff) {
    return (
      <ListEmpty
        title="Agent access is off on this server"
        description="Whoever runs this Whatomato has turned off connecting AI agents."
        actions={<Button label="Go to messages" href="/messages" />}
      />
    )
  }
  if (answer?.status === 'refused') {
    return (
      <ListEmpty
        title="This app can’t be connected"
        description={answer.message}
        actions={<Button label="Go to agents" href="/agents" />}
      />
    )
  }
  if (answer?.status === 'redirect') return <Leaving />
  if (answer && presets.data) {
    return <Consent ask={answer} presets={presets.data} request={request} />
  }
  if (check.isPending || presets.isPending) {
    return (
      <VStack gap={4} aria-busy="true">
        {[0, 1, 2].map((index) => (
          <Skeleton key={index} index={index} width="100%" height={160} />
        ))}
      </VStack>
    )
  }
  if (isSignedOut) return null
  return (
    <Banner
      status="error"
      title="Couldn't check what is asking to connect."
      description="Check your connection and try again."
      endContent={
        <Button
          label="Try again"
          size="sm"
          clickAction={async () => {
            await Promise.all([check.refetch(), presets.refetch()])
          }}
        />
      }
    />
  )
}

function Leaving() {
  return (
    <VStack gap={2} aria-live="polite">
      <PageHeading
        title="Sending you back"
        lede="You can close this tab once the app shows it’s connected."
      />
    </VStack>
  )
}

interface ConsentProps {
  ask: SignInAsk
  presets: AgentPreset[]
  request: AuthorizationRequest
}

function Consent({ ask, presets, request }: ConsentProps) {
  const queryClient = useQueryClient()
  const failed = `Couldn't connect ${ask.client_name}.`

  async function approve(
    pending: {
      choice: string
      name: string
      grant: components['schemas']['Grant']
    },
    reauth: Reauth,
  ): Promise<ConsentResult> {
    const body: components['schemas']['ApproveSignIn'] =
      pending.choice === NEW_CONNECTION
        ? {
            request,
            ...reauth,
            name: pending.name.trim(),
            grant: cleanGrant(pending.grant),
          }
        : { request, ...reauth, connection_id: pending.choice }
    let result
    try {
      result = await api.POST('/api/agents/sign-in/approve', { body })
    } catch {
      return { kind: 'stay', problem: connectionProblem(failed) }
    }
    if (result.data) {
      void queryClient.invalidateQueries({ queryKey: agentsQuery.queryKey })
      window.location.assign(result.data.url)
      return { kind: 'left' }
    }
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

  return (
    <AgentConsent
      idPrefix="sign-in"
      presets={presets}
      ask={{
        clientName: ask.client_name,
        clientHost: ask.client_host,
        redirectHost: ask.redirect_host,
        isLocalOnly: ask.is_local_only,
        connections: ask.connections,
        canAdd: ask.can_add,
      }}
      leaving={{
        title: 'Sending you back',
        lede: 'You can close this tab once the app shows it’s connected.',
      }}
      deny={() => {
        window.location.assign(ask.deny_url)
        return { kind: 'left' }
      }}
      submit={approve}
    />
  )
}
