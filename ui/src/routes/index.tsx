// "/": the server's org, or the first org the user has a role in. Signed
// out, the server's org too, for its public projects; an org with none
// answers 401, and the visitor goes to /login instead. A user
// nobody gave a role yet sees that here (design/auth.md, section 5).
import { useQueryClient } from '@tanstack/react-query'
import { createFileRoute, redirect, useNavigate } from '@tanstack/react-router'
import { api, isUnauthorized } from '~/api/client'
import { currentSessionQuery, projectsQuery, serverQuery, signedOutOk } from '~/api/queries'
import { Button } from '~/components/Button'
import { Mark } from '~/components/Mark'
import { Centered } from './__root'

export const Route = createFileRoute('/')({
  beforeLoad: async ({ context }) => {
    const [server, session] = await Promise.all([
      context.queryClient.ensureQueryData(serverQuery),
      context.queryClient.fetchQuery(currentSessionQuery).catch((e: unknown) => {
        if (isUnauthorized(e)) return undefined
        throw e
      }),
    ])
    let org = server.org
    if (!session) {
      // An org with no public projects answers 401: sign in from here, so
      // `/` then picks the user's own org, rather than coming back to this
      // one. `signedOutOk`: this redirect, not main.tsx's, which would make
      // the page the visitor came from `next`.
      await context.queryClient
        .ensureQueryData({ ...projectsQuery(org), meta: signedOutOk })
        .catch((e: unknown) => {
          if (isUnauthorized(e)) throw redirect({ to: '/login' })
          throw e
        })
      throw redirect({ to: '/$org', params: { org } })
    }
    if (!session.server_admin && !session.orgs.some((m) => m.org === org)) {
      const first = session.orgs[0]
      if (!first) return { name: session.user?.name }
      org = first.org
    }
    throw redirect({ to: '/$org', params: { org } })
  },
  component: NoOrg,
})

/** Signed in, with no role anywhere yet. */
function NoOrg() {
  const { name } = Route.useRouteContext()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const signOut = async () => {
    await api.DELETE('/api/v1/sessions/current')
    qc.clear()
    await navigate({ to: '/login' })
  }
  return (
    <Centered>
      <div className="mb-4 flex items-center gap-2">
        <Mark className="size-6" />
        <h1 className="font-semibold text-[17px]">
          {name ? `Welcome, ${name}` : 'Welcome to Hod'}
        </h1>
      </div>
      <p className="text-secondary">
        You're not a member of any org yet. Ask an org owner to give you a role, then reload this
        page.
      </p>
      <div className="pt-2">
        <Button onClick={() => void signOut()}>Sign out</Button>
      </div>
    </Centered>
  )
}
