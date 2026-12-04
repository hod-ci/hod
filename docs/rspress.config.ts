import { readFileSync } from 'node:fs'
import path from 'node:path'
import { defineConfig } from '@rspress/core'
import { runOutput } from './theme/run-output'

const content = path.join(import.meta.dirname, 'content')

type MetaEntry = string | { type: string; name?: string; label?: string; link?: string }

const meta = (dir: string): MetaEntry[] =>
  JSON.parse(readFileSync(path.join(content, dir, '_meta.json'), 'utf8'))

// A folder's pages in sidebar order, as paths from content/ without .md:
// sub-folders ({type: 'dir'}) in their place, and a link to a page (Install,
// the site's root) as that page.
const pagesOf = (dir: string): string[] =>
  meta(dir).flatMap((entry) => {
    if (typeof entry === 'string') return [`${dir}${entry}`]
    if (entry.type === 'dir') return pagesOf(`${dir}${entry.name}/`)
    if (entry.type === 'custom-link' && entry.link?.startsWith('/'))
      return [entry.link.slice(1).replace(/\/$/, '/index') || 'index']
    return []
  })

// The sidebar's groups: the folders in content/_meta.json, with their labels.
const groups = meta('').flatMap((entry): [dir: string, heading: string][] =>
  typeof entry === 'object' && entry.type === 'dir'
    ? [[`${entry.name}/`, entry.label ?? entry.name ?? '']]
    : [],
)

// A page's title and description, from its frontmatter.
const frontmatter = (file: string) => {
  const head =
    readFileSync(path.join(content, file), 'utf8').match(/^---\n([\s\S]*?)\n---/)?.[1] ?? ''
  return {
    title: head.match(/^title: (.*)$/m)?.[1] ?? file,
    description: head.match(/^description: "(.*)"$/m)?.[1],
  }
}

// Hod's docs site (design/docs-site.md). Pages live in content/;
// scripts/public.mjs copies the OpenAPI document and the pipeline JSON
// Schema into content/public/ before every build.
export default defineConfig({
  root: 'content',
  title: 'Hod',
  // Absolute URLs in sitemap.xml, llms.txt and the pages' Markdown links.
  siteOrigin: 'https://docs.hod.sh',
  description:
    'Self-hosted, open-source CI/CD. Pipelines are typed and checked before they run, run the same on your laptop as on the server, and skip steps whose inputs did not change.',
  globalStyles: path.join(import.meta.dirname, 'theme/hod.css'),
  // The Hod mark (ui/public/favicon.svg), one ink per theme.
  icon: '/favicon.svg',
  // The PNG for browsers without SVG favicons, and the home-screen icon.
  head: [
    '<link rel="icon" href="/favicon-32.png" sizes="32x32" type="image/png">',
    '<link rel="apple-touch-icon" href="/apple-touch-icon.png">',
  ],
  logo: { light: '/mark-light.svg', dark: '/mark-dark.svg' },
  logoText: 'hod',
  // Rspress writes this title in capitals; the outline's style is sentence case.
  i18nSource: (source) => ({
    ...source,
    outlineTitle: { ...source.outlineTitle, en: 'On this page' },
  }),
  markdown: {
    // ```output blocks: what `hod` prints, drawn like the app's log
    // (theme/run-output.ts). The language itself is plain text.
    shiki: { langAlias: { output: 'text' }, transformers: [runOutput] },
    // Files in public/ are static files, not pages.
    link: {
      checkDeadLinks: { excludes: ['/openapi.json', '/schema/pipeline.json', '/schema/jobs.json'] },
    },
  },
  llms: {
    // The default index, with a note on where the two contracts are.
    llmsTxt: ({ title, description, sections, siteOrigin }) =>
      [
        `# ${title}`,
        '',
        `> ${description}`,
        '',
        'Pipelines are YAML files; the full syntax is in /reference/pipeline.md.',
        'The REST API is described by the OpenAPI document at /openapi.json.',
        'Pipeline files have a JSON Schema at /schema/pipeline.json, job group files under .hod/jobs/ at /schema/jobs.json.',
        // Rspress groups pages by top-bar item, of which the site has none
        // (one sidebar), and leaves out the root page, which is Install
        // here. So list them as the sidebar does.
        ...(() => {
          const byPath = new Map<string, { title?: string; link: string; description?: string }>(
            sections
              .flatMap((section) => section.pages)
              .map((page) => [new URL(page.link).pathname.replace(/\.md$/, ''), page]),
          )
          byPath.set('/index', {
            ...frontmatter('index.md'),
            link: new URL('/index.md', siteOrigin).href,
          })
          const lines = groups.flatMap(([dir, heading]) => [
            '',
            `## ${heading}`,
            '',
            ...pagesOf(dir).map((name) => {
              const page = byPath.get(`/${name}`)
              if (!page) throw new Error(`llms.txt: no page /${name}`)
              byPath.delete(`/${name}`)
              return `- [${page.title}](${page.link})${page.description ? `: ${page.description}` : ''}`
            }),
          ])
          if (byPath.size > 0)
            throw new Error(`llms.txt: pages in no _meta.json: ${[...byPath.keys()]}`)
          return lines
        })(),
        '',
      ].join('\n'),
  },
})
