// The frame around every signed-in page: the top bar (the Kiln mark, then
// where you are: org / project / run; the stream's state, the account
// menu), the page, and the footer the AGPL asks for (design/ui.md,
// section 1).
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate, useRouterState } from '@tanstack/react-router'
import { CircleUser, LogIn, LogOut, Search, Settings2, ShieldCheck } from 'lucide-react'
import { type ReactNode, useState } from 'react'
import { useSession } from '~/api/access'
import { api } from '~/api/client'
import { serverQuery } from '~/api/queries'
import { getTheme, setTheme, type Theme } from '~/lib/theme'
import { useOpenPalette } from '~/palette/Palette'
import { Button, IconButton } from './Button'
import { Kbd } from './Kbd'
import { KilnMark } from './KilnMark'
import { Menu, MenuItem, MenuLabel, MenuRadioGroup, MenuRadioItem, MenuSeparator } from './Menu'

export function AppShell({
  org,
  project,
  run,
  live,
  children,
}: {
  org: string
  project?: string
  /** A run page's run number: the page takes the whole width. */
  run?: number
  live: boolean
  children: ReactNode
}) {
  return (
    <div className="flex min-h-full flex-col">
      <header className="sticky top-0 z-30 flex h-12 items-center gap-3 border-subtle border-b bg-base/90 px-4 backdrop-blur">
        <Link
          to="/$org"
          params={{ org }}
          className="flex items-center"
          aria-label={`Kiln: ${org} overview`}
        >
          <KilnMark className="size-6" />
        </Link>
        <nav aria-label="Breadcrumbs" className="flex min-w-0 items-center gap-1.5 text-[13px]">
          <Link
            to="/$org"
            params={{ org }}
            className="truncate text-secondary hover:text-primary"
            activeOptions={{ exact: true }}
            activeProps={{ className: 'text-primary', 'aria-current': 'page' }}
          >
            {org}
          </Link>
          {project && (
            <>
              <span className="text-faint">/</span>
              <Link
                to="/$org/$project"
                params={{ org, project }}
                className={
                  run ? 'truncate text-secondary hover:text-primary' : 'truncate text-primary'
                }
                aria-current={run ? undefined : 'page'}
              >
                {project}
              </Link>
            </>
          )}
          {project && run && (
            <>
              <span className="text-faint">/</span>
              <Link
                to="/$org/$project/runs/$number"
                params={{ org, project, number: run }}
                className="font-mono text-primary"
                aria-current="page"
              >
                #{run}
              </Link>
            </>
          )}
        </nav>
        <div className="ml-auto flex items-center gap-3">
          <SearchBox />
          <LiveIndicator live={live} />
          <AccountMenu />
        </div>
      </header>
      <main
        className={
          run
            ? // A run page fits the window, as in the mockups; the log scrolls inside.
              'flex h-[calc(100dvh-3rem)] min-h-[600px] w-full flex-col overflow-hidden px-6 py-5'
            : 'mx-auto w-full max-w-6xl flex-1 px-4 py-6'
        }
      >
        {children}
      </main>
      <Footer />
    </div>
  )
}

/** The frame of pages outside any org: your account, the server's users. */
export function PlainShell({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="flex min-h-full flex-col">
      <header className="sticky top-0 z-30 flex h-12 items-center gap-3 border-subtle border-b bg-base/90 px-4 backdrop-blur">
        <Link to="/" className="flex items-center" aria-label="Kiln home">
          <KilnMark className="size-6" />
        </Link>
        <span className="text-[13px] text-primary" aria-current="page">
          {title}
        </span>
        <div className="ml-auto">
          <AccountMenu />
        </div>
      </header>
      <main className="mx-auto w-full max-w-5xl flex-1 space-y-5 px-4 py-6">{children}</main>
      <Footer />
    </div>
  )
}

/** The top bar's search box: it opens ⌘K. */
function SearchBox() {
  const open = useOpenPalette()
  return (
    <button
      type="button"
      onClick={open}
      className="hidden h-8 w-64 items-center gap-2 rounded-md border border-subtle bg-surface px-2.5 text-[13px] text-faint transition-colors hover:border-strong md:flex"
    >
      <Search size={14} aria-hidden />
      Search runs, jobs, projects…
      <span className="ml-auto">
        <Kbd>⌘K</Kbd>
      </span>
    </button>
  )
}

/** Whether changes show up by themselves: a dot and a word, never colour alone. */
function LiveIndicator({ live }: { live: boolean }) {
  return (
    <span
      className="flex items-center gap-1.5 text-[12px] text-secondary"
      title={live ? 'Changes show as they happen' : 'Reconnecting; the page refreshes once back'}
    >
      <span
        aria-hidden
        className={live ? 'size-1.5 rounded-full bg-passed' : 'size-1.5 rounded-full bg-faint'}
      />
      {live ? 'Live' : 'Reconnecting…'}
    </span>
  )
}

function AccountMenu() {
  const [theme, pick] = useState<Theme>(getTheme)
  const qc = useQueryClient()
  const navigate = useNavigate()
  const { session, signedOut } = useSession()
  const here = useRouterState({ select: (s) => s.location.href })
  if (signedOut) {
    // Reading a public project signed out.
    return (
      <Button
        icon={<LogIn size={14} aria-hidden />}
        onClick={() => void navigate({ to: '/login', search: { next: here } })}
      >
        Sign in
      </Button>
    )
  }
  const signOut = async () => {
    await api.DELETE('/api/v1/sessions/current')
    qc.clear()
    await navigate({ to: '/login' })
  }
  return (
    <Menu
      trigger={
        <IconButton label="Account">
          <CircleUser size={18} aria-hidden />
        </IconButton>
      }
    >
      {session?.user && <MenuLabel>{session.user.name}</MenuLabel>}
      {session?.user && (
        <MenuItem onClick={() => void navigate({ to: '/account' })}>
          <Settings2 size={14} aria-hidden />
          Your account
        </MenuItem>
      )}
      {session?.server_admin && (
        <MenuItem onClick={() => void navigate({ to: '/admin/users' })}>
          <ShieldCheck size={14} aria-hidden />
          Users
        </MenuItem>
      )}
      {session?.user && <MenuSeparator />}
      <MenuLabel>Theme</MenuLabel>
      <MenuRadioGroup<Theme>
        value={theme}
        onChange={(t) => {
          setTheme(t)
          pick(t)
        }}
      >
        <MenuRadioItem value="system">System</MenuRadioItem>
        <MenuRadioItem value="dark">Dark</MenuRadioItem>
        <MenuRadioItem value="light">Light</MenuRadioItem>
      </MenuRadioGroup>
      <MenuSeparator />
      <MenuItem onClick={() => void signOut()}>
        <LogOut size={14} aria-hidden />
        Sign out
      </MenuItem>
    </Menu>
  )
}

/** The server's version, its licence and where its source is (AGPL-3.0, section 13). */
export function Footer() {
  const { data } = useQuery(serverQuery)
  return (
    <footer className="border-subtle border-t py-3 text-[12px] text-faint">
      <div className="mx-auto flex max-w-6xl flex-wrap gap-x-4 gap-y-1 px-4">
        <span>Kiln {data?.version ?? ''}</span>
        <span>AGPL-3.0-only</span>
        {data?.source && (
          <a href={data.source} className="hover:text-secondary" rel="noreferrer">
            Source
          </a>
        )}
      </div>
    </footer>
  )
}
