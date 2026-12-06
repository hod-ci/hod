// The run's jobs as a graph on a dotted canvas (the mockups' top band):
// React Flow draws and pans it; layout.ts places it. Nodes are links to
// their job; a big matrix is one node that expands into a block.
import {
  Background,
  BaseEdge,
  type Edge,
  type EdgeProps,
  Handle,
  type Node,
  type NodeProps,
  Position,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
} from '@xyflow/react'
import '@xyflow/react/dist/base.css'
import { Link } from '@tanstack/react-router'
import { ChevronDown, ChevronRight, Maximize } from 'lucide-react'
import { createContext, use, useEffect, useState } from 'react'
import type { Schemas } from '~/api/client'
import { jobLook, type Look, StatusIcon, toneRank } from '~/components/StatusBadge'
import { useNow } from '~/lib/clock'
import { cn } from '~/lib/cn'
import { isLive, jobDetail } from '../jobs'
import {
  BLOCK_HEAD,
  blockGrid,
  blockHeight,
  blockWidth,
  GAP_Y,
  type GraphNode,
  layout,
  NODE_H,
  NODE_W,
  type Point,
  shape,
} from './layout'

type Run = Schemas['Run']
type Job = Schemas['Job']

interface Ctx {
  org: string
  run: Run
  selected: string | undefined
  now: number
  toggle: (key: string) => void
}
const GraphCtx = createContext<Ctx | null>(null)
const useCtx = () => use(GraphCtx) as Ctx

const lookOf = (j: Job) => jobLook(j.status, j.result, j.allowed)

/** The worst state among `jobs`, and a summary like "2 failed · 3 running". */
export function summarise(jobs: readonly Job[]): { look: Look; text: string } {
  const looks = jobs.map(lookOf)
  const worst = looks.reduce((a, b) => (toneRank[b.tone] < toneRank[a.tone] ? b : a))
  const counts = new Map<string, number>()
  for (const l of looks) counts.set(l.label, (counts.get(l.label) ?? 0) + 1)
  const text = [...counts]
    .sort((a, b) => b[1] - a[1])
    .map(([label, n]) => `${n} ${label.toLowerCase()}`)
    .join(' · ')
  return { look: worst, text }
}

/** Waiting, pending or skipped jobs are drawn dashed. */
const dashed = (j: Job) =>
  j.status === 'pending' ||
  j.status === 'waiting' ||
  j.status === 'queued' ||
  (j.status === 'ended' && (j.result === 'skipped' || j.result === 'cancelled'))

// The open job: a tone border, a 3px halo and a tinted fill, whatever its
// state, so it reads as the one shown below.
const ring: Record<Look['tone'], string> = {
  failed: 'border-failed shadow-[0_0_0_3px] shadow-failed/25 bg-failed-bg',
  running: 'border-running shadow-[0_0_0_3px] shadow-running/25 bg-running-bg',
  passed: 'border-passed shadow-[0_0_0_3px] shadow-passed/25 bg-raised',
  waiting: 'border-waiting shadow-[0_0_0_3px] shadow-waiting/25 bg-raised',
  skipped: 'border-faint shadow-[0_0_0_3px] shadow-strong bg-raised',
  flaky: 'border-flaky shadow-[0_0_0_3px] shadow-flaky/25 bg-raised',
}

/** The open job's detail line, in its tone. */
const toneText: Record<Look['tone'], string> = {
  failed: 'text-failed',
  running: 'text-running',
  passed: 'text-passed',
  waiting: 'text-waiting',
  skipped: 'text-secondary',
  flaky: 'text-flaky',
}

/** Cards other than the open job's step back, until pointed at. */
const dim = 'opacity-70 hover:opacity-100 focus-visible:opacity-100'

const Ends = () => (
  <>
    <Handle type="target" position={Position.Left} isConnectable={false} className="opacity-0" />
    <Handle type="source" position={Position.Right} isConnectable={false} className="opacity-0" />
  </>
)

function JobCard({ job, inBlock }: { job: Job; inBlock?: boolean }) {
  const { org, run, selected, now } = useCtx()
  const look = lookOf(job)
  const on = job.name === selected
  return (
    <Link
      to="/$org/$project/runs/$number/jobs/$job"
      params={{ org, project: run.project, number: run.number, job: job.name }}
      aria-current={on ? 'page' : undefined}
      aria-label={`${job.name}: ${look.label}`}
      className={cn(
        'nodrag nopan flex h-full w-full flex-col justify-center gap-0.5 rounded-lg border bg-surface px-3 text-left transition-[border-color,opacity] hover:border-strong',
        dashed(job) ? 'border-dashed border-strong bg-transparent' : 'border-subtle',
        on && ring[look.tone],
        on && !dashed(job) && 'border-solid',
        inBlock && !on && 'bg-raised',
        selected && !on && dim,
      )}
      style={{ width: NODE_W, height: NODE_H }}
    >
      <span className="flex items-center gap-2 text-[13px]">
        <StatusIcon look={look} size={12} />
        <span className={cn('min-w-0 truncate', on && 'font-medium')}>{job.name}</span>
      </span>
      <span
        className={cn('truncate pl-5 font-mono text-[11px] text-faint', on && toneText[look.tone])}
      >
        {jobDetail(job, now)}
      </span>
    </Link>
  )
}

type JobData = { node: Extract<GraphNode, { kind: 'job' }> }
type MatrixData = { node: Extract<GraphNode, { kind: 'matrix' | 'block' }> }

function JobNode({ data }: NodeProps<Node<JobData>>) {
  return (
    <>
      <Ends />
      <JobCard job={data.node.job} />
    </>
  )
}

function MatrixNode({ data }: NodeProps<Node<MatrixData>>) {
  const { selected, toggle } = useCtx()
  const { key, jobs } = data.node
  const { look, text } = summarise(jobs)
  const on = jobs.some((j) => j.name === selected)
  return (
    <>
      <Ends />
      <button
        type="button"
        onClick={() => toggle(key)}
        aria-expanded={false}
        aria-label={`${key}, ${jobs.length} instances: ${text}. Expand`}
        className={cn(
          'nodrag nopan flex h-full w-full flex-col justify-center gap-0.5 rounded-lg border border-subtle bg-surface px-3 text-left hover:border-strong',
          'shadow-[3px_3px_0_-1px] shadow-strong',
          on && ring[look.tone],
          selected && !on && dim,
        )}
        style={{ width: NODE_W, height: NODE_H }}
      >
        <span className="flex items-center gap-2 text-[13px]">
          <StatusIcon look={look} size={12} />
          <span className="min-w-0 truncate">
            {key} <span className="text-secondary">×{jobs.length}</span>
          </span>
          <ChevronRight size={13} aria-hidden className="ml-auto text-faint" />
        </span>
        <span className="truncate pl-5 font-mono text-[11px] text-faint">{text}</span>
      </button>
    </>
  )
}

function BlockNode({ data }: NodeProps<Node<MatrixData>>) {
  const { toggle } = useCtx()
  const { key, jobs } = data.node
  return (
    <>
      <Ends />
      <div className="h-full w-full rounded-xl border border-strong border-dashed">
        <button
          type="button"
          onClick={() => toggle(key)}
          aria-expanded
          className="nodrag nopan flex w-full items-center gap-1.5 px-2 text-[12px] text-secondary hover:text-primary"
          style={{ height: BLOCK_HEAD }}
        >
          <ChevronDown size={13} aria-hidden />
          {key} <span className="text-faint">×{jobs.length}</span>
        </button>
        <ul
          className="grid px-2"
          style={{
            gap: GAP_Y,
            gridTemplateColumns: `repeat(${blockGrid(jobs.length).cols}, ${NODE_W}px)`,
          }}
        >
          {jobs.map((j) => (
            <li key={j.id} style={{ height: NODE_H }}>
              <JobCard job={j} inBlock />
            </li>
          ))}
        </ul>
      </div>
    </>
  )
}

const nodeTypes = { job: JobNode, matrix: MatrixNode, block: BlockNode }

/** A path through `points`: curves between columns, straight across the
 * lanes a long edge takes in the columns it crosses (layout.ts). */
export function routedPath(points: readonly Point[]): string {
  const [first, ...rest] = points
  if (!first) return ''
  let d = `M${first.x},${first.y}`
  let p = first
  rest.forEach((q, i) => {
    // Odd steps go across a column, in at its left and out at its right.
    if (i % 2 === 1) d += ` L${q.x},${q.y}`
    else {
      const dx = (q.x - p.x) / 2
      d += ` C${p.x + dx},${p.y} ${q.x - dx},${q.y} ${q.x},${q.y}`
    }
    p = q
  })
  return d
}

type RoutedData = { points: Point[] }

function RoutedEdge({ sourceX, sourceY, targetX, targetY, data }: EdgeProps<Edge<RoutedData>>) {
  const points = [{ x: sourceX, y: sourceY }, ...(data?.points ?? []), { x: targetX, y: targetY }]
  return <BaseEdge path={routedPath(points)} />
}

const edgeTypes = { routed: RoutedEdge }

/** The graph; `height` is what it needs at 100%, for the panel to size itself. */
export function useJobGraph(run: Run, selected: string | undefined) {
  const jobs = run.jobs ?? []
  const openKey = jobs.find((j) => j.name === selected)?.matrix_of
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(
    () => new Set(openKey ? [openKey] : []),
  )
  // A job opened by j/k or Follow inside a collapsed matrix opens its block,
  // so the open job always has a card of its own.
  const [shownKey, setShownKey] = useState(openKey)
  if (openKey !== shownKey) {
    setShownKey(openKey)
    if (openKey && !expanded.has(openKey)) setExpanded(new Set([...expanded, openKey]))
  }
  const { nodes: g, edges: ge } = shape(jobs, expanded)
  const { placed, routes, width, height } = layout(g, ge)
  const byName = new Map(jobs.map((j) => [j.name, j]))
  const nodes: Node[] = g.map((n) => {
    const p = placed.get(n.id) ?? { x: 0, y: 0 }
    const h = n.kind === 'block' ? blockHeight(n.jobs.length) : NODE_H
    return {
      id: n.id,
      type: n.kind,
      position: { x: p.x, y: p.y },
      data: { node: n },
      draggable: false,
      selectable: false,
      focusable: false,
      // React Flow turns pointer events off for nodes nobody can drag or
      // select; these hold links and buttons.
      style: { pointerEvents: 'all' },
      width: n.kind === 'block' ? blockWidth(n.jobs.length) : NODE_W,
      height: h,
    }
  })
  const edges: Edge[] = ge.map((e) => {
    const target = g.find((n) => n.id === e.target)
    const waits =
      target?.kind === 'job' ? dashed(target.job) : target ? target.jobs.every(dashed) : false
    const points = routes.get(e.id)
    return {
      id: e.id,
      source: e.source,
      target: e.target,
      ...(points ? { type: 'routed', data: { points } } : {}),
      selectable: false,
      focusable: false,
      className: waits ? 'hod-edge-waits' : 'hod-edge',
    }
  })
  const toggle = (key: string) =>
    setExpanded((s) => {
      const next = new Set(s)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return next
    })
  // What changes the layout, for fitting the view again.
  const signature = `${g.map((n) => n.id).join(',')}|${[...expanded].join(',')}`
  return { nodes, edges, width, height, toggle, signature, byName }
}

export function JobGraph(props: { org: string; run: Run; selected?: string }) {
  return (
    <ReactFlowProvider>
      <Graph {...props} />
    </ReactFlowProvider>
  )
}

function Graph({ org, run, selected }: { org: string; run: Run; selected?: string }) {
  const g = useJobGraph(run, selected)
  // As tall as the graph at 100%, within reason; taller ones zoom out.
  const height = Math.round(Math.min(420, Math.max(132, g.height + 48)))
  const now = useNow((run.jobs ?? []).some(isLive))
  const flow = useReactFlow()
  const { signature } = g
  // biome-ignore lint/correctness/useExhaustiveDependencies: refit only when the layout changes
  useEffect(() => {
    const t = requestAnimationFrame(() => void flow.fitView({ padding: 0.08, maxZoom: 1 }))
    return () => cancelAnimationFrame(t)
  }, [signature, height])
  return (
    <GraphCtx value={{ org, run, selected, now, toggle: g.toggle }}>
      <div style={{ height, maxHeight: '34dvh' }} className="hod-graph relative">
        <button
          type="button"
          onClick={() => void flow.fitView({ padding: 0.08, maxZoom: 1, duration: 200 })}
          className="absolute right-2 bottom-2 z-10 inline-flex h-7 items-center gap-1 rounded-md border border-subtle bg-surface px-2 text-[12px] text-secondary hover:text-primary"
        >
          <Maximize size={12} aria-hidden />
          Fit
        </button>
        <ReactFlow
          nodes={g.nodes}
          edges={g.edges}
          nodeTypes={nodeTypes}
          edgeTypes={edgeTypes}
          fitView
          fitViewOptions={{ padding: 0.08, maxZoom: 1 }}
          minZoom={0.25}
          maxZoom={1.5}
          nodesDraggable={false}
          nodesConnectable={false}
          nodesFocusable={false}
          edgesFocusable={false}
          elementsSelectable={false}
          zoomOnScroll={false}
          panOnScroll
          preventScrolling={false}
          zoomOnDoubleClick={false}
          attributionPosition="bottom-left"
        >
          <Background gap={16} size={1.2} color="var(--color-dot)" />
        </ReactFlow>
      </div>
    </GraphCtx>
  )
}
