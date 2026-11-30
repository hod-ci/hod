// Step-up (design/auth.md, section 6): a change that needs a recent
// sign-in answers 401 with the problem code `reauth`. The browser then
// signs in again through the session's provider, which is asked to check
// who it is (OIDC `prompt=login`, GitHub's account picker), and comes back
// to the page. The change itself isn't retried: the user does it again.
import type { QueryClient } from '@tanstack/react-query'
import { ApiError } from './client'
import { currentSessionQuery } from './queries'

/** Whether `e` asks for a recent sign-in. */
export const isReauth = (e: unknown) =>
  e instanceof ApiError && e.status === 401 && e.problem?.code === 'reauth'

/** Where to sign in again: the session's provider, else the login page. */
export function reauthUrl(provider: string | null | undefined, next: string): string {
  const back = encodeURIComponent(next)
  return provider
    ? `/login/${encodeURIComponent(provider)}?reauth=1&next=${back}`
    : `/login?reauth=1&next=${back}`
}

/** Sends the browser to sign in again, then back to `next`. */
export async function reauthenticate(qc: QueryClient, next: string) {
  let provider: string | null | undefined
  try {
    provider = (await qc.fetchQuery(currentSessionQuery)).provider
  } catch {
    provider = undefined
  }
  window.location.assign(reauthUrl(provider, next))
}
