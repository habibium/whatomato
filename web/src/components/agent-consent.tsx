import { useEffect, useRef, useState } from 'react'
import { useForm, useStore } from '@tanstack/react-form'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { Divider } from '@astryxdesign/core/Divider'
import { HStack } from '@astryxdesign/core/HStack'
import { List, ListItem } from '@astryxdesign/core/List'
import { RadioList, RadioListItem } from '@astryxdesign/core/RadioList'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import { VStack } from '@astryxdesign/core/VStack'
import { z } from 'zod'

import { PermissionEditor } from '@/components/agent-permissions'
import { ConfirmPasswordDialog } from '@/components/confirm-password-dialog'
import type {
  ConfirmOutcome,
  Reauth,
} from '@/components/confirm-password-dialog'
import { PageHeading } from '@/components/page-heading'
import { SettingsSection } from '@/components/settings-section'
import { cleanGrant } from '@/lib/agent-grant'
import type { Grant } from '@/lib/agent-grant'
import type { AgentPreset } from '@/lib/agents'
import { toFieldStatus } from '@/lib/form-errors'
import type { WriteProblem } from '@/lib/write-problem'

/** The choice that makes a new connection instead of signing in to one that exists. */
export const NEW_CONNECTION = 'new'

const NAME_MAX = 60
const DEFAULT_PRESET = 'ask_before_sending'

const schema = z
  .object({
    choice: z.string(),
    name: z.string(),
    grant: z.custom<Grant>(),
  })
  .superRefine((values, context) => {
    if (values.choice !== NEW_CONNECTION) return
    const name = values.name.trim()
    if (name.length < 1 || name.length > NAME_MAX) {
      context.addIssue({
        code: 'custom',
        path: ['name'],
        message: name
          ? `Keep it to ${NAME_MAX} characters`
          : 'Name the connection, such as “Claude on my phone”',
      })
    }
  })

/** What both consent screens need, whether the app arrived by a redirect or a device code. */
export interface ConsentAsk {
  clientName: string
  clientHost: string
  redirectHost?: string
  /** The device code, shown so the owner can match it to the one the app printed. */
  code?: string
  isLocalOnly: boolean
  connections: Array<{
    id: string
    name: string
    grant_problem?: string | null
    summary: string[]
  }>
  canAdd: boolean
}

export type ConsentValues = z.infer<typeof schema>

/** `left` closes the screen. `stay` keeps it open, with whatever the server objected to. */
export type ConsentResult =
  | { kind: 'left' }
  | {
      kind: 'stay'
      outcome?: ConfirmOutcome
      problem?: WriteProblem
      grantProblems?: string[]
      nameError?: string
    }

/**
 * The permission screen shared by the OAuth redirect and the device code. The page owns the
 * request; this owns the form, the password dialog, and where a refusal lands.
 */
export function AgentConsent({
  ask,
  presets,
  idPrefix,
  submit,
  deny,
  leaving,
}: {
  ask: ConsentAsk
  presets: AgentPreset[]
  idPrefix: string
  submit: (values: ConsentValues, reauth: Reauth) => Promise<ConsentResult>
  deny: () => Promise<ConsentResult> | ConsentResult
  leaving: { title: string; lede: string }
}) {
  const formRef = useRef<HTMLFormElement>(null)
  const bannerRef = useRef<HTMLDivElement>(null)
  const [problem, setProblem] = useState<WriteProblem | null>(null)
  const [grantProblems, setGrantProblems] = useState<string[]>([])
  const [pending, setPending] = useState<ConsentValues | null>(null)
  const [left, setLeft] = useState(false)

  const canChoose = ask.connections.length > 0
  const isFull = !ask.canAdd && !canChoose

  const form = useForm({
    defaultValues: {
      choice: ask.connections[0]?.id ?? NEW_CONNECTION,
      name: ask.clientName.slice(0, NAME_MAX),
      grant: startingGrant(presets) as Grant,
    } as ConsentValues,
    validators: { onSubmit: schema },
    canSubmitWhenInvalid: true,
    listeners: {
      onChange: () => setProblem(null),
    },
    onSubmitInvalid: () => revealInvalid(formRef.current),
    onSubmit: ({ value }) => setPending(value),
  })
  const choice = useStore(form.store, (state) => state.values.choice)

  useEffect(() => {
    if (problem || grantProblems.length) {
      bannerRef.current?.scrollIntoView({ block: 'nearest' })
    }
  }, [problem, grantProblems])

  function apply(result: ConsentResult): ConfirmOutcome {
    if (result.kind === 'left') {
      setLeft(true)
      return 'confirmed'
    }
    if (result.problem) setProblem(result.problem)
    if (result.grantProblems) setGrantProblems(result.grantProblems)
    if (result.nameError) {
      form.setErrorMap({
        onSubmit: {
          fields: { name: [{ message: result.nameError }] },
        },
      })
      revealInvalid(formRef.current)
    }
    return result.outcome ?? 'confirmed'
  }

  async function confirm(reauth: Reauth): Promise<ConfirmOutcome> {
    if (!pending) return 'failed'
    return apply(await submit(pending, reauth))
  }

  if (left) {
    return (
      <VStack gap={2} aria-live="polite">
        <PageHeading title={leaving.title} lede={leaving.lede} />
      </VStack>
    )
  }

  return (
    <>
      <form
        ref={formRef}
        noValidate
        onSubmit={(event) => {
          event.preventDefault()
          void form.handleSubmit()
        }}
      >
        <VStack gap={8}>
          <PageHeading
            title={`Connect ${ask.clientName}?`}
            lede="It’s asking to use your WhatsApp through Whatomato. It gets only what you allow here, and you can pause or revoke it whenever you like."
          />

          {problem ? (
            <VStack ref={bannerRef}>
              <Banner
                status="error"
                title={problem.title}
                description={problem.description}
              />
            </VStack>
          ) : null}

          <SettingsSection
            id={`${idPrefix}-app`}
            title="Who is asking"
            description="What the app says about itself. Whatomato can check where its details are published, not that the name is true."
          >
            <List hasDividers density="compact">
              <ListItem
                label="Calls itself"
                endContent={<Text>{ask.clientName}</Text>}
              />
              <ListItem
                label="Published at"
                endContent={<Text>{ask.clientHost}</Text>}
              />
              {ask.code ? (
                <ListItem label="Code" endContent={<Text>{ask.code}</Text>} />
              ) : null}
              {ask.redirectHost ? (
                <ListItem
                  label="Sends you back to"
                  endContent={<Text>{ask.redirectHost}</Text>}
                />
              ) : null}
            </List>
            {ask.isLocalOnly ? (
              <Banner
                status="warning"
                title="This app runs on this computer."
                description={`Any program on this computer can claim to be ${ask.clientName}. Go on only if you started this yourself, just now.`}
              />
            ) : null}
          </SettingsSection>

          <Divider />

          {isFull ? (
            <Banner
              status="error"
              title="You have 20 connections already."
              description="That’s the most an account can have. Revoke one you no longer use, then start again from the app."
              endContent={
                <Button label="Go to agents" size="sm" href="/agents" />
              }
            />
          ) : null}

          {canChoose ? (
            <>
              <SettingsSection
                id={`${idPrefix}-connection`}
                title="Connection"
                description="This app has connected before. Signing in again keeps that connection’s permissions and its activity."
              >
                <form.Field name="choice">
                  {(field) => (
                    <RadioList
                      label="Connection"
                      isLabelHidden
                      value={field.state.value}
                      onChange={(value) => field.handleChange(value)}
                    >
                      {ask.connections.map((connection) => (
                        <RadioListItem
                          key={connection.id}
                          value={connection.id}
                          label={`Sign in again to ${connection.name}`}
                          description={
                            connection.grant_problem ??
                            connection.summary.slice(0, 2).join(' ')
                          }
                        />
                      ))}
                      {ask.canAdd ? (
                        <RadioListItem
                          value={NEW_CONNECTION}
                          label="Make a new connection"
                          description="With a name and permissions of its own."
                        />
                      ) : null}
                    </RadioList>
                  )}
                </form.Field>
              </SettingsSection>
              <Divider />
            </>
          ) : null}

          {choice === NEW_CONNECTION && !isFull ? (
            <>
              <SettingsSection
                id={`${idPrefix}-name`}
                title="Name"
                description="What to call this connection, so you can tell your agents apart."
              >
                <form.Field name="name">
                  {(field) => (
                    <TextInput
                      label="Name"
                      isLabelHidden
                      size="lg"
                      width="100%"
                      htmlName={field.name}
                      autoComplete="off"
                      value={field.state.value}
                      onChange={(value) => field.handleChange(value)}
                      onBlur={field.handleBlur}
                      status={toFieldStatus(field.state.meta)}
                    />
                  )}
                </form.Field>
              </SettingsSection>

              <Divider />

              <form.Field name="grant">
                {(field) => (
                  <VStack ref={grantProblems.length ? bannerRef : undefined}>
                    <PermissionEditor
                      value={field.state.value}
                      onChange={(grant) => {
                        setGrantProblems([])
                        field.handleChange(grant)
                      }}
                      presets={presets}
                      problems={grantProblems}
                    />
                  </VStack>
                )}
              </form.Field>

              <Divider />
            </>
          ) : null}

          <HStack gap={2} justify="end">
            <Button
              label="Don’t allow"
              variant="secondary"
              clickAction={() => {
                void Promise.resolve(deny()).then(apply)
              }}
            />
            {isFull ? null : (
              <Button
                type="submit"
                label={choice === NEW_CONNECTION ? 'Allow' : 'Sign in again'}
                variant="primary"
              />
            )}
          </HStack>
        </VStack>
      </form>

      <ConfirmPasswordDialog
        isOpen={pending !== null}
        onOpenChange={(isOpen) => {
          if (!isOpen) setPending(null)
        }}
        title="Confirm it’s you"
        description={`Enter your password to copy messages this connection may read. A passkey connects ${ask.clientName} and leaves older messages unreadable to it.`}
        confirmLabel={choice === NEW_CONNECTION ? 'Allow' : 'Sign in again'}
        onConfirm={confirm}
      />
    </>
  )
}

function startingGrant(presets: readonly AgentPreset[]) {
  const preset =
    presets.find((item) => item.id === DEFAULT_PRESET) ?? presets[0]
  return preset ? cleanGrant(preset.grant) : null
}

/** A long form can fail on a field that's out of view. */
function revealInvalid(form: HTMLFormElement | null) {
  requestAnimationFrame(() => {
    form
      ?.querySelector('[aria-invalid="true"]')
      ?.scrollIntoView({ block: 'center' })
  })
}
