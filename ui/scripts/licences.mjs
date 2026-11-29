// Fails when a package the UI ships (production dependencies: they end up
// in the server binary) has a licence outside the allowlist. The list is
// deny.toml's, plus OFL-1.1 for the IBM Plex fonts. Development tools
// aren't shipped, so they aren't checked.
import { execFileSync } from 'node:child_process'

const allowed = new Set([
  '0BSD',
  'Apache-2.0',
  'BSD-2-Clause',
  'BSD-3-Clause',
  'BSL-1.0',
  'CC0-1.0',
  'ISC',
  'MIT',
  'MIT-0',
  'OFL-1.1',
  'Unicode-3.0',
  'Unlicense',
  'Zlib',
])

const out = execFileSync('pnpm', ['licenses', 'list', '--prod', '--json'], { encoding: 'utf8' })
const byLicence = JSON.parse(out)
const bad = []
let count = 0
for (const [licence, packages] of Object.entries(byLicence)) {
  // An SPDX expression: every "OR" choice is acceptable if one is allowed;
  // every "AND" part must be.
  const ok = licence
    .replace(/[()]/g, '')
    .split(/\s+AND\s+/)
    .every((part) => part.split(/\s+OR\s+/).some((l) => allowed.has(l.trim())))
  for (const p of packages) {
    count++
    if (!ok) bad.push(`${p.name}@${p.versions?.join(',') ?? p.version}: ${licence}`)
  }
}
if (bad.length > 0) {
  console.error(`licences not allowed (ui/scripts/licences.mjs):\n  ${bad.join('\n  ')}`)
  process.exit(1)
}
console.log(`licences ok: ${count} packages`)
