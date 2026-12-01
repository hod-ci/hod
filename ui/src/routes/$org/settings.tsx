// An org's settings (design/auth.md, phase A4), for its owners: General,
// Members (with invite links), everyone's Tokens, and the Audit log. Others
// never see the tab; reaching it by URL says what it needs.
import { createFileRoute, Link, Outlet } from '@tanstack/react-router'
import { useOrgRole, useSession } from '~/api/access'
import { OrgHeader } from '~/components/OrgHeader'
import { NotAllowed } from '~/components/Panels'
import { hasOrgRole, needsOrgRole } from '~/lib/access'

export const Route = createFileRoute('/$org/settings')({
  component: OrgSettings,
})

const sections = [
  { label: 'General', to: '/$org/settings', exact: true },
  { label: 'Members', to: '/$org/settings/members', exact: false },
  { label: 'Tokens', to: '/$org/settings/tokens', exact: false },
  { label: 'Audit log', to: '/$org/settings/audit', exact: false },
] as const

function OrgSettings() {
  const { org } = Route.useParams()
  const { loading } = useSession()
  const role = useOrgRole(org)
  return (
    <div className="space-y-5">
      <OrgHeader org={org} />
      {loading ? null : !hasOrgRole(role, 'owner') ? (
        <NotAllowed need={needsOrgRole('owner', org)} />
      ) : (
        <div className="grid items-start gap-6 md:grid-cols-[11rem_minmax(0,1fr)]">
          <nav
            aria-label="Settings"
            className="flex flex-col gap-0.5 text-[13px] md:sticky md:top-16"
          >
            {sections.map((s) => (
              <Link
                key={s.to}
                to={s.to}
                params={{ org }}
                activeOptions={{ exact: s.exact, includeSearch: false }}
                className="rounded-md px-2.5 py-1.5 text-secondary hover:bg-hover hover:text-primary"
                activeProps={{ className: 'bg-raised font-medium text-primary!' }}
              >
                {s.label}
              </Link>
            ))}
          </nav>
          <div className="min-w-0 space-y-5">
            <Outlet />
          </div>
        </div>
      )}
    </div>
  )
}
