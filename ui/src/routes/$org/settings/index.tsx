// An org's general settings: the project role members get, how long
// personal tokens may last, and the role rule, with a way to try a rule on
// your own sign-in before saving it (design/auth.md, sections 5 and A4).
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { useState } from 'react'
import { api, call, type Schemas } from '~/api/client'
import { orgQuery } from '~/api/queries'
import { isReauth } from '~/api/reauth'
import { Button } from '~/components/Button'
import { Field, Section, Select, TextArea, TextInput } from '~/components/Form'
import { ErrorPanel } from '~/components/Panels'
import type { ProjectRole } from '~/lib/access'

export const Route = createFileRoute('/$org/settings/')({
  component: General,
})

type UpdateOrg = Schemas['UpdateOrg']

function General() {
  const { org } = Route.useParams()
  const q = useQuery(orgQuery(org))
  const qc = useQueryClient()
  const save = useMutation({
    mutationFn: (body: UpdateOrg) =>
      call(api.PATCH('/api/v1/orgs/{org}', { params: { path: { org } }, body })),
    onSuccess: (o) => qc.setQueryData(orgQuery(org).queryKey, o),
  })
  if (q.error) return <ErrorPanel error={q.error} />
  if (!q.data) return null
  const o = q.data
  return (
    <>
      {save.error && !isReauth(save.error) && <ErrorPanel error={save.error} title="Not saved" />}
      <Section
        title="Members' project role"
        description="What every member may do on every project. A project can give someone more; viewers read, owners manage."
      >
        <Field label="Default project role">
          {(id) => (
            <Select
              id={id}
              value={o.default_project_role}
              onChange={(e) =>
                save.mutate({
                  default_project_role: e.target.value as ProjectRole,
                })
              }
            >
              <option value="read">read: see runs, logs and files</option>
              <option value="run">run: also start, cancel and rerun</option>
              <option value="manage">manage: also settings, secrets and schedules</option>
            </Select>
          )}
        </Field>
      </Section>
      <TokenLifetime max={o.token_max_days} onSave={(d) => save.mutate({ token_max_days: d })} />
      <RoleRule org={org} rule={o.role_rule ?? ''} onSave={(r) => save.mutate({ role_rule: r })} />
    </>
  )
}

function TokenLifetime({ max, onSave }: { max: number; onSave: (days: number) => void }) {
  const [days, setDays] = useState(String(max))
  const n = Number(days)
  const valid = Number.isInteger(n) && n >= 1 && n <= 3650
  return (
    <Section
      title="Personal tokens"
      description="The longest a personal token may last. Tokens made before keep their expiry."
    >
      <form
        className="flex items-end gap-2"
        onSubmit={(e) => {
          e.preventDefault()
          if (valid) onSave(n)
        }}
      >
        <Field label="Longest lifetime, in days" hint="1 to 3650">
          {(id) => (
            <TextInput
              id={id}
              type="number"
              min={1}
              max={3650}
              value={days}
              onChange={(e) => setDays(e.target.value)}
              className="w-28"
            />
          )}
        </Field>
        <Button type="submit" disabled={!valid || n === max}>
          Save
        </Button>
      </form>
    </Section>
  )
}

const EXAMPLE = '"platform" in claims.groups ? "owner" : "eng" in claims.groups ? "member" : ""'

function RoleRule({
  org,
  rule,
  onSave,
}: {
  org: string
  rule: string
  onSave: (rule: string) => void
}) {
  const [text, setText] = useState(rule)
  const trial = useMutation({
    mutationFn: (r: string) =>
      call(
        api.POST('/api/v1/orgs/{org}/role-rule/try', {
          params: { path: { org } },
          body: { rule: r },
        }),
      ),
  })
  return (
    <Section
      title="Role rule"
      description={
        <>
          A CEL rule over the claims of each sign-in, giving <code>"owner"</code>,{' '}
          <code>"member"</code>, <code>"viewer"</code> or <code>""</code>. It runs at every sign-in;
          a role someone was given by hand still counts, and the higher one wins. Empty removes the
          rule and leaves the roles it gave.
        </>
      }
    >
      <Field label="Rule" hint={`For example: ${EXAMPLE}`}>
        {(id) => (
          <TextArea
            id={id}
            rows={3}
            spellCheck={false}
            value={text}
            placeholder={EXAMPLE}
            onChange={(e) => setText(e.target.value)}
          />
        )}
      </Field>
      <div className="flex gap-2">
        <Button variant="primary" disabled={text === rule} onClick={() => onSave(text)}>
          Save
        </Button>
        <Button disabled={text.trim() === '' || trial.isPending} onClick={() => trial.mutate(text)}>
          Try with my sign-in
        </Button>
      </div>
      {trial.error && !isReauth(trial.error) && (
        <ErrorPanel error={trial.error} title="Can't try it" />
      )}
      {trial.data && (
        <div className="space-y-2 rounded-lg border border-subtle bg-canvas p-3 text-[13px]">
          <p>
            With your sign-in's claims, this rule gives{' '}
            <span className="font-medium" data-testid="rule-result">
              {trial.data.role ? `the ${trial.data.role} role` : 'no role'}
            </span>
            .
          </p>
          <details>
            <summary className="cursor-pointer text-secondary">Your claims</summary>
            <pre className="mt-2 max-h-64 overflow-auto font-mono text-[12px]">
              {JSON.stringify(trial.data.claims, null, 2)}
            </pre>
          </details>
        </div>
      )}
    </Section>
  )
}
