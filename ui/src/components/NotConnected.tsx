// A Not connected project (design/connect-repository.md, section 6): a
// badge on its card, with the reason as a tooltip, and a notice on its page
// with a link to where the repository is added back to the GitHub App.
import { useQuery } from '@tanstack/react-query'
import { ExternalLink, Unplug } from 'lucide-react'
import { useOrgRole } from '~/api/access'
import type { Schemas } from '~/api/client'
import { forgesQuery } from '~/api/queries'
import { hasOrgRole } from '~/lib/access'
import { cn } from '~/lib/cn'
import { notConnectedText } from '~/lib/connection'
import { Tooltip } from './Tooltip'

export function NotConnectedBadge({
  project,
  className,
}: {
  project: Schemas['Project']
  className?: string
}) {
  return (
    <Tooltip content={notConnectedText(project)}>
      <button
        type="button"
        className={cn(
          'relative z-10 inline-flex h-6 cursor-default items-center gap-1.5 rounded-full border border-strong px-2 font-medium text-[12px] text-waiting',
          className,
        )}
      >
        <Unplug size={12} aria-hidden />
        Not connected
        <span className="sr-only">: {notConnectedText(project)}</span>
      </button>
    </Tooltip>
  )
}

export function NotConnectedNotice({ org, project }: { org: string; project: Schemas['Project'] }) {
  const owner = hasOrgRole(useOrgRole(org), 'owner')
  // The install page comes from the forges, which only owners may list.
  const forges = useQuery({ ...forgesQuery(org), enabled: owner })
  const install = forges.data?.github?.install_url
  return (
    <div role="status" className="flex gap-3 rounded-xl border border-strong px-4 py-3 text-[13px]">
      <Unplug aria-hidden size={18} className="mt-0.5 shrink-0 text-waiting" />
      <div className="min-w-0 space-y-1">
        <p className="font-medium">Not connected</p>
        <p className="text-secondary">
          {notConnectedText(project)} Its pushes start no runs. Its runs, secrets and schedules are
          kept.
        </p>
        {install ? (
          <a
            href={install}
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 underline"
          >
            Add it to the App's repositories on GitHub <ExternalLink size={12} aria-hidden />
          </a>
        ) : (
          <p className="text-secondary">
            An owner of {org} can add it to the App's repositories on GitHub.
          </p>
        )}
      </div>
    </div>
  )
}
