import path from 'node:path'
import { defineConfig } from '@rspress/core'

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
    llmsTxt: ({ title, description, sections }) =>
      [
        `# ${title}`,
        '',
        `> ${description}`,
        '',
        'Pipelines are YAML files; the full syntax is in /reference/pipeline.md.',
        'The REST API is described by the OpenAPI document at /openapi.json.',
        'Pipeline files have a JSON Schema at /schema/pipeline.json, job group files under .hod/jobs/ at /schema/jobs.json.',
        ...sections.flatMap((section) => [
          '',
          `## ${section.title}`,
          '',
          ...section.pages.map(
            (page) =>
              `- [${page.title}](${page.link})${page.description ? `: ${page.description}` : ''}`,
          ),
        ]),
        '',
      ].join('\n'),
  },
})
