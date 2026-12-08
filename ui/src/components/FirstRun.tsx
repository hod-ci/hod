// A project with no runs (design/connect-repository.md, section 8): what is
// left to do before its first run, in place of "No runs yet". A pipeline
// file to start from, the command that stores its secret, a warning when
// pull requests would wait for a runner, and a live "Waiting for the first
// run…": the run list takes its place when the org's event stream brings
// the project's first run.
import { useQuery } from '@tanstack/react-query'
import { ExternalLink, TriangleAlert } from 'lucide-react'
import type { ReactNode } from 'react'
import { useOrgRole } from '~/api/access'
import { runnersQuery } from '~/api/queries'
import { hasOrgRole } from '~/lib/access'
import { pullRequestsWait, secretCommand, starterPipeline, starterSecret } from '~/lib/checklist'
import { Copyable } from './Form'

const docs = 'https://docs.hod.sh'

export function FirstRun({
  org,
  project,
  defaultBranch,
}: {
  org: string
  project: string
  /** Where the starter's deploy job runs. */
  defaultBranch: string | undefined
}) {
  // Only org members may list runners; for anyone else (a 403, or signed
  // out) the warning is left out rather than guessed.
  const runners = useQuery({ ...runnersQuery(org), enabled: hasOrgRole(useOrgRole(org), 'viewer') })
  const wait = runners.error ? undefined : pullRequestsWait(runners.data?.runners)
  const branch = defaultBranch ?? 'the default branch'

  const steps: { title: string; body: ReactNode; warn?: boolean }[] = [
    {
      title: 'Add .hod/pipeline.yaml',
      body: (
        <>
          <p className="text-secondary">
            A pipeline to start from: <code className="font-mono">check</code> runs on every push
            and pull request; <code className="font-mono">deploy</code> runs after it for pushes to{' '}
            <span className="font-mono">{branch}</span>, with the secret{' '}
            <code className="font-mono">{starterSecret}</code>.{' '}
            <DocsLink href={`${docs}/start/first-pipeline`}>A first pipeline</DocsLink>
          </p>
          <Copyable value={starterPipeline.trimEnd()} block label=".hod/pipeline.yaml" />
        </>
      ),
    },
    {
      title: 'Store its secrets',
      body: (
        <>
          <p className="text-secondary">
            Secrets are stored with the CLI; the web UI can't set them yet.{' '}
            <DocsLink href={`${docs}/pipelines/secrets`}>Secrets</DocsLink>
          </p>
          <Copyable value={secretCommand(project)} label="the command" />
        </>
      ),
    },
  ]
  if (wait)
    steps.push({
      title: 'Runners',
      warn: true,
      body: (
        <p className="text-secondary">
          Pull requests will wait: no online runner takes unprotected jobs.{' '}
          <DocsLink href={`${docs}/self-hosting/runners#runner-trust`}>Runner trust</DocsLink>
        </p>
      ),
    })
  steps.push({
    title: 'Push',
    body: (
      <p role="status" className="flex items-center gap-2 text-secondary">
        <span aria-hidden className="size-2 animate-pulse rounded-full bg-running" />
        Waiting for the first run…
      </p>
    ),
  })

  return (
    <section
      aria-label={`Set up ${project}`}
      className="space-y-5 rounded-xl border border-subtle bg-surface px-5 py-4 text-[13px]"
    >
      <div>
        <h2 className="font-medium text-[15px]">No runs yet</h2>
        <p className="text-secondary">
          A run starts with a push to the repository once it has a pipeline.
        </p>
      </div>
      <ol className="space-y-5">
        {steps.map((s, i) => (
          <li key={s.title} className="flex gap-3">
            <span
              aria-hidden
              className={
                s.warn
                  ? 'grid size-6 shrink-0 place-items-center text-waiting'
                  : 'grid size-6 shrink-0 place-items-center rounded-full border border-strong text-[12px] text-secondary'
              }
            >
              {s.warn ? <TriangleAlert size={16} /> : i + 1}
            </span>
            <div className="min-w-0 flex-1 space-y-2">
              <h3 className="font-medium">{s.title}</h3>
              {s.body}
            </div>
          </li>
        ))}
      </ol>
    </section>
  )
}

function DocsLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a
      href={href}
      target="_blank"
      rel="noreferrer"
      className="inline-flex items-center gap-1 text-primary underline"
    >
      {children}
      <ExternalLink size={12} aria-hidden />
    </a>
  )
}
