// Joining an org through an invite link (design/auth.md, phase A4). The
// link is /invite#kiln_inv_…: the secret is in the fragment, so it never
// reaches a server's or a proxy's logs. It is kept in sessionStorage while
// the browser signs in, then sent once, with Join.
import { useMutation, useQuery } from '@tanstack/react-query'
import { createFileRoute, Link } from '@tanstack/react-router'
import { useState } from 'react'
import { ApiError, api, call } from '~/api/client'
import { currentSessionQuery } from '~/api/queries'
import { Button } from '~/components/Button'
import { KilnMark } from '~/components/KilnMark'
import { ErrorPanel } from '~/components/Panels'
import { Centered } from './__root'

export const Route = createFileRoute('/invite')({
  component: Invite,
})

const KEY = 'kiln-invite'
const PREFIX = 'kiln_inv_'

/** The invite's secret: from the link's fragment (then dropped from the
 * address bar), else from before signing in. */
function takeToken(): string | null {
  const hash = window.location.hash.slice(1)
  if (hash.startsWith(PREFIX)) {
    sessionStorage.setItem(KEY, hash)
    window.history.replaceState(null, '', window.location.pathname)
  }
  return sessionStorage.getItem(KEY)
}

function Invite() {
  const [token] = useState(takeToken)
  const session = useQuery(currentSessionQuery)
  const join = useMutation({
    mutationFn: (t: string) => call(api.POST('/api/v1/invites/accept', { body: { token: t } })),
    onSettled: (_, e) => {
      // Used or refused, the secret is no use kept.
      if (!e || (e instanceof ApiError && e.status === 404)) sessionStorage.removeItem(KEY)
    },
  })

  const title = (
    <div className="mb-4 flex items-center gap-2">
      <KilnMark className="size-6" />
      <h1 className="font-semibold text-[17px]">
        {join.data ? `You're in ${join.data.org}` : 'Join an org on Kiln'}
      </h1>
    </div>
  )

  if (!token && !join.data) {
    return (
      <Centered>
        {title}
        <ErrorPanel
          title="This link has no invite in it"
          error="Open the whole link you were sent, including the part after #."
        />
      </Centered>
    )
  }
  if (join.data) {
    return (
      <Centered>
        {title}
        <p className="text-secondary">
          You're a {join.data.role} of {join.data.org}.
        </p>
        <div className="pt-2">
          <Link
            to="/$org"
            params={{ org: join.data.org }}
            className="inline-flex h-8 items-center rounded-md bg-fire px-3 font-medium text-[13px] text-on"
          >
            Open {join.data.org}
          </Link>
        </div>
      </Centered>
    )
  }
  if (session.isPending) return null
  if (session.isError || !session.data?.user) {
    return (
      <Centered>
        {title}
        <p className="text-secondary">
          You were invited to an org on this Kiln server. Sign in first; you'll come back here to
          join.
        </p>
        <div className="pt-2">
          <Link
            to="/login"
            search={{ next: '/invite' }}
            className="inline-flex h-8 items-center rounded-md bg-fire px-3 font-medium text-[13px] text-on"
          >
            Sign in
          </Link>
        </div>
      </Centered>
    )
  }
  return (
    <Centered>
      {title}
      <p className="text-secondary">
        You were invited to an org on this Kiln server. Join as{' '}
        <span className="font-medium text-primary">{session.data.user.name}</span>?
      </p>
      {join.error && <ErrorPanel error={join.error} title="Couldn't join" />}
      <div className="flex gap-2 pt-2">
        <Button
          variant="primary"
          disabled={join.isPending || token === null}
          onClick={() => token && join.mutate(token)}
        >
          {join.isPending ? 'Joining…' : 'Join'}
        </Button>
      </div>
    </Centered>
  )
}
