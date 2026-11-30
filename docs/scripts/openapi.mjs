// Copies the REST API's OpenAPI document (api/openapi.json, generated from
// the server by `just openapi`) into public/, where the API reference page
// and agents read it. The copy is a build input, not committed.
import { copyFileSync, mkdirSync } from 'node:fs'

mkdirSync(new URL('../public/', import.meta.url), { recursive: true })
copyFileSync(
  new URL('../../api/openapi.json', import.meta.url),
  new URL('../public/openapi.json', import.meta.url),
)
