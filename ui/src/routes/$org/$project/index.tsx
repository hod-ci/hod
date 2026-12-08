// A project's page (design/ui.md, section 5): a compact header with its
// actions, its runs with filters, and its default branch's history beside
// them. Filters live in the URL.
import { useMutation, useQuery } from '@tanstack/react-query'
import { createFileRoute, redirect, useNavigate } from '@tanstack/react-router'
import { ExternalLink, RotateCcw } from 'lucide-react'
import { useSession } from '~/api/access'
import { rerun, runPipeline } from '~/api/actions'
import { currentSessionQuery, projectsQuery, runListQuery } from '~/api/queries'
import { Button } from '~/components/Button'
import { FirstRun } from '~/components/FirstRun'
import { HistoryCard } from '~/components/HistoryCard'
import { Kbd } from '~/components/Kbd'
import { NotConnectedNotice } from '~/components/NotConnected'
import { PageTitle } from '~/components/PageHeader'
import { ErrorPanel } from '~/components/Panels'
import { ProjectTabs } from '~/components/ProjectTabs'
import { RunsBrowser } from '~/components/RunsBrowser'
import { hasProjectRole, needsProjectRole } from '~/lib/access'
import { notConnected } from '~/lib/connection'
import { historyStats } from '~/lib/history'
import { clean, parseFilters, type RunFilters } from '~/lib/runFilters'

export const Route = createFileRoute('/$org/$project/')({
  validateSearch: (s: Record<string, unknown>): RunFilters => {
    const { project: _, ...f } = parseFilters(s)
    return f
  },
  loaderDeps: ({ search }) => search,
  loader: async ({ context, params, deps, location }) => {
    const [list] = await Promise.all([
      context.queryClient.ensureQueryData(projectsQuery(params.org)),
      context.queryClient.prefetchInfiniteQuery(
        runListQuery(params.org, { ...deps, project: params.project }),
      ),
    ])
    // Signed out, the list holds only public projects: one that isn't
    // there may be private, so sign in to see it.
    if (!list.projects.some((p) => p.name === params.project)) {
      const signedIn = await context.queryClient
        .fetchQuery(currentSessionQuery)
        .then(() => true)
        .catch(() => false)
      if (!signedIn) throw redirect({ to: '/login', search: { next: location.href } })
    }
  },
  component: ProjectPage,
})

function ProjectPage() {
  const { org, project: name } = Route.useParams()
  const filters = Route.useSearch()
  const navigate = useNavigate({ from: Route.fullPath })
  const projects = useQuery(projectsQuery(org))
  const project = projects.data?.projects.find((p) => p.name === name)
  const history = project?.history ?? []
  const stats = historyStats(history)
  const lastFailed = history.find((h) => h.status === 'ended' && h.result !== 'cancelled')
  const failing = lastFailed?.result === 'failure' ? lastFailed : undefined
  const { signedOut } = useSession()
  const cannot = hasProjectRole(project?.my_role ?? undefined, 'run')
    ? undefined
    : needsProjectRole('run', name, org)

  const start = useMutation({
    mutationFn: () => {
      if (!project) throw new Error('no such project')
      return runPipeline(org, project.name, project.default_branch)
    },
    onSuccess: (run) =>
      navigate({
        to: '/$org/$project/runs/$number',
        params: { org, project: run.project, number: run.number },
      }),
  })
  const again = useMutation({
    mutationFn: (number: number) => rerun(org, name, number),
    onSuccess: (run) =>
      navigate({
        to: '/$org/$project/runs/$number',
        params: { org, project: run.project, number: run.number },
      }),
  })

  if (projects.error) return <ErrorPanel error={projects.error} />
  const web = project && /^https?:\/\//.test(project.repo_url) ? project.repo_url : undefined

  return (
    <div className="space-y-5">
      <header className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <PageTitle kind="project" name={name} />
        {project && (
          <p className="min-w-0 truncate text-[13px] text-secondary">
            {project.repo_url.replace(/^https?:\/\//, '')}
            {' · '}default branch <span className="font-mono">{project.default_branch}</span>
            {stats.failingFor > 0 && (
              <span className="text-failed">
                {' · '}failing on {project.default_branch}
              </span>
            )}
          </p>
        )}
        <div className="ml-auto flex items-center gap-2">
          {web && (
            <a
              href={web}
              target="_blank"
              rel="noreferrer"
              className="inline-flex h-8 items-center gap-1.5 rounded-md border border-strong bg-raised px-3 text-[13px] hover:bg-hover"
            >
              Open repository <ExternalLink size={13} aria-hidden />
            </a>
          )}
          {failing && !signedOut && (
            <Button
              icon={<RotateCcw size={13} aria-hidden />}
              onClick={() => again.mutate(failing.number)}
              disabled={again.isPending}
              disabledReason={cannot}
            >
              Rerun failed
            </Button>
          )}
          {!signedOut && (
            <Button
              variant="primary"
              onClick={() => start.mutate()}
              disabled={!project || start.isPending}
              disabledReason={cannot}
            >
              {start.isPending ? 'Starting…' : 'Run pipeline'}
              <Kbd>N</Kbd>
            </Button>
          )}
        </div>
      </header>
      <ProjectTabs org={org} project={name} />
      {project && notConnected(project) && <NotConnectedNotice org={org} project={project} />}
      {start.error != null && <ErrorPanel error={start.error} title="The run didn't start" />}
      {again.error != null && <ErrorPanel error={again.error} title="The rerun was refused" />}
      <div className="grid items-start gap-5 lg:grid-cols-[minmax(0,1fr)_22rem]">
        <RunsBrowser
          org={org}
          project={name}
          filters={filters}
          onFilters={(f) => void navigate({ search: clean(f), replace: true })}
          // Someone who may be setting it up sees what is left to do;
          // signed out, a public project only says it has no runs. A
          // project the list doesn't have, or a Not connected one, whose
          // pushes start no runs, isn't waiting for a first run.
          {...(signedOut || !project || notConnected(project)
            ? {}
            : {
                empty: <FirstRun org={org} project={name} defaultBranch={project.default_branch} />,
              })}
          {...(cannot || signedOut
            ? {}
            : {
                onNew: () => {
                  if (project && !start.isPending) start.mutate()
                },
              })}
        />
        {project && (
          <div className="lg:sticky lg:top-16">
            <HistoryCard org={org} project={project} />
          </div>
        )}
      </div>
    </div>
  )
}
