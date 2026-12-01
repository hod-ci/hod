import { Lock, TriangleAlert } from 'lucide-react'
import type { ReactNode } from 'react'
import { ApiError } from '~/api/client'
import { KilnMark } from './KilnMark'

/** What an empty list says, and what to do about it. */
export function EmptyState({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="rounded-xl border border-subtle border-dashed px-6 py-10 text-center">
      {/* The kiln appears only here, on sign-in and on errors (design/ui.md, section 2). */}
      <KilnMark className="mx-auto mb-3 size-10 opacity-80" />
      <p className="font-medium text-primary">{title}</p>
      {children && <div className="mt-1 text-secondary">{children}</div>}
    </div>
  )
}

/** An error, with the server's own explanation when there is one. */
export function ErrorPanel({
  error,
  title: given,
  action,
}: {
  error: unknown
  /** Instead of one made from the error. */
  title?: string
  action?: ReactNode
}) {
  const title =
    given ??
    (error instanceof ApiError
      ? error.status === 404
        ? 'Not found'
        : (error.problem?.title ?? `Error ${error.status}`)
      : 'Something went wrong')
  const detail = error instanceof Error ? error.message : String(error)
  return (
    <div
      role="alert"
      className="flex gap-3 rounded-xl border border-failed/40 bg-failed-bg px-4 py-3 text-primary"
    >
      <TriangleAlert aria-hidden size={18} className="mt-0.5 shrink-0 text-failed" />
      <div className="min-w-0">
        <p className="font-medium">{title}</p>
        <p className="break-words text-secondary">{detail}</p>
        {action && <div className="mt-2">{action}</div>}
      </div>
    </div>
  )
}

/** A page the caller's role can never use, reached by its URL. */
export function NotAllowed({ need }: { need: string }) {
  return (
    <div className="flex gap-3 rounded-xl border border-subtle px-4 py-3" role="alert">
      <Lock aria-hidden size={18} className="mt-0.5 shrink-0 text-faint" />
      <div>
        <p className="font-medium">Not allowed</p>
        <p className="text-secondary">{need}</p>
      </div>
    </div>
  )
}
