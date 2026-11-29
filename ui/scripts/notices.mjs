// Writes the web UI's part of THIRD-PARTY-NOTICES.txt (.kiln/notices/,
// the Dockerfile) to the file given: the licence and notice files of every
// package the UI's build ships (production dependencies), as notices/go.sh
// does for Go modules.
import { execFileSync } from 'node:child_process'
import { readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const out = process.argv[2]
if (!out) {
  console.error('usage: node scripts/notices.mjs <out>')
  process.exit(2)
}
const list = JSON.parse(
  execFileSync('pnpm', ['licenses', 'list', '--prod', '--json', '--long'], { encoding: 'utf8' }),
)
const packages = Object.values(list)
  .flat()
  .sort((a, b) => a.name.localeCompare(b.name))
const rule = '-'.repeat(70)
const parts = [
  'npm packages (the web UI, embedded in kiln-server)',
  '==================================================',
]
for (const p of packages) {
  for (const [i, version] of p.versions.entries()) {
    const dir = p.paths[i]
    parts.push(
      '',
      rule,
      `${p.name} ${version}  ${p.license}  https://www.npmjs.com/package/${p.name}`,
    )
    const files = readdirSync(dir).filter((f) => /^(licen[cs]e|copying|notice)/i.test(f))
    if (files.length === 0) parts.push('', `(no licence file; licence: ${p.license})`)
    for (const f of files.sort()) parts.push('', readFileSync(join(dir, f), 'utf8').trimEnd())
  }
}
writeFileSync(out, `${parts.join('\n')}\n`)
console.log(`notices for ${packages.length} packages in ${out}`)
