// Every page of an org, inside the app's frame and kept live by the org's
// event stream. Signed out works too, for an org's public projects: their
// pages read without a session, and anything private answers 401, which
// sends the browser to /login (main.tsx).
import { createFileRoute, Outlet, useParams } from '@tanstack/react-router'
import { AppShell } from '~/components/AppShell'
import { useOrgEvents } from '~/events/useOrgEvents'
import { PaletteProvider } from '~/palette/Palette'

export const Route = createFileRoute('/$org')({
  component: OrgLayout,
})

function OrgLayout() {
  const { org } = Route.useParams()
  const { project, number } = useParams({ strict: false })
  const live = useOrgEvents(org)
  return (
    <PaletteProvider org={org}>
      <AppShell
        org={org}
        live={live}
        {...(project ? { project } : {})}
        {...(project && number ? { run: number } : {})}
      >
        <Outlet />
      </AppShell>
    </PaletteProvider>
  )
}
