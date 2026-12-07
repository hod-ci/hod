// An org's members and invite links (design/auth.md, phase A4). Owners
// change roles and remove people here; new people join through an invite
// link, since Hod keeps no directory of the server's users. A server admin
// who isn't a member can join as an owner, which a fresh server needs for
// its first owner.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { UserMinus } from 'lucide-react'
import { useState } from 'react'
import { api, call, type Schemas } from '~/api/client'
import { currentSessionQuery, invitesQuery, membersQuery } from '~/api/queries'
import { isReauth } from '~/api/reauth'
import { Button } from '~/components/Button'
import { Dialog } from '~/components/Dialog'
import {
  CopyField,
  Field,
  RoleBadge,
  Section,
  Select,
  Table,
  Td,
  TextInput,
} from '~/components/Form'
import { JoinAsOwner } from '~/components/JoinAsOwner'
import { EmptyState, ErrorPanel } from '~/components/Panels'
import type { OrgRole } from '~/lib/access'
import { identitiesText } from '~/lib/identities'
import { ago } from '~/lib/time'

export const Route = createFileRoute('/$org/settings/members')({
  component: Members,
})

type Member = Schemas['OrgMember']

function Members() {
  const { org } = Route.useParams()
  const qc = useQueryClient()
  const q = useQuery(membersQuery(org))
  const session = useQuery(currentSessionQuery).data
  const me = session?.server_admin ? session.user?.id : undefined
  const [removing, setRemoving] = useState<Member>()
  const refresh = () => qc.invalidateQueries({ queryKey: membersQuery(org).queryKey })
  const setRole = useMutation({
    mutationFn: ({ user, role }: { user: string; role: OrgRole }) =>
      call(
        api.PUT('/api/v1/orgs/{org}/members/{user}', {
          params: { path: { org, user } },
          body: { role },
        }),
      ),
    onSettled: refresh,
  })
  const remove = useMutation({
    mutationFn: (user: string) =>
      call(api.DELETE('/api/v1/orgs/{org}/members/{user}', { params: { path: { org, user } } })),
    onSuccess: () => setRemoving(undefined),
    onSettled: refresh,
  })
  const owners = q.data?.members.filter((m) => m.role === 'owner').length ?? 0
  const error = setRole.error ?? remove.error

  return (
    <>
      {me && q.data && !q.data.members.some((m) => m.user === me) && (
        <JoinAsOwner org={org} user={me} />
      )}
      <Section
        title="Members"
        description="Roles in the org: viewers read every project, members get the default project role, owners manage the org."
      >
        {error && !isReauth(error) && <ErrorPanel error={error} title="Not changed" />}
        {q.error ? (
          <ErrorPanel error={q.error} />
        ) : !q.data ? null : (
          <Table head={['Name', 'Signs in with', 'Role', 'Last sign-in', '']}>
            {q.data.members.map((m) => {
              const lastOwner = m.role === 'owner' && owners === 1
              return (
                <tr key={m.user} data-testid={`member-${m.name}`}>
                  <Td>
                    <div className="font-medium">{m.name}</div>
                    {m.email && <div className="text-[12px] text-faint">{m.email}</div>}
                  </Td>
                  <Td className="text-secondary">{identitiesText(m.identities ?? []) || '—'}</Td>
                  <Td>
                    <div className="flex items-center gap-2">
                      <Select
                        aria-label={`${m.name}'s role`}
                        value={m.role}
                        disabled={lastOwner || setRole.isPending}
                        title={
                          lastOwner ? 'The last owner: make someone else an owner first' : undefined
                        }
                        onChange={(e) =>
                          setRole.mutate({ user: m.user, role: e.target.value as OrgRole })
                        }
                      >
                        <option value="viewer">viewer</option>
                        <option value="member">member</option>
                        <option value="owner">owner</option>
                      </Select>
                      {m.source === 'rule' ? (
                        <span className="text-[12px] text-faint">from the rule</span>
                      ) : (
                        m.rule_role && (
                          <span className="text-[12px] text-faint">rule gives {m.rule_role}</span>
                        )
                      )}
                    </div>
                  </Td>
                  <Td className="text-secondary">
                    {m.last_sign_in_at ? ago(m.last_sign_in_at) : 'never'}
                  </Td>
                  <Td className="text-right">
                    <Button
                      variant="ghost"
                      icon={<UserMinus size={14} aria-hidden />}
                      aria-label={`Remove ${m.name}`}
                      disabledReason={
                        lastOwner ? 'The last owner: make someone else an owner first' : undefined
                      }
                      onClick={() => setRemoving(m)}
                    />
                  </Td>
                </tr>
              )
            })}
          </Table>
        )}
      </Section>
      <Invites org={org} />
      <Dialog
        open={removing !== undefined}
        onOpenChange={(open) => !open && setRemoving(undefined)}
        title={`Remove ${removing?.name ?? ''} from ${org}?`}
      >
        <p className="text-secondary">
          They lose their roles in {org} and on its projects, and their personal tokens here stop
          working.
          {removing?.source === 'rule' &&
            " The role rule gave them their role, so they'll be back at their next sign-in unless the rule changes."}
        </p>
        <div className="flex justify-end gap-2 pt-4">
          <Button onClick={() => setRemoving(undefined)}>Cancel</Button>
          <Button
            variant="primary"
            disabled={remove.isPending}
            onClick={() => removing && remove.mutate(removing.user)}
          >
            Remove
          </Button>
        </div>
      </Dialog>
    </>
  )
}

const stateText: Record<Schemas['InviteState'], string> = {
  live: 'works',
  used_up: 'used up',
  expired: 'expired',
  revoked: 'revoked',
}

function Invites({ org }: { org: string }) {
  const qc = useQueryClient()
  const q = useQuery(invitesQuery(org))
  const [role, setRole] = useState<OrgRole>('member')
  const [uses, setUses] = useState('1')
  const [days, setDays] = useState('7')
  const refresh = () => qc.invalidateQueries({ queryKey: invitesQuery(org).queryKey })
  const create = useMutation({
    mutationFn: () =>
      call(
        api.POST('/api/v1/orgs/{org}/invites', {
          params: { path: { org } },
          body: { role, max_uses: Number(uses), days: Number(days) },
        }),
      ),
    onSettled: refresh,
  })
  const revoke = useMutation({
    mutationFn: (id: string) =>
      call(api.DELETE('/api/v1/orgs/{org}/invites/{id}', { params: { path: { org, id } } })),
    onSettled: refresh,
  })
  const error = create.error ?? revoke.error
  return (
    <Section
      title="Invite links"
      description="Send a link to the people to add: whoever opens it and signs in joins with its role. It works as many times as you allow, until it expires."
    >
      <form
        className="flex flex-wrap items-end gap-3"
        onSubmit={(e) => {
          e.preventDefault()
          create.mutate()
        }}
      >
        <Field label="Role">
          {(id) => (
            <Select id={id} value={role} onChange={(e) => setRole(e.target.value as OrgRole)}>
              <option value="viewer">viewer</option>
              <option value="member">member</option>
              <option value="owner">owner</option>
            </Select>
          )}
        </Field>
        <Field label="People">
          {(id) => (
            <TextInput
              id={id}
              type="number"
              min={1}
              max={1000}
              value={uses}
              onChange={(e) => setUses(e.target.value)}
              className="w-20"
            />
          )}
        </Field>
        <Field label="Days">
          {(id) => (
            <TextInput
              id={id}
              type="number"
              min={1}
              max={30}
              value={days}
              onChange={(e) => setDays(e.target.value)}
              className="w-20"
            />
          )}
        </Field>
        <Button type="submit" variant="primary" disabled={create.isPending}>
          Make an invite link
        </Button>
      </form>
      {error && !isReauth(error) && <ErrorPanel error={error} title="Not done" />}
      {create.data && (
        <CopyField
          value={create.data.url}
          note="Copy it now: it isn't shown again. Anyone with the link can join while it works."
        />
      )}
      {q.data && q.data.invites.length === 0 && <EmptyState title="No invite links yet" />}
      {q.data && q.data.invites.length > 0 && (
        <Table head={['Role', 'Joined', 'State', 'Expires', 'Made by', '']}>
          {q.data.invites.map((i) => (
            <tr key={i.id}>
              <Td>
                <RoleBadge role={i.role} />
              </Td>
              <Td className="font-mono">
                {i.uses}/{i.max_uses}
              </Td>
              <Td className={i.state === 'live' ? 'text-passed' : 'text-faint'}>
                {stateText[i.state]}
              </Td>
              <Td className="text-secondary">{new Date(i.expires_at).toLocaleDateString()}</Td>
              <Td className="text-secondary">
                {i.created_by === 'admin' ? 'admin token' : (i.created_by_name ?? '—')}
              </Td>
              <Td className="text-right">
                {i.state === 'live' && (
                  <Button variant="ghost" onClick={() => revoke.mutate(i.id)}>
                    Revoke
                  </Button>
                )}
              </Td>
            </tr>
          ))}
        </Table>
      )}
    </Section>
  )
}
