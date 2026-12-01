// The server's users, for server admins (design/auth.md, phase A4):
// disable or enable someone, or make them a server admin. A server admin
// named in the server's config is changed there, not here.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute, redirect } from '@tanstack/react-router'
import { api, call, isUnauthorized, type Schemas } from '~/api/client'
import { currentSessionQuery, usersQuery } from '~/api/queries'
import { isReauth } from '~/api/reauth'
import { PlainShell } from '~/components/AppShell'
import { Button } from '~/components/Button'
import { Section, Table, Td } from '~/components/Form'
import { ErrorPanel, NotAllowed } from '~/components/Panels'
import { identitiesText } from '~/lib/identities'
import { ago } from '~/lib/time'

export const Route = createFileRoute('/admin/users')({
  beforeLoad: async ({ context, location }) => {
    try {
      await context.queryClient.fetchQuery(currentSessionQuery)
    } catch (e) {
      if (isUnauthorized(e)) throw redirect({ to: '/login', search: { next: location.href } })
      throw e
    }
  },
  component: Users,
})

type User = Schemas['User']

function Users() {
  const session = useQuery(currentSessionQuery).data
  const admin = session?.server_admin ?? false
  const qc = useQueryClient()
  const q = useQuery({ ...usersQuery, enabled: admin })
  const change = useMutation({
    mutationFn: ({ id, body }: { id: string; body: Schemas['UpdateUser'] }) =>
      call(api.PATCH('/api/v1/users/{user}', { params: { path: { user: id } }, body })),
    onSettled: () => qc.invalidateQueries({ queryKey: usersQuery.queryKey }),
  })
  const me = session?.user?.id
  const why = (u: User, what: 'disable' | 'admin') =>
    u.id === me
      ? what === 'disable'
        ? "You can't disable yourself"
        : 'Ask another server admin'
      : u.config_admin
        ? "The server's config makes them an admin: change [auth] server_admins"
        : undefined
  return (
    <PlainShell title="Users">
      {!admin ? (
        <NotAllowed need="Needs a server admin." />
      ) : (
        <Section
          title="Users"
          description="Everyone with an account on this server. A disabled user is signed out everywhere: their sessions and tokens stop working."
        >
          {change.error && !isReauth(change.error) && (
            <ErrorPanel error={change.error} title="Not changed" />
          )}
          {q.error ? (
            <ErrorPanel error={q.error} />
          ) : q.data ? (
            <Table head={['Name', 'Signs in with', 'Admin', 'Last sign-in', '']}>
              {q.data.users.map((u) => (
                <tr key={u.id} data-testid={`user-${u.name}`}>
                  <Td>
                    <div
                      className={u.disabled ? 'font-medium text-faint line-through' : 'font-medium'}
                    >
                      {u.name}
                    </div>
                    {u.email && <div className="text-[12px] text-faint">{u.email}</div>}
                  </Td>
                  <Td className="text-secondary">{identitiesText(u.identities ?? []) || '—'}</Td>
                  <Td className="text-secondary">
                    {u.config_admin ? 'by config' : u.server_admin ? 'yes' : '—'}
                  </Td>
                  <Td className="text-secondary">
                    {u.last_sign_in_at ? ago(u.last_sign_in_at) : 'never'}
                  </Td>
                  <Td className="text-right">
                    <div className="flex justify-end gap-1">
                      {!u.config_admin && (
                        <Button
                          variant="ghost"
                          disabledReason={u.server_admin ? why(u, 'admin') : undefined}
                          onClick={() =>
                            change.mutate({ id: u.id, body: { server_admin: !u.server_admin } })
                          }
                        >
                          {u.server_admin ? 'Remove admin' : 'Make admin'}
                        </Button>
                      )}
                      <Button
                        variant="ghost"
                        disabledReason={u.disabled ? undefined : why(u, 'disable')}
                        onClick={() => change.mutate({ id: u.id, body: { disabled: !u.disabled } })}
                      >
                        {u.disabled ? 'Enable' : 'Disable'}
                      </Button>
                    </div>
                  </Td>
                </tr>
              ))}
            </Table>
          ) : null}
        </Section>
      )}
    </PlainShell>
  )
}
