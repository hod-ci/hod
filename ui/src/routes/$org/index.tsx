// An org's home (design/ui.md, section 5): its counts and runners, a card
// per project with its default branch's history, and the latest runs, all
// live.
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, Link } from '@tanstack/react-router'
import type { Schemas } from '~/api/client'
import { projectsQuery, recentRunsQuery, runnersQuery } from '~/api/queries'
import { HistoryBars } from '~/components/HistoryBars'
import { EmptyState, ErrorPanel } from '~/components/Panels'
import { RunList } from '~/components/RunList'
import { type Look, StatusBadge } from '~/components/StatusBadge'
import { projectState } from '~/lib/history'
import { shortRef } from '~/lib/runFilters'
import { ago } from '~/lib/time'

export const Route = createFileRoute('/$org/')({
  loader: ({ context, params }) =>
    Promise.all([
      context.queryClient.ensureQueryData(projectsQuery(params.org)),
      context.queryClient.ensureQueryData(recentRunsQuery(params.org)),
    ]),
  component: OrgHome,
})

const stateLooks: Record<ReturnType<typeof projectState>, Look | null> = {
  failing: { label: 'Failing', tone: 'failed', mark: 'failed' },
  running: { label: 'Running', tone: 'running', mark: 'running', spin: true },
  waiting: { label: 'Waiting', tone: 'waiting', mark: 'waiting' },
  passing: { label: 'Passing', tone: 'passed', mark: 'passed' },
  cancelled: { label: 'Cancelled', tone: 'skipped', mark: 'cancelled' },
  none: null,
}

function OrgHome() {
  const { org } = Route.useParams()
  const projects = useQuery(projectsQuery(org))
  const runs = useQuery(recentRunsQuery(org))
  const runners = useQuery(runnersQuery(org))
  if (projects.error) return <ErrorPanel error={projects.error} />

  const list = projects.data?.projects ?? []
  const recent = runs.data?.runs ?? []
  const latest = new Map<string, Schemas['Run']>()
  for (const r of recent) if (!latest.has(r.project)) latest.set(r.project, r)
  const running = recent.filter((r) => r.status === 'running').length
  const waiting = recent.filter((r) => r.status === 'queued' || r.status === 'waiting').length
  const failing = list.filter((p) => projectState(p.history) === 'failing').length
  const online = runners.data?.runners.filter((r) => r.status === 'online') ?? []
  const busy = online.filter((r) => (r.busy ?? 0) > 0).length

  return (
    <div className="space-y-8">
      <header className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <h1 className="font-semibold text-[22px] tracking-tight">{org}</h1>
        <p className="text-[13px] text-secondary">
          {list.length} project{list.length === 1 ? '' : 's'}
          {(running > 0 || waiting > 0) && ` · ${running} running, ${waiting} waiting`}
          {failing > 0 && (
            <span className="text-failed">
              {' · '}
              {failing} failing on {failing === 1 ? 'its' : 'their'} default branch
            </span>
          )}
        </p>
        {runners.data && (
          <span className="ml-auto inline-flex h-7 items-center gap-2 rounded-full border border-subtle px-3 text-[12px] text-secondary">
            <span
              aria-hidden
              className={
                online.length ? 'size-1.5 rounded-full bg-passed' : 'size-1.5 rounded-full bg-faint'
              }
            />
            {online.length} runner{online.length === 1 ? '' : 's'} online
            {busy > 0 && <span className="text-faint">· {busy} busy</span>}
          </span>
        )}
      </header>

      <section aria-labelledby="projects">
        <div className="mb-3 flex items-baseline gap-2">
          <h2 id="projects" className="font-medium text-[15px]">
            Projects
          </h2>
          <span className="text-[12px] text-faint">Default branch, last 24 runs</span>
        </div>
        {list.length === 0 ? (
          <EmptyState title="No projects yet">
            A project appears with its first run: push to a connected forge, or{' '}
            <code className="font-mono">kiln run trigger</code>.
          </EmptyState>
        ) : (
          <ul className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
            {list.map((p) => (
              <ProjectCard key={p.name} org={org} project={p} latest={latest.get(p.name)} />
            ))}
          </ul>
        )}
      </section>

      {recent.length > 0 && (
        <section aria-labelledby="recent">
          <div className="mb-3 flex items-baseline justify-between">
            <h2 id="recent" className="font-medium text-[15px]">
              Latest runs
            </h2>
            <Link
              to="/$org/runs"
              params={{ org }}
              className="text-[13px] text-secondary hover:text-primary"
            >
              All runs →
            </Link>
          </div>
          <RunList org={org} runs={recent.slice(0, 8)} showProject />
        </section>
      )}
    </div>
  )
}

function ProjectCard({
  org,
  project,
  latest,
}: {
  org: string
  project: Schemas['Project']
  latest: Schemas['Run'] | undefined
}) {
  const look = stateLooks[projectState(project.history)]
  const history = project.history ?? []
  return (
    <li className="relative rounded-xl border border-subtle bg-surface p-4 transition-colors hover:border-strong">
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <Link
            to="/$org/$project"
            params={{ org, project: project.name }}
            className="block truncate font-medium text-[15px] after:absolute after:inset-0 after:content-['']"
          >
            {project.name}
          </Link>
          <p className="truncate text-[12px] text-faint">
            {project.repo_url.replace(/^\w+:\/\//, '')}
          </p>
        </div>
        {look && <StatusBadge look={look} className="shrink-0" />}
      </div>
      {history.length > 0 ? (
        <div className="relative z-10 mt-3">
          <HistoryBars
            runs={history}
            org={org}
            project={project.name}
            height={40}
            className="w-full"
          />
        </div>
      ) : (
        <div className="mt-3 h-10" />
      )}
      <p className="mt-2 flex min-w-0 items-center gap-2 whitespace-nowrap text-[12px] text-faint">
        <span className="font-mono">
          ⎇ {latest ? shortRef(latest.ref) : project.default_branch}
        </span>
        {latest ? (
          <>
            <span className="font-mono">#{latest.number}</span>
            <span className="min-w-0 truncate text-secondary">{latest.title}</span>
            <span className="ml-auto shrink-0">
              {latest.status === 'running'
                ? 'running'
                : ago(latest.finished_at ?? latest.created_at)}
            </span>
          </>
        ) : (
          <span>No runs yet</span>
        )}
      </p>
    </li>
  )
}
