// The log viewer's frame (docs/design/logs.md, section 8): a toolbar over
// the log body, which is plain DOM driven by controller.ts, and the
// minimap beside it. React draws only the toolbar and the find bar, from
// the controller's snapshot.
import {
  ArrowDown,
  ChevronDown,
  ChevronUp,
  CircleX,
  Copy,
  ExternalLink,
  Search,
  WrapText,
  X,
} from 'lucide-react'
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { ErrorPanel } from '~/components/Panels'
import { cn } from '~/lib/cn'
import { typing } from '~/run/JobsPanel'
import type { Stamps } from './body'
import { LogController, type Opening, parseLines, type Snapshot } from './controller'
import type { LogSource } from './store'

/** Where the steps panel asked the log to go; `nonce` repeats a request. */
export interface LogFocus {
  step: number | null
  nonce: number
}

const idle: Snapshot = {
  version: 0,
  total: 0,
  complete: false,
  loading: true,
  error: null,
  wrap: true,
  stamps: 'off',
  following: false,
  unseen: 0,
  selected: null,
  ended: null,
  errors: 0,
  find: { q: '', hits: 0, more: false, index: -1, busy: false, error: null },
}

export function LogView({
  src,
  title,
  failed,
  failedStep,
  t0,
  focus,
  raw,
  onEnd,
}: {
  src: LogSource
  title: string
  failed: boolean
  failedStep: number | null
  /** When the attempt started (Unix ms), for elapsed times. */
  t0: number
  focus: LogFocus | null
  /** The raw bytes' URL. */
  raw: string
  /** The attempt ended while the log was followed. */
  onEnd?: () => void
}) {
  const host = useRef<HTMLDivElement>(null)
  const map = useRef<HTMLDivElement>(null)
  const section = useRef<HTMLElement>(null)
  const [ctl, setCtl] = useState<LogController | null>(null)
  useEffect(() => {
    if (!host.current || !map.current) return
    const c = new LogController(host.current)
    c.attachMinimap(map.current)
    setCtl(c)
    return () => c.destroy()
  }, [])
  const snap = useSyncExternalStore(ctl?.subscribe ?? noop, ctl?.snapshot ?? (() => idle))

  // A new log (job, service or attempt): open it where it matters.
  const key = `${src.base}?${src.attempt ?? ''}`
  // biome-ignore lint/correctness/useExhaustiveDependencies: reopen only for another log
  useEffect(() => {
    if (!ctl) return
    const opening: Opening = { lines: parseLines(window.location.hash), failed, failedStep }
    void ctl.open(src, opening, t0)
    setFinding(false)
  }, [ctl, key])

  useEffect(() => {
    if (ctl && focus) ctl.goToStep(focus.step)
  }, [ctl, focus])

  useEffect(() => {
    if (!ctl) return
    ctl.onEnd = () => onEnd?.()
    return () => {
      ctl.onEnd = null
    }
  }, [ctl, onEnd])

  // Find: Ctrl-F (⌘F) searches the whole log on the server, since the
  // browser's find sees only the rows on screen. Pressed again in the
  // find box, it's the browser's.
  const [finding, setFinding] = useState(false)
  const [q, setQ] = useState('')
  const [regex, setRegex] = useState(false)
  const [matchCase, setMatchCase] = useState(false)
  const input = useRef<HTMLInputElement>(null)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'f') {
        if (document.activeElement === input.current) return
        e.preventDefault()
        setFinding(true)
        requestAnimationFrame(() => input.current?.select())
        return
      }
      if (typing(e) || !ctl) return
      if (e.key === 'e' || e.key === 'E') {
        e.preventDefault()
        void ctl.nextError(e.shiftKey ? -1 : 1)
      }
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [ctl])
  useEffect(() => {
    if (!ctl) return
    const t = setTimeout(() => void ctl.search(finding ? q : '', regex, matchCase), 200)
    return () => clearTimeout(t)
  }, [ctl, q, regex, matchCase, finding])

  const copy = async () => {
    const range = ctl?.rangeOfView()
    if (!ctl || !range) return
    await navigator.clipboard.writeText(await ctl.text(range[0], range[1]))
  }

  const f = snap.find
  return (
    <section
      ref={section}
      aria-label="Log"
      className="flex min-h-[320px] min-w-0 flex-col overflow-hidden rounded-xl border border-subtle bg-surface"
    >
      <div className="flex h-11 shrink-0 items-center gap-2 border-subtle border-b px-3 text-[12px]">
        <h2 className="min-w-0 truncate font-mono text-[12.5px] text-primary">{title}</h2>
        <span className="shrink-0 text-faint">
          {snap.total ? `${snap.total.toLocaleString()} lines` : ''}
        </span>
        {!snap.complete && !snap.loading && snap.error == null && (
          <span className="inline-flex shrink-0 items-center gap-1 text-running">
            <span aria-hidden className="size-1.5 animate-pulse rounded-full bg-running" />
            Live
          </span>
        )}
        <div className="ml-auto flex shrink-0 items-center gap-1">
          {snap.errors > 0 && (
            <span className="inline-flex items-center rounded-md border border-failed/40 text-failed">
              <button
                type="button"
                title="Next error (e)"
                onClick={() => void ctl?.nextError(1)}
                className="inline-flex h-7 items-center gap-1 px-2 hover:bg-failed-bg"
              >
                <CircleX size={13} aria-hidden />
                {snap.errors.toLocaleString()} {snap.errors === 1 ? 'error' : 'errors'}
              </button>
              <IconTool label="Previous error (Shift+E)" onClick={() => void ctl?.nextError(-1)}>
                <ChevronUp size={13} aria-hidden />
              </IconTool>
            </span>
          )}
          <ToolButton
            pressed={finding}
            onClick={() => {
              setFinding(!finding)
              if (!finding) requestAnimationFrame(() => input.current?.focus())
            }}
            label="Find in the whole log (Ctrl+F)"
          >
            <Search size={13} aria-hidden />
            Find
          </ToolButton>
          <select
            aria-label="Timestamps"
            value={snap.stamps}
            onChange={(e) => ctl?.setStamps(e.target.value as Stamps)}
            className="h-7 rounded-md border border-subtle bg-surface px-1.5 text-secondary hover:text-primary"
          >
            <option value="off">No times</option>
            <option value="time">Time of day</option>
            <option value="elapsed">Since start</option>
          </select>
          <ToolButton
            pressed={snap.wrap}
            onClick={() => ctl?.setWrap(!snap.wrap)}
            label="Wrap lines"
          >
            <WrapText size={13} aria-hidden />
            Wrap
          </ToolButton>
          <ToolButton onClick={() => void copy()} label="Copy this step's text">
            <Copy size={13} aria-hidden />
            Copy step
          </ToolButton>
          <a
            href={raw}
            target="_blank"
            rel="noreferrer"
            className="inline-flex h-7 items-center gap-1 rounded-md px-2 text-secondary hover:bg-hover hover:text-primary"
          >
            Raw
            <ExternalLink size={12} aria-hidden />
          </a>
        </div>
      </div>
      {finding && (
        <search className="flex h-10 shrink-0 items-center gap-2 border-subtle border-b bg-raised px-3 text-[12px]">
          <Search size={13} aria-hidden className="text-faint" />
          <input
            ref={input}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                ctl?.nextHit(e.shiftKey ? -1 : 1)
              } else if (e.key === 'Escape') {
                e.preventDefault()
                setFinding(false)
              }
            }}
            placeholder="Find in the whole log"
            aria-label="Find in the whole log"
            aria-invalid={f.error != null}
            className="h-7 min-w-0 flex-1 rounded-md border border-subtle bg-surface px-2 font-mono text-[12px] text-primary outline-none focus:border-strong"
          />
          <ToolButton pressed={regex} onClick={() => setRegex(!regex)} label="Regular expression">
            .*
          </ToolButton>
          <ToolButton
            pressed={matchCase}
            onClick={() => setMatchCase(!matchCase)}
            label="Match case"
          >
            Aa
          </ToolButton>
          <span
            aria-live="polite"
            className={cn('w-28 text-right', f.error ? 'text-failed' : 'text-secondary')}
          >
            {f.error
              ? f.error.split('\n')[0]
              : f.busy
                ? 'Searching…'
                : f.q
                  ? f.hits
                    ? `${f.index + 1} of ${f.hits.toLocaleString()}${f.more ? '+' : ''}`
                    : 'No matches'
                  : ''}
          </span>
          <IconTool label="Previous match (Shift+Enter)" onClick={() => ctl?.nextHit(-1)}>
            <ChevronUp size={14} aria-hidden />
          </IconTool>
          <IconTool label="Next match (Enter)" onClick={() => ctl?.nextHit(1)}>
            <ChevronDown size={14} aria-hidden />
          </IconTool>
          <IconTool label="Close (Escape)" onClick={() => setFinding(false)}>
            <X size={14} aria-hidden />
          </IconTool>
        </search>
      )}
      {snap.error != null && (
        <div className="p-3">
          <ErrorPanel error={snap.error} title="The log couldn't be read" />
        </div>
      )}
      <div className="relative flex min-h-0 flex-1">
        <div className="relative min-w-0 flex-1">
          <div ref={host} className="absolute inset-0" />
          {snap.loading && (
            <p className="absolute top-3 left-4 text-[12px] text-faint">Loading the log…</p>
          )}
          {!snap.loading && snap.total === 0 && snap.complete && (
            <p className="absolute top-3 left-4 text-[12px] text-faint">Nothing was printed.</p>
          )}
          {!snap.complete && !snap.following && !snap.loading && (
            <button
              type="button"
              onClick={() => ctl?.follow()}
              className="absolute right-6 bottom-4 inline-flex h-8 items-center gap-1.5 rounded-full border border-running/40 bg-running-bg px-3 text-[12px] text-running shadow"
            >
              <ArrowDown size={13} aria-hidden />
              {snap.unseen > 0
                ? `${snap.unseen.toLocaleString()} new ${snap.unseen === 1 ? 'line' : 'lines'}`
                : 'Follow the end'}
            </button>
          )}
        </div>
        <div ref={map} className="w-3.5 shrink-0 border-subtle border-l" />
      </div>
      <p aria-live="polite" className="sr-only">
        {snap.ended ? `The job ended${snap.ended.result ? `: ${snap.ended.result}` : ''}.` : ''}
      </p>
    </section>
  )
}

const noop = () => () => {}

function ToolButton({
  pressed,
  onClick,
  label,
  children,
}: {
  pressed?: boolean
  onClick: () => void
  label: string
  children: React.ReactNode
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={label}
      aria-label={typeof children === 'string' ? label : undefined}
      aria-pressed={pressed}
      className={cn(
        'inline-flex h-7 items-center gap-1 rounded-md px-2 text-secondary hover:bg-hover hover:text-primary',
        pressed && 'bg-raised text-primary',
      )}
    >
      {children}
    </button>
  )
}

function IconTool({
  label,
  onClick,
  children,
}: {
  label: string
  onClick: () => void
  children: React.ReactNode
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={label}
      aria-label={label}
      className="inline-grid size-7 place-items-center rounded-md text-secondary hover:bg-hover hover:text-primary"
    >
      {children}
    </button>
  )
}
