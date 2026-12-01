// A run's header (the mockups' top band): its state, number and ref, the
// commit, what started it, how long it took, and its actions. Cancel and
// rerun show their result at once and roll back if the server refuses.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { GitBranch, RotateCcw, Square } from 'lucide-react'
import { useProjectRole, useSession } from '~/api/access'
import { api, call, type Schemas } from '~/api/client'
import { projectsQuery, runQuery } from '~/api/queries'
import { Button } from '~/components/Button'
import { ErrorPanel } from '~/components/Panels'
import { runLook, StatusBadge } from '~/components/StatusBadge'
import { hasProjectRole, needsProjectRole } from '~/lib/access'
import { useNow } from '~/lib/clock'
import { between, duration } from '~/lib/duration'
import { shortRef, triggerText } from '~/lib/runFilters'
import { ago } from '~/lib/time'

type Run = Schemas['Run']

export function RunHeader({ org, run }: { org: string; run: Run }) {
  const ended = run.status === 'ended'
  const now = useNow(!ended)
  const took = between(run.started_at, run.finished_at, now)
  const actions = useRunActions(org, run)
  // Signed out, a public run is only read; signed in without the run role,
  // the actions show what they need.
  const { signedOut } = useSession()
  const role = useProjectRole(org, run.project)
  // While the roles load, the actions stay enabled: the server checks them.
  const rolesLoading = useQuery(projectsQuery(org)).isPending
  const cannot =
    rolesLoading || hasProjectRole(role, 'run')
      ? undefined
      : needsProjectRole('run', run.project, org)
  const failedJobs = (run.jobs ?? []).some(
    (j) => j.status === 'ended' && j.result !== 'success' && j.result !== 'skipped' && !j.allowed,
  )
  return (
    <header className="space-y-2">
      <div className="flex flex-wrap items-center gap-3">
        <StatusBadge look={runLook(run.status, run.result)} />
        <h1 className="min-w-0 truncate font-semibold text-[18px]">
          {run.title || run.project} <span className="font-mono text-secondary">#{run.number}</span>
        </h1>
        <div className="ml-auto flex items-center gap-2" hidden={signedOut}>
          {!ended && run.status !== 'canceling' && (
            <Button
              icon={<Square size={13} aria-hidden />}
              onClick={() => actions.cancel.mutate()}
              disabled={actions.busy}
              disabledReason={cannot}
            >
              Cancel
            </Button>
          )}
          {ended && (
            <>
              <Button
                variant={failedJobs ? 'secondary' : 'primary'}
                icon={<RotateCcw size={13} aria-hidden />}
                onClick={() => actions.rerun.mutate('all')}
                disabled={actions.busy}
                disabledReason={cannot}
              >
                Rerun all
              </Button>
              {failedJobs && (
                <Button
                  variant="primary"
                  icon={<RotateCcw size={13} aria-hidden />}
                  onClick={() => actions.rerun.mutate('failed')}
                  disabled={actions.busy}
                  disabledReason={cannot}
                >
                  Rerun failed
                </Button>
              )}
            </>
          )}
        </div>
      </div>
      <p className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-secondary">
        {run.ref && (
          <span className="inline-flex items-center gap-1 font-mono text-accent">
            <GitBranch size={12} aria-hidden />
            {shortRef(run.ref)}
          </span>
        )}
        {run.sha && <span className="font-mono">{run.sha.slice(0, 7)}</span>}
        {run.trigger && <span>{triggerText(run)}</span>}
        {run.attempt > 1 && <span>attempt {run.attempt}</span>}
        {took != null && <span className="font-mono">{duration(took)}</span>}
        <span>
          {ended
            ? `finished ${ago(run.finished_at, now)}`
            : run.started_at
              ? `started ${ago(run.started_at, now)}`
              : `created ${ago(run.created_at, now)}`}
        </span>
        {run.reason && <span className="text-waiting">{run.reason}</span>}
      </p>
      {actions.error != null && <ErrorPanel error={actions.error} title="The server refused" />}
    </header>
  )
}

/** Cancel and rerun, applied to the cached run at once. */
function useRunActions(org: string, run: Run) {
  const qc = useQueryClient()
  const navigate = useNavigate()
  const q = runQuery(org, run.project, run.number)
  const path = { org, project: run.project, number: run.number }
  const optimistic = async (patch: Partial<Run>) => {
    await qc.cancelQueries({ queryKey: q.queryKey })
    const before = qc.getQueryData(q.queryKey)
    if (before) qc.setQueryData(q.queryKey, { ...before, ...patch })
    return { before }
  }
  const rollback = (_e: unknown, _v: unknown, ctx: { before: Run | undefined } | undefined) => {
    if (ctx?.before) qc.setQueryData(q.queryKey, ctx.before)
  }
  const settle = () => qc.invalidateQueries({ queryKey: q.queryKey })

  const cancel = useMutation({
    mutationFn: () =>
      call(
        api.POST('/api/v1/orgs/{org}/projects/{project}/runs/{number}/cancel', {
          params: { path },
        }),
      ),
    onMutate: () => optimistic({ status: 'canceling' }),
    onError: rollback,
    onSuccess: (r) => qc.setQueryData(q.queryKey, r),
    onSettled: settle,
  })
  const rerun = useMutation({
    mutationFn: (jobs: Schemas['RerunJobs']) =>
      call(
        api.POST('/api/v1/orgs/{org}/projects/{project}/runs/{number}/rerun', {
          params: { path },
          body: { jobs },
        }),
      ),
    onMutate: () => optimistic({ status: 'queued', result: null, finished_at: null }),
    onError: rollback,
    onSuccess: (r) => {
      qc.setQueryData(q.queryKey, r)
      // The rerun's first job, as a fresh page would pick it.
      void navigate({ to: '/$org/$project/runs/$number', params: path, replace: true })
    },
    onSettled: settle,
  })
  return {
    cancel,
    rerun,
    busy: cancel.isPending || rerun.isPending,
    error: cancel.error ?? rerun.error,
  }
}
