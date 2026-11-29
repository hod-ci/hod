import type { QueryClient } from '@tanstack/react-query'
import { createRootRouteWithContext, Link, Outlet } from '@tanstack/react-router'
import { ErrorPanel } from '~/components/Panels'

export interface RouterContext {
  queryClient: QueryClient
}

export const Route = createRootRouteWithContext<RouterContext>()({
  component: Outlet,
  notFoundComponent: NotFound,
  errorComponent: ({ error }) => (
    <Centered>
      <ErrorPanel error={error} />
    </Centered>
  ),
})

function NotFound() {
  return (
    <Centered>
      <p className="font-medium">Nothing here</p>
      <p className="text-secondary">
        This page doesn't exist.{' '}
        <Link to="/" className="text-accent hover:underline">
          Go home
        </Link>
      </p>
    </Centered>
  )
}

export function Centered({ children }: { children: React.ReactNode }) {
  return (
    <div className="grid min-h-full place-items-center p-6">
      <div className="w-full max-w-md space-y-2">{children}</div>
    </div>
  )
}
