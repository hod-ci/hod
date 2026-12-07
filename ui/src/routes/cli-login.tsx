// `hod login`'s consent page (design/auth.md, section 6): the CLI opens
// it with the port it listens on, a state and a PKCE challenge, and the
// token it asks for. Approving makes a one-time code and sends the browser
// back to the CLI on 127.0.0.1, which trades the code for the token. The
// page itself never sees the token. A token belongs to a membership: a
// server admin who isn't a member of the org can join it as an owner here.
import { useMutation, useQuery } from '@tanstack/react-query'
import { createFileRoute, redirect } from '@tanstack/react-router'
import { useState } from 'react'
import { api, call, isUnauthorized, type Schemas } from '~/api/client'
import { currentSessionQuery, serverQuery } from '~/api/queries'
import { isReauth } from '~/api/reauth'
import { Button } from '~/components/Button'
import { JoinAsOwner } from '~/components/JoinAsOwner'
import { Mark } from '~/components/Mark'
import { ErrorPanel } from '~/components/Panels'
import { Centered } from './__root'

type TokenRole = Schemas['TokenRole']
const roles: TokenRole[] = ['read', 'run', 'manage', 'owner']

interface CliLoginSearch {
  port: number
  state: string
  code_challenge: string
  name: string
  org?: string
  role?: TokenRole
  days?: number
}

const str = (v: unknown) => (typeof v === 'string' ? v : typeof v === 'number' ? String(v) : '')

export const Route = createFileRoute('/cli-login')({
  validateSearch: (s: Record<string, unknown>): CliLoginSearch => {
    const out: CliLoginSearch = {
      port: Number(str(s.port)),
      state: str(s.state),
      code_challenge: str(s.code_challenge),
      name: str(s.name) || 'hod',
    }
    if (str(s.org)) out.org = str(s.org)
    const role = str(s.role) as TokenRole
    if (roles.includes(role)) out.role = role
    const days = Number(str(s.days))
    if (Number.isInteger(days) && days > 0) out.days = days
    return out
  },
  beforeLoad: async ({ context, location }) => {
    await Promise.all([
      context.queryClient.fetchQuery(currentSessionQuery),
      context.queryClient.ensureQueryData(serverQuery),
    ]).catch((e: unknown) => {
      if (isUnauthorized(e)) throw redirect({ to: '/login', search: { next: location.href } })
      throw e
    })
  },
  component: CliLogin,
})

/** What a token's cap lets it do. */
const roleText: Record<TokenRole, string> = {
  read: 'read runs, logs and files',
  run: 'also trigger, cancel and rerun runs',
  manage: "also change projects' settings, secrets and schedules",
  owner: "also the org's secrets, runners, members and settings",
}

function CliLogin() {
  const search = Route.useSearch()
  const session = useQuery(currentSessionQuery).data
  const server = useQuery(serverQuery).data
  const orgs = session?.orgs ?? []
  const [org, setOrg] = useState(orgs.some((m) => m.org === search.org) ? search.org : orgs[0]?.org)
  // A server admin can join the org the CLI asked for, or with no org at
  // all, the server's.
  const member = (o: string) => orgs.some((m) => m.org === o)
  const joinable =
    session?.server_admin && session.user
      ? search.org && !member(search.org)
        ? search.org
        : orgs.length === 0
          ? server?.org
          : undefined
      : undefined
  const valid =
    Number.isInteger(search.port) &&
    search.port >= 1024 &&
    search.port <= 65535 &&
    search.state !== '' &&
    search.code_challenge !== ''
  const back = (query: string) => `http://127.0.0.1:${search.port}/callback?${query}`

  const approve = useMutation({
    mutationFn: (o: string) =>
      call(
        api.POST('/api/v1/orgs/{org}/tokens/cli-codes', {
          params: { path: { org: o } },
          body: {
            port: search.port,
            state: search.state,
            code_challenge: search.code_challenge,
            name: search.name,
            ...(search.role ? { role: search.role } : {}),
            ...(search.days ? { days: search.days } : {}),
          },
        }),
      ),
    // The browser goes to the CLI with the code: never into history. A
    // `reauth` answer is handled for every change in main.tsx: it signs in
    // again and comes back here.
    onSuccess: (r) => window.location.replace(r.redirect),
  })
  const deny = () =>
    window.location.replace(back(`error=access_denied&state=${encodeURIComponent(search.state)}`))

  if (!valid) {
    return (
      <Centered>
        <ErrorPanel
          title="This link isn't from hod login"
          error="Run hod login again, and open the address it prints."
        />
      </Centered>
    )
  }
  const join = joinable && session?.user && (
    <JoinAsOwner org={joinable} user={session.user.id} onJoined={() => setOrg(joinable)} />
  )
  if (join && orgs.length === 0) {
    return (
      <Centered>
        <div className="mb-4 flex items-center gap-2">
          <Mark className="size-6" />
          <h1 className="font-semibold text-[17px]">Log in to the Hod CLI?</h1>
        </div>
        <p className="pb-2 text-secondary">Personal tokens work in an org you're a member of.</p>
        {join}
      </Centered>
    )
  }
  if (!org) {
    return (
      <Centered>
        <ErrorPanel
          title="No org to log in to"
          error="Personal tokens work in an org you're a member of. Ask an org owner for a role."
        />
      </Centered>
    )
  }
  const membership = orgs.find((m) => m.org === org)
  return (
    <Centered>
      <div className="mb-4 flex items-center gap-2">
        <Mark className="size-6" />
        <h1 className="font-semibold text-[17px]">Log in to the Hod CLI?</h1>
      </div>
      <p className="text-secondary">
        <span className="font-medium text-primary">{search.name}</span> asks for a personal token.
        Approve only if you just ran <code className="font-mono text-primary">hod login</code>{' '}
        yourself.
      </p>
      {join && <div className="pt-2">{join}</div>}
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 py-2 text-[13px]">
        <dt className="text-secondary">Org</dt>
        <dd>
          {orgs.length > 1 ? (
            <select
              value={org}
              onChange={(e) => setOrg(e.target.value)}
              className="h-7 rounded-md border border-strong bg-surface px-2"
            >
              {orgs.map((m) => (
                <option key={m.org} value={m.org}>
                  {m.org}
                </option>
              ))}
            </select>
          ) : (
            org
          )}
        </dd>
        <dt className="text-secondary">Can</dt>
        <dd>
          {search.role
            ? `${search.role}: ${roleText[search.role]}`
            : `whatever your role (${membership?.role ?? 'none'}) allows`}
          , never more than you can
        </dd>
        <dt className="text-secondary">Lasts</dt>
        <dd>
          {search.days ? `${search.days} days` : "30 days (fewer if the org's limit is lower)"}, or
          until you revoke it
        </dd>
      </dl>
      {approve.error && !isReauth(approve.error) && <ErrorPanel error={approve.error} />}
      <div className="flex gap-2 pt-2">
        <Button
          variant="primary"
          disabled={approve.isPending}
          onClick={() => approve.mutate(org)}
          className="flex-1 justify-center"
        >
          {approve.isPending ? 'Approving…' : 'Approve'}
        </Button>
        <Button onClick={deny} className="flex-1 justify-center">
          Deny
        </Button>
      </div>
    </Centered>
  )
}
