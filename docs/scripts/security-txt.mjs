// Writes doc_build/.well-known/security.txt (RFC 9116), where to report a
// vulnerability in Hod (design/public-exposure.md, section 8). Runs after
// `rspress build`. Expires is required and should be under a year ahead:
// it is set 180 days after the build, so every deploy renews it, and a site
// left without a deploy for half a year lets it lapse.
import { mkdirSync, writeFileSync } from 'node:fs'

const days = 180
const expires = new Date(Date.now() + days * 24 * 60 * 60 * 1000)
expires.setUTCHours(0, 0, 0, 0)

const lines = [
  '# Hod: https://github.com/hod-ci/hod',
  "# A self-hosted Hod server's own setup: report it to that server's admin.",
  'Contact: https://github.com/hod-ci/hod/security/advisories/new',
  'Contact: mailto:security@hod.sh',
  `Expires: ${expires.toISOString().replace('.000Z', 'Z')}`,
  'Policy: https://github.com/hod-ci/hod/security/policy',
  'Canonical: https://docs.hod.sh/.well-known/security.txt',
  'Preferred-Languages: en',
]

const dir = new URL('../doc_build/.well-known/', import.meta.url)
mkdirSync(dir, { recursive: true })
writeFileSync(new URL('security.txt', dir), `${lines.join('\n')}\n`)
console.log(`security.txt written: expires ${expires.toISOString().slice(0, 10)}`)
