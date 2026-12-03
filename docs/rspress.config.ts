import { readFileSync } from 'node:fs'
import path from 'node:path'
import { defineConfig } from '@rspress/core'

const content = path.join(import.meta.dirname, 'content')

// The sidebar's groups (content/_meta.json), in order: the Get started
// pages are the site's root.
const groups: [dir: string, heading: string][] = [
  ['', 'Get started'],
  ['pipelines/', 'Writing pipelines'],
  ['self-hosting/', 'Self-hosting'],
  ['reference/', 'Reference'],
]

// A folder's pages in sidebar order, from its _meta.json, with those of its
// collapsible sub-folders ({type: 'dir'}) in their place.
const pagesOf = (dir: string): string[] =>
  JSON.parse(readFileSync(path.join(content, dir, '_meta.json'), 'utf8')).flatMap(
    (entry: string | { type: string; name?: string }) =>
      typeof entry === 'string'
        ? [entry]
        : entry.type === 'dir'
          ? pagesOf(`${dir}${entry.name}/`).map((page) => `${entry.name}/${page}`)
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
  markdown: {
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
              const page = byPath.get(`/${dir}${name}`)
              if (!page) throw new Error(`llms.txt: no page /${dir}${name}`)
              byPath.delete(`/${dir}${name}`)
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
