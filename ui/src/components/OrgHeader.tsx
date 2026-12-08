// The top of every org-level page (design/ui.md, section 5): the org's name
// and kind, its counts and runners, and its tabs.
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Plus } from 'lucide-react'
import { useOrgRole } from '~/api/access'
import { projectsQuery, recentRunsQuery, runnersQuery } from '~/api/queries'
import { hasOrgRole } from '~/lib/access'
import { projectState } from '~/lib/history'
import { PageTitle, type Tab, Tabs } from './PageHeader'

export function OrgHeader({ org }: { org: string }) {
  const role = useOrgRole(org)
  const projects = useQuery(projectsQuery(org))
  const runs = useQuery(recentRunsQuery(org))
  // Members see the org's runners; someone reading its public projects doesn't.
  const runners = useQuery({ ...runnersQuery(org), enabled: hasOrgRole(role, 'viewer') })
  const tabs: Tab[] = [
    { label: 'Overview', link: { to: '/$org', params: { org } }, exact: true },
    { label: 'Runs', link: { to: '/$org/runs', params: { org } } },
  ]
  // Pages a role can never use aren't shown at all.
  if (hasOrgRole(role, 'owner')) {
    tabs.push({ label: 'Settings', link: { to: '/$org/settings', params: { org } } })
  }

  const list = projects.data?.projects ?? []
  const recent = runs.data?.runs ?? []
  const running = recent.filter((r) => r.status === 'running').length
  const waiting = recent.filter((r) => r.status === 'queued' || r.status === 'waiting').length
  const failing = list.filter((p) => projectState(p.history) === 'failing').length
  const online = runners.data?.runners.filter((r) => r.status === 'online') ?? []
  const busy = online.filter((r) => (r.busy ?? 0) > 0).length

  return (
    <header className="space-y-4">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <div className="min-w-0 space-y-1">
          <PageTitle kind="org" name={org} />
          {projects.data && (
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
          )}
        </div>
        <div className="ml-auto flex items-center gap-2">
          {runners.data && (
            <span className="inline-flex h-7 items-center gap-2 rounded-full border border-subtle px-3 text-[12px] text-secondary">
              <span
                aria-hidden
                className={
                  online.length
                    ? 'size-1.5 rounded-full bg-passed'
                    : 'size-1.5 rounded-full bg-faint'
                }
              />
              {online.length} runner{online.length === 1 ? '' : 's'} online
              {busy > 0 && <span className="text-faint">· {busy} busy</span>}
            </span>
          )}
          {hasOrgRole(role, 'owner') && (
            <Link
              to="/$org"
              params={{ org }}
              search={{ add: '' }}
              className="inline-flex h-8 items-center gap-1.5 rounded-md border border-strong bg-raised px-3 text-[13px] hover:bg-hover"
            >
              <Plus size={14} aria-hidden />
              Add repository
            </Link>
          )}
        </div>
      </div>
      <Tabs tabs={tabs} />
    </header>
  )
}
