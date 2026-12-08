// A filtered, live run list that pages as it scrolls, with the list keys:
// a project's runs, or the org's (design/ui.md, section 5).
import { useInfiniteQuery, useMutation, useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { type ReactNode, useEffect, useRef } from 'react'
import { useProjectRoles } from '~/api/access'
import { rerun } from '~/api/actions'
import { currentSessionQuery, runListQuery } from '~/api/queries'
import { hasProjectRole } from '~/lib/access'
import { filtered, type RunFilters, shortRef } from '~/lib/runFilters'
import { useListKeys } from '~/lib/useListKeys'
import { Button } from './Button'
import { FilterBar } from './FilterBar'
import { Kbd } from './Kbd'
import { EmptyState, ErrorPanel } from './Panels'
import { RunList } from './RunList'

export function RunsBrowser({
  org,
  project,
  filters,
  onFilters,
  projects,
  onNew,
  empty,
}: {
  org: string
  /** A project's page: only its runs, and no project column. */
  project?: string
  filters: RunFilters
  onFilters: (f: RunFilters) => void
  /** On the org's list, the projects the project chip offers. */
  projects?: readonly string[]
  /** What `N` does: run the pipeline. */
  onNew?: () => void
  /** Shown instead of "No runs yet" while there are none and no filters. */
  empty?: ReactNode
}) {
  const navigate = useNavigate()
  const query = useInfiniteQuery(runListQuery(org, project ? { ...filters, project } : filters))
  const session = useQuery(currentSessionQuery)
  const runs = query.data?.pages.flatMap((p) => p.runs) ?? []
  // `r` reruns only where the caller has the run role.
  const roles = useProjectRoles(org)
  const mayRun = (p: string) => hasProjectRole(roles.get(p), 'run')
  const mayRunAny = project
    ? mayRun(project)
    : [...roles.values()].some((r) => hasProjectRole(r, 'run'))
  const input = useRef<HTMLInputElement>(null)
  const again = useMutation({
    mutationFn: (i: number) => {
      const r = runs[i]
      if (!r) throw new Error('no such run')
      return rerun(org, r.project, r.number)
    },
  })
  const [selected, select] = useListKeys(runs.length, {
    onOpen: (i, newTab) => {
      const r = runs[i]
      if (!r) return
      if (newTab) window.open(`/${org}/${r.project}/runs/${r.number}`, '_blank', 'noopener')
      else
        void navigate({
          to: '/$org/$project/runs/$number',
          params: { org, project: r.project, number: r.number },
        })
    },
    onRerun: (i) => {
      const r = runs[i]
      if (r?.status === 'ended' && r.result === 'failure' && mayRun(r.project)) again.mutate(i)
    },
    onFilter: () => input.current?.focus(),
    ...(onNew ? { onNew } : {}),
  })

  // The next page loads as the end of the list scrolls into view.
  const end = useRef<HTMLDivElement>(null)
  const { hasNextPage, isFetchingNextPage, fetchNextPage } = query
  useEffect(() => {
    const el = end.current
    if (!el || !hasNextPage) return
    const io = new IntersectionObserver((e) => {
      if (e[0]?.isIntersecting && !isFetchingNextPage) void fetchNextPage()
    })
    io.observe(el)
    return () => io.disconnect()
  }, [hasNextPage, isFetchingNextPage, fetchNextPage])

  const branches = [
    ...new Set(runs.filter((r) => r.ref.startsWith('refs/heads/')).map((r) => shortRef(r.ref))),
  ].sort()

  return (
    <div className="space-y-3">
      <FilterBar
        filters={filters}
        onChange={onFilters}
        branches={branches}
        {...(projects ? { projects } : {})}
        inputRef={input}
        canMine={Boolean(session.data?.user)}
      />
      {again.error != null && <ErrorPanel error={again.error} title="The rerun was refused" />}
      {query.error ? (
        <ErrorPanel error={query.error} />
      ) : query.isPending ? (
        <div className="h-40 animate-pulse rounded-xl border border-subtle bg-surface" />
      ) : runs.length === 0 ? (
        filtered(filters) ? (
          <EmptyState title="No runs match">
            <Button
              variant="ghost"
              onClick={() => onFilters(project ? {} : { project: filters.project })}
            >
              Clear the filters
            </Button>
          </EmptyState>
        ) : (
          (empty ?? (
            <EmptyState title="No runs yet">
              A run starts with a push to a connected forge, or with{' '}
              <code className="font-mono">hod run trigger</code>.
            </EmptyState>
          ))
        )
      ) : (
        <>
          <RunList
            org={org}
            runs={runs}
            showProject={!project}
            groupByDay
            selected={selected}
            onSelect={select}
          />
          <div ref={end} className="flex items-center justify-center py-2">
            {hasNextPage && (
              <Button
                variant="ghost"
                onClick={() => void fetchNextPage()}
                disabled={isFetchingNextPage}
              >
                {isFetchingNextPage ? 'Loading…' : 'Load more'}
              </Button>
            )}
            <span className="ml-auto hidden text-[12px] text-faint md:block">
              <Kbd>j</Kbd> <Kbd>k</Kbd> move · <Kbd>↵</Kbd> open ·{' '}
              {mayRunAny && (
                <>
                  <Kbd>r</Kbd> rerun ·{' '}
                </>
              )}
              <Kbd>/</Kbd> filter
            </span>
          </div>
        </>
      )}
    </div>
  )
}
