// A server admin may do anything in every org, but a personal token
// belongs to a membership, and nothing else gives a fresh server its first
// owner. So where a server admin with no role in an org gets stuck (`hod
// login`'s consent page, the org's members), they can join it as an owner:
// a real membership, in the members list and the audit log
// (design/auth.md, section 6).
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { ShieldCheck } from 'lucide-react'
import { api, call } from '~/api/client'
import { currentSessionQuery, membersQuery } from '~/api/queries'
import { isReauth } from '~/api/reauth'
import { Button } from './Button'
import { ErrorPanel } from './Panels'

/** For a server admin (`user`) who isn't a member of `org`. */
export function JoinAsOwner({
  org,
  user,
  onJoined,
}: {
  org: string
  user: string
  onJoined?: () => void
}) {
  const qc = useQueryClient()
  const join = useMutation({
    mutationFn: () =>
      call(
        api.PUT('/api/v1/orgs/{org}/members/{user}', {
          params: { path: { org, user } },
          body: { role: 'owner' },
        }),
      ),
    onSuccess: async () => {
      // Before the session refetches: the consent page needs the org picked
      // by the time the membership shows, or it says there's no org.
      onJoined?.()
      await Promise.all([
        qc.refetchQueries({ queryKey: currentSessionQuery.queryKey }),
        qc.invalidateQueries({ queryKey: membersQuery(org).queryKey }),
      ])
    },
  })
  return (
    <div className="space-y-3">
      <div className="flex gap-3 rounded-xl border border-subtle px-4 py-3">
        <ShieldCheck aria-hidden size={18} className="mt-0.5 shrink-0 text-faint" />
        <div className="min-w-0 space-y-2">
          <p>
            You're a server admin, but not a member of{' '}
            <span className="font-medium text-primary">{org}</span>.
          </p>
          <Button variant="primary" disabled={join.isPending} onClick={() => join.mutate()}>
            {join.isPending ? 'Joining…' : `Join ${org} as owner`}
          </Button>
        </div>
      </div>
      {join.error && !isReauth(join.error) && <ErrorPanel error={join.error} />}
    </div>
  )
}
