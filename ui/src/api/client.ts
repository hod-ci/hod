// The API client: typed from api/openapi.json (src/api/schema.d.ts, `just
// ui-types`). The session cookie goes with every request
// (docs/design/rest-api.md, section 7); the UI never holds a token.
import createClient from 'openapi-fetch'
import type { components, paths } from './schema'

export const api = createClient<paths>({ baseUrl: '/api/v1', credentials: 'same-origin' })

export type Schemas = components['schemas']
