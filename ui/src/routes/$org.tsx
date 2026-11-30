// Every page of an org: signed in, inside the app's frame, and kept live
// by the org's event stream.
import { createFileRoute, Outlet, redirect, useParams } from '@tanstack/react-router'
import { isUnauthorized } from '~/api/client'
import { serverQuery } from '~/api/queries'
import { AppShell } from '~/components/AppShell'
import { useOrgEvents } from '~/events/useOrgEvents'
import { PaletteProvider } from '~/palette/Palette'

export const Route = createFileRoute('/$org')({
  beforeLoad: async ({ context, location }) => {
    try {
      await context.queryClient.ensureQueryData(serverQuery)
    } catch (e) {
      if (isUnauthorized(e)) throw redirect({ to: '/login', search: { next: location.href } })
      throw e
    }
  },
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
