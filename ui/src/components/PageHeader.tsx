// What kind of page this is (design/ui.md, section 5): a marker and a chip
// beside the page's name, so an org and a project never look alike, and the
// tabs of the level you're on.
import { Link, type LinkProps } from '@tanstack/react-router'
import { FolderGit2 } from 'lucide-react'
import type { ReactNode } from 'react'

export type Kind = 'org' | 'project'

const kindLabel: Record<Kind, string> = { org: 'Organization', project: 'Project' }

/** The page's name as its heading, with the kind's marker before it and its chip after. */
export function PageTitle({ kind, name }: { kind: Kind; name: string }) {
  return (
    <div className="flex min-w-0 items-center gap-2.5">
      <KindMarker kind={kind} name={name} />
      <h1 className="truncate font-semibold text-[22px] tracking-tight">{name}</h1>
      <span className="shrink-0 rounded-full border border-subtle bg-raised px-2 py-0.5 text-[11px] text-secondary">
        {kindLabel[kind]}
      </span>
    </div>
  )
}

/** An org's initial on the accent, or a project's repository icon on a raised square. */
function KindMarker({ kind, name }: { kind: Kind; name: string }) {
  if (kind === 'org')
    return (
      <span
        aria-hidden
        className="flex size-7 shrink-0 items-center justify-center rounded-md bg-accent font-semibold text-[14px] text-on"
      >
        {name.charAt(0).toUpperCase()}
      </span>
    )
  return (
    <span
      aria-hidden
      className="flex size-7 shrink-0 items-center justify-center rounded-md border border-subtle bg-raised text-secondary"
    >
      <FolderGit2 size={16} />
    </span>
  )
}

export type Tab = {
  label: string
  /** Shown after the label in mono, such as a count. */
  extra?: ReactNode
  link: LinkProps
  /** Active only on this exact path, not below it. */
  exact?: boolean
}

/** A level's sections; the current one is underlined in the accent. */
export function Tabs({ tabs }: { tabs: Tab[] }) {
  return (
    <nav aria-label="Sections" className="flex gap-5 border-subtle border-b text-[13px]">
      {tabs.map((t) => (
        <Link
          key={t.label}
          {...t.link}
          activeOptions={{ exact: t.exact ?? false, includeSearch: false }}
          className="-mb-px flex items-center gap-1.5 border-transparent border-b-2 pb-2.5 text-secondary hover:text-primary"
          activeProps={{ className: 'border-accent! font-medium text-primary' }}
        >
          {t.label}
          {t.extra != null && <span className="font-mono text-[11px] text-faint">{t.extra}</span>}
        </Link>
      ))}
    </nav>
  )
}
