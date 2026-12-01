// A list of personal tokens with Revoke: yours on /account, everyone's in
// an org's settings (design/auth.md, section 6 and phase A4).
import { useMutation } from '@tanstack/react-query'
import { api, call, type Schemas } from '~/api/client'
import { isReauth } from '~/api/reauth'
import { ago } from '~/lib/time'
import { Button } from './Button'
import { RoleBadge, Table, Td } from './Form'
import { EmptyState, ErrorPanel } from './Panels'

type Token = Schemas['PersonalToken']

/** A week before it ends, a token is about to expire. */
const SOON = 7 * 24 * 3600_000

export function TokenTable({
  tokens,
  showOwner,
  showOrg,
  onRevoked,
}: {
  tokens: Token[]
  showOwner?: boolean
  showOrg?: boolean
  onRevoked: () => void
}) {
  const revoke = useMutation({
    mutationFn: (t: Token) =>
      call(
        api.DELETE('/api/v1/orgs/{org}/tokens/{id}', {
          params: { path: { org: t.org, id: t.id } },
        }),
      ),
    onSettled: onRevoked,
  })
  if (tokens.length === 0) return <EmptyState title="No personal tokens" />
  const now = Date.now()
  const head = [
    'Name',
    ...(showOwner ? ['Whose'] : []),
    ...(showOrg ? ['Org'] : []),
    'Can',
    'Made',
    'Expires',
    'Last used',
    '',
  ]
  return (
    <>
      {revoke.error && !isReauth(revoke.error) && (
        <ErrorPanel error={revoke.error} title="Not revoked" />
      )}
      <Table head={head}>
        {tokens.map((t) => {
          const left = new Date(t.expires_at).getTime() - now
          return (
            <tr key={t.id} data-testid={`token-${t.name}`}>
              <Td className="font-medium">{t.name}</Td>
              {showOwner && <Td>{t.user_name}</Td>}
              {showOrg && <Td>{t.org}</Td>}
              <Td>
                <RoleBadge role={t.role} />
              </Td>
              <Td className="text-secondary">{ago(t.created_at)}</Td>
              <Td
                className={
                  left <= 0 ? 'text-faint' : left < SOON ? 'text-accent' : 'text-secondary'
                }
              >
                {left <= 0 ? 'expired' : new Date(t.expires_at).toLocaleDateString()}
                {left > 0 && left < SOON && ' · soon'}
              </Td>
              <Td className="text-secondary">{t.last_used_at ? ago(t.last_used_at) : 'never'}</Td>
              <Td className="text-right">
                <Button
                  variant="ghost"
                  disabled={revoke.isPending}
                  onClick={() => revoke.mutate(t)}
                >
                  Revoke
                </Button>
              </Td>
            </tr>
          )
        })}
      </Table>
    </>
  )
}
