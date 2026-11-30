// Copies the files the site serves but doesn't own into content/public/:
// the REST API's OpenAPI document (api/openapi.json, generated from the
// server by `just openapi`) and the pipeline JSON Schema
// (crates/kiln-pipeline/schema/pipeline.json). Pages and agents read
// them at /openapi.json and /schema/pipeline.json. The copies are build
// inputs, not committed.
import { copyFileSync, mkdirSync } from 'node:fs'

const copies = [
  ['../../api/openapi.json', '../content/public/openapi.json'],
  ['../../crates/kiln-pipeline/schema/pipeline.json', '../content/public/schema/pipeline.json'],
]
mkdirSync(new URL('../content/public/schema/', import.meta.url), { recursive: true })
for (const [from, to] of copies) {
  copyFileSync(new URL(from, import.meta.url), new URL(to, import.meta.url))
}
