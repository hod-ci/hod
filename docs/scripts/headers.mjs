// Writes doc_build/_headers, the response headers Cloudflare adds to the
// docs site's files (design/docs-site.md, "Hosting"). Runs after
// `rspress build`. The Content-Security-Policy allows each inline script
// by its hash, computed here from the built pages, so a new Rspress that
// changes its inline scripts gets new hashes instead of a broken page.
import { createHash } from 'node:crypto'
import { readdirSync, readFileSync, writeFileSync } from 'node:fs'

const out = new URL('../doc_build/', import.meta.url)

const hashes = new Set()
for (const file of readdirSync(out, { recursive: true })) {
  if (!file.endsWith('.html')) continue
  const html = readFileSync(new URL(file, out), 'utf8')
  for (const [, attrs, body] of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)) {
    if (/(?:^|\s)src\s*=/.test(attrs) || body.trim() === '') continue
    hashes.add(`'sha256-${createHash('sha256').update(body).digest('base64')}'`)
  }
}
// Rspress puts its theme script inline on every page; none found means the
// build changed shape, and this script should be looked at again.
if (hashes.size === 0) throw new Error('no inline scripts in doc_build: check scripts/headers.mjs')

const csp = [
  "default-src 'self'",
  `script-src 'self' ${[...hashes].sort().join(' ')}`,
  // Scalar's API reference sets inline styles.
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data:",
  "font-src 'self' data:",
  "connect-src 'self'",
  "object-src 'none'",
  "base-uri 'self'",
  "form-action 'self'",
  "frame-ancestors 'none'",
].join('; ')

const rules = {
  '/*': {
    // No includeSubDomains or preload: those are set once, on hod.sh.
    'Strict-Transport-Security': 'max-age=31536000',
    'Content-Security-Policy': csp,
    'X-Content-Type-Options': 'nosniff',
    'Referrer-Policy': 'strict-origin-when-cross-origin',
  },
  // Rspress names these files by their content hash.
  '/static/*': { 'Cache-Control': 'public, max-age=31536000, immutable' },
  // The JSON Schemas editors fetch (SchemaStore's catalog points here).
  // Any origin may read them, so vscode.dev and Monaco can; an hour's
  // caching, not immutable, so a fixed schema reaches editors.
  '/schema/*': {
    'Access-Control-Allow-Origin': '*',
    'Cache-Control': 'public, max-age=3600',
  },
  // RFC 9116 asks for this exact type. A day's cache, as each build
  // renews the file's Expires.
  '/.well-known/security.txt': {
    'Content-Type': 'text/plain; charset=utf-8',
    'Cache-Control': 'public, max-age=86400',
  },
}

const lines = Object.entries(rules).flatMap(([path, headers]) => [
  path,
  ...Object.entries(headers).map(([name, value]) => `  ${name}: ${value}`),
])
// Cloudflare's limits: 100 rules, 2,000 characters a line.
if (Object.keys(rules).length > 100) throw new Error('_headers: more than 100 rules')
const long = lines.find((line) => line.length > 2000)
if (long) throw new Error(`_headers: line over 2,000 characters: ${long.slice(0, 60)}…`)
writeFileSync(new URL('_headers', out), `${lines.join('\n')}\n`)
console.log(`_headers written: ${hashes.size} inline script hash(es)`)
