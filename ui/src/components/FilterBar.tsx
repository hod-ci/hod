// A run list's filters as the mockup's bar (design/ui.md, section 5): text
// (`/`), then chips for status, branch, trigger and "mine". The branch chip
// offers the branches the list shows, and "any but" for their prefixes,
// such as `renovate/*`.
import { ChevronDown, Search, X } from 'lucide-react'
import { type ReactElement, type Ref, useEffect, useRef, useState } from 'react'
import { cn } from '~/lib/cn'
import { type RunFilters, STATES, stateLabels, TRIGGERS, triggerLabels } from '~/lib/runFilters'
import { Kbd } from './Kbd'
import {
  Menu,
  MenuCheckboxItem,
  MenuItem,
  MenuLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
} from './Menu'

export function FilterBar({
  filters,
  onChange,
  branches,
  projects,
  inputRef,
  canMine,
}: {
  filters: RunFilters
  onChange: (f: RunFilters) => void
  /** Branch names to offer: those in the loaded runs. */
  branches: readonly string[]
  /** On org-wide lists, the projects to offer. */
  projects?: readonly string[]
  inputRef?: Ref<HTMLInputElement>
  /** Only a signed-in user has runs of their own. */
  canMine: boolean
}) {
  const [text, setText] = useState(filters.q ?? '')
  // The URL changes when typing pauses, not on every key.
  useEffect(() => setText(filters.q ?? ''), [filters.q])
  // The latest filters and callback, so a parent's re-render (a live
  // update) doesn't restart the pause.
  const latest = useRef({ filters, onChange })
  latest.current = { filters, onChange }
  useEffect(() => {
    if ((filters.q ?? '') === text.trim()) return
    const t = setTimeout(() => {
      const { filters, onChange } = latest.current
      onChange({ ...filters, q: text.trim() || undefined })
    }, 250)
    return () => clearTimeout(t)
  }, [text, filters.q])

  const set = (patch: Partial<RunFilters>) => onChange({ ...filters, ...patch })
  const prefixes = [
    ...new Set(branches.filter((b) => b.includes('/')).map((b) => `${b.split('/')[0]}/*`)),
  ]

  return (
    <div className="flex flex-wrap items-center gap-2">
      <label className="flex h-8 w-72 max-w-full items-center gap-2 rounded-md border border-subtle bg-surface px-2.5 focus-within:border-strong">
        <Search size={14} aria-hidden className="shrink-0 text-faint" />
        <input
          ref={inputRef}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Escape') (e.target as HTMLInputElement).blur()
          }}
          placeholder="Filter by title, branch or commit"
          aria-label="Filter runs"
          className="min-w-0 flex-1 bg-transparent text-[13px] placeholder:text-faint focus:outline-none"
        />
        <Kbd>/</Kbd>
      </label>

      {projects && (
        <Chip
          label="Project"
          value={filters.project}
          onClear={() => set({ project: undefined })}
          menu={
            <MenuRadioGroup
              value={filters.project ?? ''}
              onChange={(p) => set({ project: p || undefined })}
            >
              <MenuRadioItem value="">Any</MenuRadioItem>
              {projects.map((p) => (
                <MenuRadioItem key={p} value={p}>
                  {p}
                </MenuRadioItem>
              ))}
            </MenuRadioGroup>
          }
        />
      )}

      <Chip
        label="Status"
        value={filters.status?.map((s) => stateLabels[s]).join(', ')}
        onClear={() => set({ status: undefined })}
        menu={STATES.map((s) => (
          <MenuCheckboxItem
            key={s}
            checked={filters.status?.includes(s) ?? false}
            onChange={(on) => {
              const now = new Set(filters.status ?? [])
              if (on) now.add(s)
              else now.delete(s)
              set({ status: now.size ? STATES.filter((x) => now.has(x)) : undefined })
            }}
          >
            {stateLabels[s]}
          </MenuCheckboxItem>
        ))}
      />

      <Chip
        label="Branch"
        value={filters.branch ?? (filters.not ? `any but ${filters.not}` : undefined)}
        onClear={() => set({ branch: undefined, not: undefined })}
        menu={
          <>
            {branches.length === 0 && prefixes.length === 0 && (
              <MenuLabel>No branches in this list</MenuLabel>
            )}
            {branches.slice(0, 12).map((b) => (
              <MenuItem key={b} onClick={() => set({ branch: b, not: undefined })}>
                <span className="font-mono">{b}</span>
              </MenuItem>
            ))}
            {prefixes.length > 0 && <MenuSeparator />}
            {prefixes.map((p) => (
              <MenuItem key={p} onClick={() => set({ not: p, branch: undefined })}>
                Any but <span className="font-mono">{p}</span>
              </MenuItem>
            ))}
          </>
        }
      />

      <Chip
        label="Trigger"
        value={filters.trigger ? triggerLabels[filters.trigger] : undefined}
        onClear={() => set({ trigger: undefined })}
        menu={
          <MenuRadioGroup
            value={filters.trigger ?? ''}
            onChange={(t) =>
              set({
                trigger: (TRIGGERS as readonly string[]).includes(t) ? (t as never) : undefined,
              })
            }
          >
            <MenuRadioItem value="">Any</MenuRadioItem>
            {TRIGGERS.map((t) => (
              <MenuRadioItem key={t} value={t}>
                {triggerLabels[t]}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        }
      />

      {canMine && (
        <button
          type="button"
          aria-pressed={filters.mine ?? false}
          onClick={() => set({ mine: filters.mine ? undefined : true })}
          className={cn(
            'h-8 rounded-full border px-3 text-[12.5px] transition-colors',
            filters.mine
              ? 'border-accent/50 bg-accent/10 text-primary'
              : 'border-subtle text-secondary hover:border-strong hover:text-primary',
          )}
        >
          Mine
        </button>
      )}
    </div>
  )
}

/** A filter chip: its name, then its value and a clear button once set. */
function Chip({
  label,
  value,
  onClear,
  menu,
}: {
  label: string
  value: string | undefined
  onClear: () => void
  menu: ReactElement | ReactElement[]
}) {
  const active = Boolean(value)
  return (
    <span
      className={cn(
        'inline-flex h-8 items-center rounded-full border text-[12.5px] transition-colors',
        active ? 'border-accent/50 bg-accent/10' : 'border-subtle hover:border-strong',
      )}
    >
      <Menu
        align="start"
        trigger={
          <button
            type="button"
            className={cn(
              'flex h-full items-center gap-1.5 rounded-full pl-3 outline-none',
              active ? 'pr-1 text-primary' : 'pr-2.5 text-secondary hover:text-primary',
            )}
          >
            {label}
            {active ? (
              <span className="max-w-48 truncate text-accent">{value}</span>
            ) : (
              <ChevronDown size={13} aria-hidden />
            )}
          </button>
        }
      >
        {menu}
      </Menu>
      {active && (
        <button
          type="button"
          aria-label={`Clear ${label.toLowerCase()} filter`}
          onClick={onClear}
          className="grid size-7 place-items-center rounded-full text-faint hover:text-primary"
        >
          <X size={13} aria-hidden />
        </button>
      )}
    </span>
  )
}
