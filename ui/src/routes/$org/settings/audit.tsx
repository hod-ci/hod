// The org's audit log (design/auth.md, phase A4): who changed what, newest
// first, one sentence each, filtered on the server by who, what kind of
// change, what it touched and when. Filters live in the URL.
import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { useState } from 'react'
import { api, call } from '~/api/client'
import { membersQuery } from '~/api/queries'
import { Button } from '~/components/Button'
import { Section, Select, TextInput } from '~/components/Form'
import { EmptyState, ErrorPanel } from '~/components/Panels'
import { type AuditFilters, auditQuery, parseAuditFilters } from '~/lib/auditFilters'
import { ACTION_GROUPS, auditActor, auditText } from '~/lib/auditText'
import { ago } from '~/lib/time'

export const Route = createFileRoute('/$org/settings/audit')({
  validateSearch: (s: Record<string, unknown>): AuditFilters => parseAuditFilters(s),
  component: Audit,
})

function Audit() {
  const { org } = Route.useParams()
  const filters = Route.useSearch()
  const navigate = useNavigate({ from: Route.fullPath })
  const set = (f: Partial<AuditFilters>) =>
    void navigate({ search: (old) => ({ ...old, ...f }), replace: true })
  const members = useQuery(membersQuery(org)).data?.members ?? []
  const names = new Map(members.map((m) => [m.user, m.name]))
  const [target, setTarget] = useState(filters.target ?? '')
  const q = useInfiniteQuery({
    queryKey: ['orgs', org, 'audit', filters],
    queryFn: ({ pageParam }) =>
      call(
        api.GET('/api/v1/orgs/{org}/audit', {
          params: {
            path: { org },
            query: {
              ...auditQuery(filters),
              limit: 50,
              ...(pageParam ? { cursor: pageParam } : {}),
            },
          },
        }),
      ),
    initialPageParam: '',
    getNextPageParam: (last) => last.next_cursor ?? undefined,
  })
  const events = q.data?.pages.flatMap((p) => p.events) ?? []

  return (
    <Section
      title="Audit log"
      description="Changes to the org, its projects and its runs, newest first."
    >
      <search className="flex flex-wrap items-center gap-2">
        <Select
          aria-label="Who"
          value={filters.actor ?? ''}
          onChange={(e) => set({ actor: e.target.value || undefined })}
        >
          <option value="">Anyone</option>
          <option value="admin">The admin token</option>
          <option value="server">Hod</option>
          {members.map((m) => (
            <option key={m.user} value={m.user}>
              {m.name}
            </option>
          ))}
        </Select>
        <Select
          aria-label="What"
          value={filters.group ?? ''}
          onChange={(e) => set({ group: e.target.value || undefined })}
        >
          <option value="">Any change</option>
          {ACTION_GROUPS.map((g) => (
            <option key={g.label} value={g.label}>
              {g.label}
            </option>
          ))}
        </Select>
        <form
          onSubmit={(e) => {
            e.preventDefault()
            set({ target: target.trim() || undefined })
          }}
        >
          <TextInput
            aria-label="Target starts with"
            placeholder="Target, such as app/"
            value={target}
            onChange={(e) => setTarget(e.target.value)}
            onBlur={() => set({ target: target.trim() || undefined })}
            className="w-44"
          />
        </form>
        <TextInput
          type="date"
          aria-label="From"
          value={filters.from ?? ''}
          onChange={(e) => set({ from: e.target.value || undefined })}
        />
        <span className="text-faint">to</span>
        <TextInput
          type="date"
          aria-label="To"
          value={filters.to ?? ''}
          onChange={(e) => set({ to: e.target.value || undefined })}
        />
      </search>
      {q.error ? (
        <ErrorPanel error={q.error} />
      ) : q.isPending ? null : events.length === 0 ? (
        <EmptyState title="Nothing recorded matches" />
      ) : (
        <ul className="divide-y divide-subtle rounded-lg border border-subtle">
          {events.map((e) => (
            <li key={e.id} className="px-3 py-2 text-[13px]" data-testid="audit-event">
              <div className="flex gap-3">
                <p className="min-w-0 flex-1">
                  <span className="font-medium">{auditActor(e)}</span> {auditText(e, names)}
                </p>
                {e.ip && (
                  <span
                    title="The client's IP address"
                    className="font-mono text-[12px] text-faint"
                  >
                    {e.ip}
                  </span>
                )}
                <time
                  dateTime={e.at}
                  title={new Date(e.at).toLocaleString()}
                  className="text-faint"
                >
                  {ago(e.at)}
                </time>
              </div>
              {Object.keys(e.details ?? {}).length > 0 && (
                <details className="mt-1">
                  <summary className="cursor-pointer text-[12px] text-faint">
                    {e.action} · {e.target}
                  </summary>
                  <pre className="mt-1 overflow-auto font-mono text-[12px] text-secondary">
                    {JSON.stringify(e.details, null, 2)}
                  </pre>
                </details>
              )}
            </li>
          ))}
        </ul>
      )}
      {q.hasNextPage && (
        <Button
          variant="ghost"
          onClick={() => void q.fetchNextPage()}
          disabled={q.isFetchingNextPage}
        >
          {q.isFetchingNextPage ? 'Loading…' : 'Load more'}
        </Button>
      )}
    </Section>
  )
}
