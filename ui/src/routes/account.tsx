// Your account (design/auth.md, phase A4): who you are at which provider,
// your orgs and roles, and your personal tokens in every org, with a way to
// make one. Making a token needs a recent sign-in, as `kiln login` does.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute, Link, redirect } from '@tanstack/react-router'
import { useState } from 'react'
import { api, call, isUnauthorized, type Schemas } from '~/api/client'
import { currentSessionQuery, myTokensQuery, orgQuery } from '~/api/queries'
import { isReauth } from '~/api/reauth'
import { PlainShell } from '~/components/AppShell'
import { Button } from '~/components/Button'
import { CopyField, Field, RoleBadge, Section, Select, TextInput } from '~/components/Form'
import { ErrorPanel } from '~/components/Panels'
import { TokenTable } from '~/components/Tokens'
import type { OrgRole } from '~/lib/access'
import { identitiesText } from '~/lib/identities'

export const Route = createFileRoute('/account')({
  beforeLoad: async ({ context, location }) => {
    try {
      await context.queryClient.fetchQuery(currentSessionQuery)
    } catch (e) {
      if (isUnauthorized(e)) throw redirect({ to: '/login', search: { next: location.href } })
      throw e
    }
  },
  component: Account,
})

type TokenRole = Schemas['TokenRole']

/** The highest cap a token may have for each org role (design/auth.md, section 6). */
const highest: Record<OrgRole, TokenRole> = { viewer: 'read', member: 'manage', owner: 'owner' }
const caps: TokenRole[] = ['read', 'run', 'manage', 'owner']

function Account() {
  const session = useQuery(currentSessionQuery).data
  const user = session?.user
  return (
    <PlainShell title="Your account">
      {!user ? (
        <ErrorPanel
          title="The admin token has no account"
          error="Sign in through a provider to have an account, orgs and personal tokens."
        />
      ) : (
        <>
          <Section title={user.name}>
            <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-[13px]">
              <dt className="text-secondary">Signs in with</dt>
              <dd>{identitiesText(user.identities ?? []) || '—'}</dd>
              {user.email && (
                <>
                  <dt className="text-secondary">Email</dt>
                  <dd>{user.email}</dd>
                </>
              )}
              <dt className="text-secondary">Orgs</dt>
              <dd className="flex flex-wrap gap-2">
                {session.orgs.length === 0 && 'none yet'}
                {session.orgs.map((m) => (
                  <Link
                    key={m.org}
                    to="/$org"
                    params={{ org: m.org }}
                    className="inline-flex items-center gap-1.5 hover:underline"
                  >
                    {m.org} <RoleBadge role={m.role} />
                  </Link>
                ))}
              </dd>
              {session.server_admin && (
                <>
                  <dt className="text-secondary">Server</dt>
                  <dd>admin</dd>
                </>
              )}
            </dl>
          </Section>
          <Tokens orgs={session.orgs} />
        </>
      )}
    </PlainShell>
  )
}

function Tokens({ orgs }: { orgs: Schemas['Membership'][] }) {
  const qc = useQueryClient()
  const q = useQuery(myTokensQuery)
  const [making, setMaking] = useState(false)
  const refresh = () => void qc.invalidateQueries({ queryKey: myTokensQuery.queryKey })
  return (
    <Section
      title="Personal tokens"
      description={
        <>
          Tokens for the API and the CLI, one org each. A token does at most what you may, capped at
          its role. <code className="font-mono">kiln login</code> makes one for you.
        </>
      }
      actions={
        orgs.length > 0 &&
        !making && (
          <Button variant="primary" onClick={() => setMaking(true)}>
            New token
          </Button>
        )
      }
    >
      {making && <NewToken orgs={orgs} onDone={() => setMaking(false)} onMade={refresh} />}
      {q.error ? (
        <ErrorPanel error={q.error} />
      ) : q.data ? (
        <TokenTable tokens={q.data.tokens} showOrg onRevoked={refresh} />
      ) : null}
    </Section>
  )
}

function NewToken({
  orgs,
  onDone,
  onMade,
}: {
  orgs: Schemas['Membership'][]
  onDone: () => void
  onMade: () => void
}) {
  const [org, setOrg] = useState(orgs[0]?.org ?? '')
  const [name, setName] = useState('')
  const [role, setRole] = useState<TokenRole | ''>('')
  const [days, setDays] = useState('30')
  const membership = orgs.find((m) => m.org === org)
  // The org's longest token lifetime, so the form says it before the server does.
  const maxDays = useQuery({ ...orgQuery(org), enabled: org !== '' }).data?.token_max_days
  const allowed = membership ? caps.slice(0, caps.indexOf(highest[membership.role]) + 1) : []
  const make = useMutation({
    mutationFn: () =>
      call(
        api.POST('/api/v1/orgs/{org}/tokens', {
          params: { path: { org } },
          body: { name, days: Number(days), ...(role ? { role } : {}) },
        }),
      ),
    onSuccess: onMade,
  })
  if (make.data) {
    return (
      <div className="space-y-2">
        <CopyField
          value={make.data.token}
          note={`Copy it now: it isn't shown again. It works in ${make.data.info.org} until ${new Date(make.data.info.expires_at).toLocaleDateString()}.`}
        />
        <Button onClick={onDone}>Done</Button>
      </div>
    )
  }
  return (
    <form
      className="flex flex-wrap items-end gap-3 rounded-lg border border-subtle p-3"
      onSubmit={(e) => {
        e.preventDefault()
        make.mutate()
      }}
    >
      <Field label="Name">
        {(id) => (
          <TextInput
            id={id}
            required
            maxLength={100}
            placeholder="What it's for"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        )}
      </Field>
      <Field label="Org">
        {(id) => (
          <Select
            id={id}
            value={org}
            onChange={(e) => {
              setOrg(e.target.value)
              // A cap chosen for the last org may be above your role in this one.
              setRole('')
            }}
          >
            {orgs.map((m) => (
              <option key={m.org} value={m.org}>
                {m.org}
              </option>
            ))}
          </Select>
        )}
      </Field>
      <Field label="Can">
        {(id) => (
          <Select id={id} value={role} onChange={(e) => setRole(e.target.value as TokenRole | '')}>
            <option value="">all your role allows</option>
            {allowed.map((r) => (
              <option key={r} value={r}>
                {r}
              </option>
            ))}
          </Select>
        )}
      </Field>
      <Field label="Days">
        {(id) => (
          <TextInput
            id={id}
            type="number"
            min={1}
            max={maxDays}
            value={days}
            onChange={(e) => setDays(e.target.value)}
            className="w-20"
          />
        )}
      </Field>
      <Button type="submit" variant="primary" disabled={!name.trim() || make.isPending}>
        Make the token
      </Button>
      <Button onClick={onDone}>Cancel</Button>
      {make.error && !isReauth(make.error) && (
        <div className="w-full">
          <ErrorPanel error={make.error} title="No token made" />
        </div>
      )}
    </form>
  )
}
