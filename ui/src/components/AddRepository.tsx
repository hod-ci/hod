// "Add repository" (design/connect-repository.md, section 5): a dialog on
// the org page, at /{org}?add. GitHub lists what the App can see, each
// with an Add button; GitLab and Forgejo show the webhook to add; a server
// with no forge says so. GitHub sends people back to ?add=github after
// they install the App or add repositories to it: the list is then asked
// for afresh. Its installation_id isn't used, since anyone can forge it.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Check, Copy, ExternalLink, RefreshCw } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { ApiError, api, call, type Schemas } from '~/api/client'
import {
  forgesQuery,
  githubRepositoriesQuery,
  listGitHubRepositories,
  projectsQuery,
} from '~/api/queries'
import { addCommand, eventsText, failedText, listed, secretText } from '~/lib/addRepository'
import { cn } from '~/lib/cn'
import { Button, IconButton } from './Button'
import { Dialog } from './Dialog'
import { ErrorPanel, NotAllowed } from './Panels'

const docs = 'https://docs.hod.sh/self-hosting/forges'

export function AddRepository({
  org,
  open,
  fromGitHub,
  onClose,
}: {
  org: string
  open: boolean
  /** Back from GitHub (`?add=github`): ask GitHub again, not the kept list. */
  fromGitHub: boolean
  onClose: () => void
}) {
  const qc = useQueryClient()
  const forges = useQuery({ ...forgesQuery(org), enabled: open })
  const [refreshing, setRefreshing] = useState(false)
  const refresh = async () => {
    setRefreshing(true)
    try {
      // A fetch in flight would be joined instead, without `refresh`.
      await qc.cancelQueries({ queryKey: githubRepositoriesQuery(org).queryKey })
      await qc.fetchQuery({ ...githubRepositoriesQuery(org, true), staleTime: 0 })
    } catch {
      // The list shows the error.
    } finally {
      setRefreshing(false)
    }
  }
  const f = forges.data
  const none = f && !f.github && !f.gitlab && !f.forgejo
  return (
    <Dialog
      open={open}
      onOpenChange={(o) => !o && onClose()}
      title="Add repository"
      wide
      actions={
        f?.github && (
          <IconButton
            label="Refresh the list"
            onClick={() => void refresh()}
            disabled={refreshing}
            className={cn(refreshing && 'animate-spin')}
          >
            <RefreshCw size={14} aria-hidden />
          </IconButton>
        )
      }
    >
      {forges.isPending && <p className="text-[13px] text-faint">Loading…</p>}
      {forges.error &&
        (forges.error instanceof ApiError && forges.error.status === 403 ? (
          <NotAllowed need={`Adding repositories needs the owner role in ${org}.`} />
        ) : (
          <ErrorPanel error={forges.error} />
        ))}
      {none && (
        <p className="text-[13px] text-secondary">
          No forge is connected to this server, so pushes start no runs. Connect{' '}
          <DocsLink page="github">GitHub</DocsLink>, <DocsLink page="gitlab">GitLab</DocsLink> or{' '}
          <DocsLink page="forgejo">Forgejo</DocsLink> in the server's settings.
        </p>
      )}
      {f && (
        <div className="space-y-6">
          {f.github && (
            <GitHubList
              org={org}
              github={f.github}
              fresh={fromGitHub}
              onRefresh={() => void refresh()}
            />
          )}
          {f.gitlab && (
            <WebhookForge
              name="GitLab"
              url={f.gitlab.url}
              webhookUrl={f.gitlab.webhook_url}
              events={f.gitlab.events}
              secret={secretText('gitlab', f.gitlab.auth)}
              heading={Boolean(f.github || f.forgejo)}
            />
          )}
          {f.forgejo && (
            <WebhookForge
              name="Forgejo"
              url={f.forgejo.url}
              webhookUrl={f.forgejo.webhook_url}
              events={f.forgejo.events}
              secret={secretText('forgejo')}
              heading={Boolean(f.github || f.gitlab)}
            />
          )}
        </div>
      )}
    </Dialog>
  )
}

function DocsLink({ page, children }: { page: string; children: string }) {
  return (
    <a href={`${docs}/${page}`} target="_blank" rel="noreferrer" className="underline">
      {children}
    </a>
  )
}

function GitHubList({
  org,
  github,
  fresh,
  onRefresh,
}: {
  org: string
  github: Schemas['GitHubForge']
  fresh: boolean
  /** Ask GitHub for the list again. */
  onRefresh: () => void
}) {
  const qc = useQueryClient()
  const query = githubRepositoriesQuery(org)
  // Back from GitHub, the first fetch asks GitHub again; later ones, such
  // as after a project event, take the list the server keeps.
  const freshOnce = useRef(fresh)
  const repos = useQuery({
    ...query,
    queryFn: () => {
      const refresh = freshOnce.current
      freshOnce.current = false
      return listGitHubRepositories(org, refresh)
    },
    ...(fresh && { staleTime: 0 }),
  })
  // "Choose repositories on GitHub" opens another tab: coming back to this
  // one, the list is asked for again.
  const away = useRef(false)
  useEffect(() => {
    const back = () => {
      if (!away.current) return
      away.current = false
      onRefresh()
    }
    window.addEventListener('focus', back)
    return () => window.removeEventListener('focus', back)
  }, [onRefresh])
  const [isPublic, setPublic] = useState(false)
  const add = useMutation({
    mutationFn: (r: Schemas['GitHubRepository']) =>
      call(
        api.POST('/api/v1/orgs/{org}/projects', {
          params: { path: { org } },
          body: { repo_url: r.url, public: isPublic },
        }),
      ),
    onSuccess: (added, r) => {
      // Shown as a project at once; the event stream refetches both lists.
      qc.setQueryData(query.queryKey, (d) =>
        d
          ? {
              ...d,
              repositories: d.repositories.map((x) =>
                x.id === r.id ? { ...x, project: added.project.name } : x,
              ),
            }
          : d,
      )
      void qc.invalidateQueries({ queryKey: projectsQuery(org).queryKey })
    },
  })
  const shown = repos.data ? listed(repos.data.repositories) : []
  return (
    <section aria-label="GitHub" className="space-y-3">
      {repos.isPending && <p className="text-[13px] text-faint">Asking GitHub…</p>}
      {repos.error && <ErrorPanel error={repos.error} />}
      {repos.data &&
        (shown.length === 0 ? (
          <p className="text-[13px] text-secondary">The GitHub App can't see any repositories.</p>
        ) : (
          <ul className="divide-y divide-subtle rounded-lg border border-subtle">
            {shown.map((r) => (
              <li key={r.id} className="flex min-h-11 items-center gap-2 px-3 py-1.5 text-[13px]">
                <span className="min-w-0 truncate font-mono">{r.full_name}</span>
                {r.private && (
                  <span className="shrink-0 rounded-full border border-subtle px-2 text-[11px] text-faint">
                    private
                  </span>
                )}
                <span className="ml-auto shrink-0">
                  {r.project ? (
                    <Link
                      to="/$org/$project"
                      params={{ org, project: r.project }}
                      className="text-secondary hover:text-primary hover:underline"
                    >
                      Project {r.project}
                    </Link>
                  ) : (
                    <Button
                      onClick={() => add.mutate(r)}
                      disabled={add.isPending}
                      aria-label={`Add ${r.full_name}`}
                    >
                      {add.isPending && add.variables?.id === r.id ? 'Adding…' : 'Add'}
                    </Button>
                  )}
                </span>
              </li>
            ))}
          </ul>
        ))}
      {repos.data?.failed?.length ? (
        <p className="text-[13px] text-secondary">{failedText(repos.data.failed)}</p>
      ) : null}
      {add.error && <ErrorPanel error={add.error} title="Not added" />}
      <label className="flex items-center gap-2 text-[13px]">
        <input
          type="checkbox"
          checked={isPublic}
          onChange={(e) => setPublic(e.target.checked)}
          className="size-4 accent-accent"
        />
        Public: anyone can read its runs and logs
      </label>
      {github.install_url ? (
        <p className="text-[13px] text-secondary">
          Not listed?{' '}
          <a
            href={github.install_url}
            target="_blank"
            rel="noreferrer"
            onClick={() => {
              away.current = true
            }}
            className="inline-flex items-center gap-1 underline"
          >
            Choose repositories on GitHub <ExternalLink size={12} aria-hidden />
          </a>
        </p>
      ) : (
        <p className="text-[13px] text-secondary">
          Not listed? Add it to the GitHub App's repositories in the App's installation settings on
          GitHub.{github.note && ` ${github.note}.`}
        </p>
      )}
    </section>
  )
}

function WebhookForge({
  name,
  url,
  webhookUrl,
  events,
  secret,
  heading,
}: {
  name: string
  url: string
  webhookUrl: string
  events: string[]
  secret: string
  /** Name the forge, beside another one. */
  heading: boolean
}) {
  return (
    <section aria-label={name} className="space-y-3 text-[13px]">
      {heading && <h3 className="font-medium">{name}</h3>}
      <p className="text-secondary">
        Add a webhook to the repository, or to its group or organization, on {name}:
      </p>
      <dl className="grid grid-cols-[auto_1fr] items-center gap-x-3 gap-y-1.5">
        <dt className="text-faint">URL</dt>
        <dd>
          <Copyable value={webhookUrl} />
        </dd>
        <dt className="text-faint">Events</dt>
        <dd>{eventsText(events)}</dd>
        <dt className="text-faint">Secret</dt>
        <dd className="text-secondary">{secret}</dd>
      </dl>
      <p className="text-secondary">
        Its project appears with its first push. To store its secrets before that, add it now:
      </p>
      <Copyable value={addCommand(url)} />
    </section>
  )
}

/** A value in monospace, with a copy button. */
function Copyable({ value }: { value: string }) {
  const [copied, setCopied] = useState(false)
  const copy = async () => {
    await navigator.clipboard.writeText(value)
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }
  return (
    <div className="flex items-center gap-1 rounded-md border border-subtle bg-raised py-0.5 pr-0.5 pl-2.5">
      <code className="min-w-0 flex-1 select-all break-all font-mono text-[12px]">{value}</code>
      <IconButton label={copied ? 'Copied' : 'Copy'} onClick={() => void copy()} className="size-7">
        {copied ? <Check size={13} aria-hidden /> : <Copy size={13} aria-hidden />}
      </IconButton>
    </div>
  )
}
