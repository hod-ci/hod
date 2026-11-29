// The API client: typed from api/openapi.json (src/api/schema.d.ts, `just
// ui-types`). The session cookie goes with every request
// (docs/design/rest-api.md, section 7); the UI never holds a token.
import createClient from 'openapi-fetch'
import type { components, paths } from './schema'

export const api = createClient<paths>({ credentials: 'same-origin' })

export type Schemas = components['schemas']
export type Problem = Schemas['Problem']

/** A failed request, with the server's problem details. */
export class ApiError extends Error {
  readonly status: number
  readonly problem: Problem | undefined

  constructor(status: number, problem?: Problem) {
    super(problem?.detail ?? problem?.title ?? `request failed (${status})`)
    this.status = status
    this.problem = problem
  }
}

/** The data of a response, or an `ApiError`. */
export async function call<T>(
  request: Promise<{ data?: T; error?: unknown; response: Response }>,
): Promise<T> {
  const { data, error, response } = await request
  if (response.ok) return data as T
  throw new ApiError(response.status, (error as Problem | undefined) ?? undefined)
}

export const isUnauthorized = (e: unknown) => e instanceof ApiError && e.status === 401
