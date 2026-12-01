// Everyone's personal tokens in the org, for its owners to see and revoke.
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { orgTokensQuery } from '~/api/queries'
import { Section } from '~/components/Form'
import { ErrorPanel } from '~/components/Panels'
import { TokenTable } from '~/components/Tokens'

export const Route = createFileRoute('/$org/settings/tokens')({
  component: OrgTokens,
})

function OrgTokens() {
  const { org } = Route.useParams()
  const qc = useQueryClient()
  const q = useQuery(orgTokensQuery(org))
  return (
    <Section
      title="Personal tokens"
      description="Every member's tokens in this org. A token does at most what its owner may, capped at its role; leaving the org deletes it."
    >
      {q.error ? (
        <ErrorPanel error={q.error} />
      ) : q.data ? (
        <TokenTable
          tokens={q.data.tokens}
          showOwner
          onRevoked={() => void qc.invalidateQueries({ queryKey: orgTokensQuery(org).queryKey })}
        />
      ) : null}
    </Section>
  )
}
