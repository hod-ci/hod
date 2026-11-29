// "/": the server's org. Signed out, the login page.
import { createFileRoute, redirect } from '@tanstack/react-router'
import { isUnauthorized } from '~/api/client'
import { serverQuery } from '~/api/queries'

export const Route = createFileRoute('/')({
  beforeLoad: async ({ context }) => {
    let org: string
    try {
      org = (await context.queryClient.ensureQueryData(serverQuery)).org
    } catch (e) {
      if (isUnauthorized(e)) throw redirect({ to: '/login' })
      throw e
    }
    throw redirect({ to: '/$org', params: { org } })
  },
})
