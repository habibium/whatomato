import { useState } from 'react'
import { useForm } from '@tanstack/react-form'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { FormLayout } from '@astryxdesign/core/FormLayout'
import { useAnnounce } from '@astryxdesign/core/hooks'
import { VStack } from '@astryxdesign/core/VStack'
import { z } from 'zod'

import { api } from '@/api/client'
import { PasswordField } from '@/components/password-field'
import { SettingsSection } from '@/components/settings-section'
import { toFieldErrors, toStatusMessage } from '@/lib/form-errors'
import {
  TOO_MANY_ATTEMPTS,
  retryAfterSeconds,
  tryAgainIn,
} from '@/lib/retry-after'

const schema = z.object({
  currentPassword: z.string().min(1, 'Enter your current password'),
  password: z
    .string()
    .min(8, 'Use at least 8 characters')
    .max(128, 'Use at most 128 characters'),
})

const fieldNames = ['current_password', 'password'] as const

/**
 * Changes the password while signed in. The key for kept messages is re-wrapped, so history stays
 * readable. A reset, which does not know this password, is the path that drops it.
 */
export function PasswordSection() {
  const announce = useAnnounce()
  const [problem, setProblem] = useState<
    'failed' | { kind: 'rate-limited'; retryAfter?: number } | null
  >(null)
  const [saved, setSaved] = useState(false)

  const form = useForm({
    defaultValues: { currentPassword: '', password: '' },
    validators: { onSubmit: schema },
    canSubmitWhenInvalid: true,
    listeners: {
      onChange: () => {
        setProblem(null)
        setSaved(false)
      },
    },
    onSubmit: async ({ value, formApi }) => {
      try {
        const { error, response } = await api.POST(
          '/api/auth/change-password',
          {
            body: {
              current_password: value.currentPassword,
              password: value.password,
            },
          },
        )
        if (response.ok) {
          formApi.reset()
          setSaved(true)
          announce('Password saved.')
          return
        }
        const fields = toFieldErrors(error, fieldNames)
        if (fields) {
          formApi.setErrorMap({
            onSubmit: {
              fields: {
                currentPassword: fields.current_password,
                password: fields.password,
              },
            },
          })
        } else if (response.status === 429) {
          setProblem({
            kind: 'rate-limited',
            retryAfter: retryAfterSeconds(response),
          })
        } else {
          setProblem('failed')
        }
      } catch {
        setProblem('failed')
      }
    },
  })

  return (
    <SettingsSection
      id="password"
      title="Password"
      description="Changing it keeps the messages Whatomato has stored readable. Resetting it from the sign-in page does not: connections that already had a message keep it, and the rest cannot be opened."
    >
      <form
        noValidate
        onSubmit={(event) => {
          event.preventDefault()
          void form.handleSubmit()
        }}
      >
        <VStack gap={4}>
          {saved ? (
            <Banner
              status="success"
              title="Password saved."
              description="Messages Whatomato keeps stay readable."
            />
          ) : null}
          {problem === 'failed' ? (
            <Banner
              status="error"
              title="Couldn't save the password."
              description="Something went wrong on our side. Try again in a moment."
            />
          ) : null}
          {problem && problem !== 'failed' ? (
            <Banner
              status="error"
              title={TOO_MANY_ATTEMPTS}
              description={tryAgainIn(problem.retryAfter)}
            />
          ) : null}
          <FormLayout defaultOptionality="required">
            <form.Field name="currentPassword">
              {(field) => (
                <PasswordField
                  label="Current password"
                  value={field.state.value}
                  onChange={(next) => field.handleChange(next)}
                  onBlur={field.handleBlur}
                  htmlName={field.name}
                  autoComplete="current-password"
                  isInvalid={
                    field.state.meta.isTouched && !field.state.meta.isValid
                  }
                  errorMessage={toStatusMessage(field.state.meta.errors)}
                />
              )}
            </form.Field>
            <form.Field name="password">
              {(field) => (
                <PasswordField
                  label="New password"
                  value={field.state.value}
                  onChange={(next) => field.handleChange(next)}
                  onBlur={field.handleBlur}
                  htmlName={field.name}
                  autoComplete="new-password"
                  isInvalid={
                    field.state.meta.isTouched && !field.state.meta.isValid
                  }
                  errorMessage={toStatusMessage(field.state.meta.errors)}
                />
              )}
            </form.Field>
          </FormLayout>
          <form.Subscribe selector={(state) => state.isSubmitting}>
            {(isSubmitting) => (
              <Button
                label="Save password"
                type="submit"
                variant="primary"
                isLoading={isSubmitting}
              />
            )}
          </form.Subscribe>
        </VStack>
      </form>
    </SettingsSection>
  )
}
