// The log viewer's frame (docs/design/logs.md, section 8): a toolbar over
// the log body, which is plain DOM driven by controller.ts. React draws
// only the toolbar and reacts to the controller's snapshot.
import { ArrowDown, Copy, ExternalLink, WrapText } from 'lucide-react'
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { ErrorPanel } from '~/components/Panels'
import { cn } from '~/lib/cn'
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
  const [ctl, setCtl] = useState<LogController | null>(null)
  useEffect(() => {
    if (!host.current) return
    const c = new LogController(host.current)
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

  const copy = async () => {
    const range = ctl?.rangeOfView()
    if (!ctl || !range) return
    await navigator.clipboard.writeText(await ctl.text(range[0], range[1]))
  }

  return (
    <section
      aria-label="Log"
      className="flex min-h-[420px] min-w-0 flex-col overflow-hidden rounded-xl border border-subtle bg-surface"
    >
      <div className="flex h-11 shrink-0 items-center gap-2 border-subtle border-b px-3 text-[12px]">
        <h2 className="min-w-0 truncate font-mono text-[12.5px] text-primary">{title}</h2>
        <span className="text-faint">
          {snap.total ? `${snap.total.toLocaleString()} lines` : ''}
        </span>
        {!snap.complete && !snap.loading && (
          <span className="inline-flex items-center gap-1 text-running">
            <span aria-hidden className="size-1.5 animate-pulse rounded-full bg-running" />
            Live
          </span>
        )}
        <div className="ml-auto flex items-center gap-1">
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
      {snap.error != null && (
        <div className="p-3">
          <ErrorPanel error={snap.error} title="The log couldn't be read" />
        </div>
      )}
      <div className="relative min-h-0 flex-1">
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
