// A project's default branch at a glance (the mockups' history card): its
// last runs as bars, how often it passes, and what takes long.
import type { Schemas } from '~/api/client'
import { duration } from '~/lib/duration'
import { historyStats } from '~/lib/history'
import { HistoryBars } from './HistoryBars'

export function HistoryCard({ org, project }: { org: string; project: Schemas['Project'] }) {
  const runs = project.history ?? []
  const stats = historyStats(runs)
  const slow = project.slowest_job
  return (
    <section
      aria-label={`${project.default_branch}, last ${runs.length} runs`}
      className="rounded-xl border border-subtle bg-surface p-5"
    >
      <div className="flex items-baseline justify-between gap-3">
        <h2 className="font-medium text-[14px]">
          {project.default_branch}, last {runs.length} runs
        </h2>
        {stats.passing != null && (
          <span className="font-mono text-[12.5px] text-secondary">{stats.passing}% passing</span>
        )}
      </div>
      {stats.failingFor > 0 && (
        <p className="mt-1 text-[12.5px] text-failed">
          Failing for {stats.failingFor} run{stats.failingFor === 1 ? '' : 's'}
        </p>
      )}
      {runs.length === 0 ? (
        <p className="mt-4 text-[13px] text-faint">No runs on {project.default_branch} yet.</p>
      ) : (
        <HistoryBars
          runs={runs}
          org={org}
          project={project.name}
          height={72}
          className="mt-4 w-full"
        />
      )}
      {(stats.median != null || slow) && (
        <p className="mt-3 text-[12.5px] text-faint">
          {[
            stats.median != null && `median ${duration(stats.median)}`,
            slow && `slowest job ${slow.name}`,
          ]
            .filter(Boolean)
            .join(' · ')}
        </p>
      )}
    </section>
  )
}
