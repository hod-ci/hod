// An org's home, its Overview tab (design/ui.md, section 5): the org's
// header, a card per project with its default branch's history, and the
// latest runs, all live. `?add` opens "Add repository"
// (design/connect-repository.md, section 5); GitHub sends people back to
// `?add=github`, with `installation_id` and `setup_action`, which are
// dropped.
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, Link, useNavigate } from '@tanstack/react-router'
import { Plus } from 'lucide-react'
import { useOrgRole } from '~/api/access'
import type { Schemas } from '~/api/client'
import { currentSessionQuery, projectsQuery, recentRunsQuery, runnersQuery } from '~/api/queries'
import { AddRepository } from '~/components/AddRepository'
import { Button } from '~/components/Button'
import { HistoryBars } from '~/components/HistoryBars'
import { NotConnectedBadge } from '~/components/NotConnected'
import { OrgHeader } from '~/components/OrgHeader'
import { EmptyState, ErrorPanel } from '~/components/Panels'
import { RunList } from '~/components/RunList'
import { type Look, StatusBadge } from '~/components/StatusBadge'
import { hasOrgRole, sessionOrgRole } from '~/lib/access'
import { notConnected } from '~/lib/connection'
import { projectState } from '~/lib/history'
import { shortRef } from '~/lib/runFilters'
import { ago } from '~/lib/time'

export const Route = createFileRoute('/$org/')({
  validateSearch: (s: Record<string, unknown>): { add?: string } =>
    'add' in s ? { add: typeof s.add === 'string' ? s.add : '' } : {},
  loader: ({ context, params }) =>
    Promise.all([
      context.queryClient.ensureQueryData(projectsQuery(params.org)),
      context.queryClient.ensureQueryData(recentRunsQuery(params.org)),
      // The header's runner chip, for members only: others would get a 403
      // on every visit.
      hasOrgRole(
        sessionOrgRole(context.queryClient.getQueryData(currentSessionQuery.queryKey), params.org),
        'viewer',
      )
        ? context.queryClient.ensureQueryData(runnersQuery(params.org)).catch(() => undefined)
        : undefined,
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
  const { add } = Route.useSearch()
  const navigate = useNavigate()
  const owner = hasOrgRole(useOrgRole(org), 'owner')
  const projects = useQuery(projectsQuery(org))
  const runs = useQuery(recentRunsQuery(org))
  if (projects.error) return <ErrorPanel error={projects.error} />

  const list = projects.data?.projects ?? []
  const recent = runs.data?.runs ?? []
  const latest = new Map<string, Schemas['Run']>()
  for (const r of recent) if (!latest.has(r.project)) latest.set(r.project, r)

  return (
    <div className="space-y-8">
      <OrgHeader org={org} />

      <section aria-labelledby="projects">
        <div className="mb-3 flex items-baseline gap-2">
          <h2 id="projects" className="font-medium text-[15px]">
            Projects
          </h2>
          <span className="text-[12px] text-faint">Default branch, last 24 runs</span>
        </div>
        {list.length === 0 ? (
          <EmptyState title="No projects yet">
            {owner ? (
              <>
                <p>Add a repository, or push to one on a connected forge.</p>
                <Button
                  variant="primary"
                  className="mt-3"
                  icon={<Plus size={14} aria-hidden />}
                  onClick={() =>
                    void navigate({ to: '/$org', params: { org }, search: { add: '' } })
                  }
                >
                  Add repository
                </Button>
              </>
            ) : (
              <>
                A project appears with its first run: push to a connected forge, or{' '}
                <code className="font-mono">hod run trigger</code>.
              </>
            )}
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
      <AddRepository
        org={org}
        open={add !== undefined}
        fromGitHub={add === 'github'}
        onClose={() => void navigate({ to: '/$org', params: { org }, search: {}, replace: true })}
      />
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
        <div className="flex shrink-0 flex-wrap justify-end gap-1">
          {notConnected(project) && <NotConnectedBadge project={project} />}
          {look && <StatusBadge look={look} />}
        </div>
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
