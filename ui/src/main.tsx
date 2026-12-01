import { MutationCache, QueryCache, QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createRouter, RouterProvider } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { isUnauthorized } from './api/client'
import { seedFirstScreen } from './api/first'
import { isReauth, reauthenticate } from './api/reauth'
import { TooltipProvider } from './components/Tooltip'
import { routeTree } from './routeTree.gen'
import './styles/app.css'

/** A 401: sign in again for step-up, or because the session ended. */
function unauthorized(e: unknown, meta?: Record<string, unknown>) {
  if (meta?.signedOutOk && !isReauth(e)) return
  if (isReauth(e)) {
    void reauthenticate(queryClient, router.state.location.href)
  } else if (isUnauthorized(e) && router.state.location.pathname !== '/login') {
    void router.navigate({ to: '/login', search: { next: router.state.location.href } })
  }
}

const queryClient: QueryClient = new QueryClient({
  // A session that ended while a page was open: back to signing in.
  queryCache: new QueryCache({ onError: (e, query) => unauthorized(e, query.meta) }),
  // A change that needs a recent sign-in, or whose session ended.
  mutationCache: new MutationCache({ onError: (e) => unauthorized(e) }),
  defaultOptions: {
    queries: {
      // The event stream says when data changed; no polling, no refetch on focus.
      staleTime: 30_000,
      refetchOnWindowFocus: false,
      retry: (n, e) => !isUnauthorized(e) && n < 2,
    },
  },
})

// A run page's data, put into the page by the server: no request for it.
seedFirstScreen(queryClient)

const router = createRouter({
  routeTree,
  context: { queryClient },
  // Fetch on hover and focus (design/ui.md, section 2).
  defaultPreload: 'intent',
  // Query owns caching; the router always asks it.
  defaultPreloadStaleTime: 0,
  scrollRestoration: true,
})

declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router
  }
}

const root = document.getElementById('root')
if (root) {
  createRoot(root).render(
    <StrictMode>
      <QueryClientProvider client={queryClient}>
        <TooltipProvider>
          <RouterProvider router={router} />
        </TooltipProvider>
      </QueryClientProvider>
    </StrictMode>,
  )
}
