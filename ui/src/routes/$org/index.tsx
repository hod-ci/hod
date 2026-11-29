// An org's home: its projects, each with its latest run, and the latest
// runs across them, all live.
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, Link } from '@tanstack/react-router'
import type { Schemas } from '~/api/client'
import { projectsQuery, recentRunsQuery } from '~/api/queries'
import { EmptyState, ErrorPanel } from '~/components/Panels'
import { RunList } from '~/components/RunList'
import { runLook, StatusBadge } from '~/components/StatusBadge'
import { ago } from '~/lib/time'

export const Route = createFileRoute('/$org/')({
  loader: ({ context, params }) =>
    Promise.all([
      context.queryClient.ensureQueryData(projectsQuery(params.org)),
      context.queryClient.ensureQueryData(recentRunsQuery(params.org)),
    ]),
  component: OrgHome,
})

function OrgHome() {
  const { org } = Route.useParams()
  const projects = useQuery(projectsQuery(org))
  const runs = useQuery(recentRunsQuery(org))
  if (projects.error) return <ErrorPanel error={projects.error} />

  const latest = new Map<string, Schemas['Run']>()
  for (const r of runs.data?.runs ?? []) if (!latest.has(r.project)) latest.set(r.project, r)
  const list = projects.data?.projects ?? []

  return (
    <div className="space-y-8">
      <section aria-labelledby="projects">
        <h1 id="projects" className="mb-3 font-semibold text-[15px]">
          Projects
        </h1>
        {list.length === 0 ? (
          <EmptyState title="No projects yet">
            A project appears with its first run: push to a connected forge, or{' '}
            <code className="font-mono">kiln runs trigger</code>.
          </EmptyState>
        ) : (
          <ul className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
            {list.map((p) => {
              const run = latest.get(p.name)
              return (
                <li key={p.name}>
                  <Link
                    to="/$org/$project"
                    params={{ org, project: p.name }}
                    className="block rounded-xl border border-subtle bg-surface p-4 transition-colors hover:border-strong hover:bg-raised"
                  >
                    <div className="flex items-start justify-between gap-2">
                      <span className="truncate font-medium">{p.name}</span>
                      {run && <StatusBadge look={runLook(run.status, run.result)} />}
                    </div>
                    <p className="mt-1 truncate font-mono text-[12px] text-faint">{p.repo_url}</p>
                    <p className="mt-3 text-[12px] text-secondary">
                      {run ? (
                        <>
                          <span className="font-mono">#{run.number}</span> ·{' '}
                          {ago(run.finished_at ?? run.started_at ?? run.created_at)}
                        </>
                      ) : (
                        'No runs yet'
                      )}
                    </p>
                  </Link>
                </li>
              )
            })}
          </ul>
        )}
      </section>
      {(runs.data?.runs.length ?? 0) > 0 && (
        <section aria-labelledby="recent">
          <h2 id="recent" className="mb-3 font-semibold text-[15px]">
            Latest runs
          </h2>
          <RunList org={org} runs={(runs.data?.runs ?? []).slice(0, 15)} />
        </section>
      )}
    </div>
  )
}
