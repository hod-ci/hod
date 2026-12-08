// ⌘K (design/ui.md, section 5): one box to find a run, a failed job or a
// project, and to do things. Opens from ⌘K or Ctrl+K anywhere in an org,
// or from the top bar's search box. Scoped to the current project until ⌫
// removes the scope.
import { Dialog as Base } from '@base-ui/react/dialog'
import { keepPreviousData, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate, useParams } from '@tanstack/react-router'
import { Search, X } from 'lucide-react'
import {
  createContext,
  type ReactNode,
  useContext,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from 'react'
import { useOrgRole, useProjectRoles, useSession } from '~/api/access'
import { rerun, runPipeline } from '~/api/actions'
import { api, call } from '~/api/client'
import { projectsQuery, runQuery } from '~/api/queries'
import { Kbd } from '~/components/Kbd'
import { StatusIcon } from '~/components/StatusBadge'
import { hasOrgRole, hasProjectRole } from '~/lib/access'
import { cn } from '~/lib/cn'
import { setTheme } from '~/lib/theme'
import {
  type Action,
  type Item,
  loadRecent,
  matchActions,
  parseQuery,
  recentItems,
  remember,
  resultItems,
} from './items'

const Open = createContext<() => void>(() => {})

/** Opens the palette. */
export const useOpenPalette = () => useContext(Open)

export function PaletteProvider({ org, children }: { org: string; children: ReactNode }) {
  const [open, setOpen] = useState(false)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setOpen((o) => !o)
      }
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [])
  return (
    <Open.Provider value={() => setOpen(true)}>
      {children}
      <Base.Root open={open} onOpenChange={setOpen}>
        <Base.Portal>
          <Base.Backdrop className="fixed inset-0 z-40 bg-black/50 backdrop-blur-[1px]" />
          <Base.Popup
            aria-label="Search and actions"
            className="fixed top-[12vh] left-1/2 z-50 w-[min(40rem,calc(100vw-2rem))] -translate-x-1/2 overflow-hidden rounded-xl border border-strong bg-surface shadow-2xl shadow-black/40"
          >
            {open && <Palette org={org} close={() => setOpen(false)} />}
          </Base.Popup>
        </Base.Portal>
      </Base.Root>
    </Open.Provider>
  )
}

function Palette({ org, close }: { org: string; close: () => void }) {
  const navigate = useNavigate()
  const qc = useQueryClient()
  const params = useParams({ strict: false }) as { project?: string; number?: number }
  const [scope, setScope] = useState(params.project)
  const [raw, setRaw] = useState('')
  const [debounced, setDebounced] = useState('')
  const [active, setActive] = useState(0)
  const [error, setError] = useState<string>()
  const listId = useId()
  const listRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const t = setTimeout(() => setDebounced(raw), 150)
    return () => clearTimeout(t)
  }, [raw])
  const { actionsOnly, text } = parseQuery(raw)
  const searchText = parseQuery(debounced)
  const search = useQuery({
    queryKey: ['orgs', org, 'search', scope ?? '', searchText.text],
    queryFn: () =>
      call(
        api.GET('/api/v1/orgs/{org}/search', {
          params: {
            path: { org },
            query: { q: searchText.text, limit: 6, ...(scope ? { project: scope } : {}) },
          },
        }),
      ),
    enabled: !searchText.actionsOnly && searchText.text !== '',
    placeholderData: keepPreviousData,
    staleTime: 10_000,
  })

  const projects = useQuery(projectsQuery(org)).data?.projects ?? []
  const project = projects.find((p) => p.name === scope)
  const runHere =
    params.project && params.number
      ? qc.getQueryData(runQuery(org, params.project, params.number).queryKey)
      : undefined

  // Actions the caller can't take aren't offered (design/auth.md, phase A4).
  const roles = useProjectRoles(org)
  const owner = hasOrgRole(useOrgRole(org), 'owner')
  const { signedOut } = useSession()
  const mayRun = (p: string | undefined) => p !== undefined && hasProjectRole(roles.get(p), 'run')
  const runHereAllowed = mayRun(runHere?.project)
  const projectAllowed = mayRun(project?.name)

  const actions = useMemo<Action[]>(() => {
    const go = (to: string) => () => void navigate({ to })
    const list: Action[] = []
    if (runHere?.status === 'ended' && runHere.result === 'failure' && runHereAllowed) {
      list.push({
        id: 'rerun',
        label: `Rerun failed jobs of #${runHere.number}`,
        kbd: 'R',
        act: () =>
          rerun(org, runHere.project, runHere.number).then(() =>
            qc.invalidateQueries({ queryKey: ['orgs', org] }),
          ),
      })
    }
    if (project && projectAllowed) {
      list.push({
        id: 'pipeline',
        label: `Run pipeline on ${project.default_branch}`,
        detail: project.name,
        kbd: 'N',
        act: () =>
          runPipeline(org, project.name, project.default_branch).then((run) =>
            navigate({
              to: '/$org/$project/runs/$number',
              params: { org, project: run.project, number: run.number },
            }),
          ),
      })
    }
    if (project) {
      list.push({
        id: 'project',
        label: `Go to ${project.name}`,
        act: go(`/${org}/${project.name}`),
      })
    }
    list.push(
      { id: 'home', label: `Go to ${org}`, act: go(`/${org}`) },
      { id: 'runs', label: 'All runs', act: go(`/${org}/runs`) },
      ...(owner
        ? [
            {
              id: 'add',
              label: 'Add repository',
              act: () => void navigate({ to: '/$org', params: { org }, search: { add: '' } }),
            },
          ]
        : []),
      {
        id: 'failed',
        label: 'Failed runs',
        act: () =>
          void navigate({ to: '/$org/runs', params: { org }, search: { status: ['failed'] } }),
      },
      { id: 'dark', label: 'Use the dark theme', act: () => setTheme('dark') },
      { id: 'light', label: 'Use the light theme', act: () => setTheme('light') },
      { id: 'system', label: "Use the system's theme", act: () => setTheme('system') },
    )
    if (!signedOut) {
      list.push({
        id: 'signout',
        label: 'Sign out',
        act: async () => {
          await api.DELETE('/api/v1/sessions/current')
          qc.clear()
          await navigate({ to: '/login' })
        },
      })
    }
    return list
  }, [org, project, runHere, navigate, qc, runHereAllowed, projectAllowed, signedOut, owner])

  const items: Item[] = useMemo(() => {
    if (actionsOnly) return matchActions(actions, text)
    if (text === '')
      return [...recentItems(loadRecent(org)), ...matchActions(actions, '').slice(0, 4)]
    const found = search.data ? resultItems(org, search.data) : []
    return [...found, ...matchActions(actions, text)]
  }, [actionsOnly, text, actions, org, search.data])

  // The highlighted item, kept inside the list as it changes.
  const current = Math.max(0, Math.min(active, items.length - 1))
  useEffect(() => {
    listRef.current
      ?.querySelector(`[data-index="${current}"]`)
      ?.scrollIntoView({ block: 'nearest' })
  }, [current])

  const choose = async (item: Item | undefined, newTab: boolean) => {
    if (!item) return
    setError(undefined)
    if (item.href) {
      remember(org, item)
      if (newTab) window.open(item.href, '_blank', 'noopener')
      else {
        close()
        await navigate({ to: item.href })
      }
      return
    }
    try {
      await item.act?.()
      close()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    }
  }

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'ArrowDown') {
      e.preventDefault()
      setActive(Math.min(items.length - 1, current + 1))
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setActive(Math.max(0, current - 1))
    } else if (e.key === 'Enter') {
      e.preventDefault()
      void choose(items[current], e.metaKey || e.ctrlKey)
    } else if (e.key === 'Backspace' && raw === '' && scope) {
      e.preventDefault()
      setScope(undefined)
    }
  }

  let lastSection = ''
  return (
    <div>
      <div className="flex items-center gap-2 border-subtle border-b px-4">
        <Search size={16} aria-hidden className="shrink-0 text-faint" />
        {scope && (
          <span className="inline-flex shrink-0 items-center gap-1 rounded-md bg-raised px-2 py-0.5 text-[12px] text-secondary">
            {scope}
            <button
              type="button"
              aria-label={`Search all of ${org}`}
              onClick={() => setScope(undefined)}
              className="text-faint hover:text-primary"
            >
              <X size={12} aria-hidden />
            </button>
          </span>
        )}
        <input
          // biome-ignore lint/a11y/noAutofocus: the palette exists to be typed into
          autoFocus
          value={raw}
          onChange={(e) => {
            setRaw(e.target.value)
            setActive(0)
          }}
          onKeyDown={onKeyDown}
          role="combobox"
          aria-expanded="true"
          aria-controls={listId}
          aria-activedescendant={items[current] ? `${listId}-${current}` : undefined}
          aria-label="Search runs, jobs and projects, or > for actions"
          placeholder={
            scope
              ? `Search ${scope}… or > for actions`
              : 'Search runs, jobs, projects… or > for actions'
          }
          className="h-12 min-w-0 flex-1 bg-transparent text-[14px] placeholder:text-faint focus:outline-none"
        />
        <Kbd>esc</Kbd>
      </div>
      <div
        ref={listRef}
        id={listId}
        role="listbox"
        aria-label="Results"
        className="max-h-[50vh] overflow-y-auto py-1.5"
      >
        {items.length === 0 && (
          <p className="px-4 py-6 text-center text-[13px] text-faint">
            {search.isFetching ? 'Searching…' : text ? 'Nothing matches' : 'Type to search'}
          </p>
        )}
        {items.map((item, i) => {
          const header = item.section !== lastSection
          lastSection = item.section
          return (
            <div key={item.id}>
              {header && (
                <div className="px-4 pt-2 pb-1 text-[11px] text-faint uppercase tracking-wide">
                  {item.section}
                </div>
              )}
              <div
                id={`${listId}-${i}`}
                data-index={i}
                role="option"
                aria-selected={i === current}
                tabIndex={-1}
                onMouseMove={() => setActive(i)}
                onClick={(e) => void choose(item, e.metaKey || e.ctrlKey)}
                onKeyDown={() => {}}
                className={cn(
                  'mx-1.5 flex h-10 cursor-default items-center gap-3 rounded-md px-2.5 text-[13px]',
                  i === current && 'bg-hover',
                )}
              >
                <span className="grid size-4 shrink-0 place-items-center text-faint">
                  {item.look ? (
                    <StatusIcon look={item.look} size={14} />
                  ) : item.section === 'Actions' ? (
                    '›'
                  ) : (
                    '·'
                  )}
                </span>
                <span className="min-w-0 truncate text-primary">{item.label}</span>
                {item.detail && (
                  <span className="ml-auto min-w-0 shrink truncate pl-3 text-[12px] text-faint">
                    {item.detail}
                  </span>
                )}
                {item.kbd && <Kbd>{item.kbd}</Kbd>}
              </div>
            </div>
          )
        })}
      </div>
      {error && (
        <p className="border-subtle border-t px-4 py-2 text-[12.5px] text-failed">{error}</p>
      )}
      <div className="flex items-center gap-4 border-subtle border-t px-4 py-2 text-[11.5px] text-faint">
        <span>
          <Kbd>↑</Kbd> <Kbd>↓</Kbd> move
        </span>
        <span>
          <Kbd>↵</Kbd> open
        </span>
        <span>
          <Kbd>⌘↵</Kbd> new tab
        </span>
        {scope && (
          <span>
            <Kbd>⌫</Kbd> remove scope
          </span>
        )}
        <span className="ml-auto">
          <Kbd>&gt;</Kbd> for actions only
        </span>
      </div>
    </div>
  )
}
