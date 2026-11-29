// Writes a Brotli (.br) and a gzip (.gz) copy next to every compressible
// file of the build, so kiln-server serves them without compressing on
// each request (docs/design/ui.md, section 3). Node's zlib only: no
// dependency.
import { readdir, readFile, stat, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { brotliCompressSync, constants, gzipSync } from 'node:zlib'

const dir = process.argv[2] ?? 'dist'
// Not source maps: kiln-server leaves them out of the binary.
const compressible = /\.(html|js|mjs|css|svg|json|txt|wasm)$/

async function* files(d) {
  for (const e of await readdir(d, { withFileTypes: true })) {
    const p = join(d, e.name)
    if (e.isDirectory()) yield* files(p)
    else yield p
  }
}

let n = 0
for await (const f of files(dir)) {
  if (!compressible.test(f)) continue
  const data = await readFile(f)
  if ((await stat(f)).size < 512) continue
  await writeFile(
    `${f}.br`,
    brotliCompressSync(data, {
      params: {
        [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY,
        [constants.BROTLI_PARAM_SIZE_HINT]: data.length,
      },
    }),
  )
  await writeFile(`${f}.gz`, gzipSync(data, { level: 9 }))
  n++
}
console.log(`compressed ${n} files in ${dir}`)
