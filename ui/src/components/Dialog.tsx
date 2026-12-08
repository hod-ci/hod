import { Dialog as Base } from '@base-ui/react/dialog'
import type { ReactNode } from 'react'
import { cn } from '~/lib/cn'

/** A modal dialog with a title; closes on Escape and outside clicks. */
export function Dialog({
  open,
  onOpenChange,
  title,
  actions,
  wide,
  children,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  /** Beside the title, such as a refresh button. */
  actions?: ReactNode
  /** For a list rather than a question. */
  wide?: boolean
  children: ReactNode
}) {
  return (
    <Base.Root open={open} onOpenChange={onOpenChange}>
      <Base.Portal>
        <Base.Backdrop className="fixed inset-0 z-40 bg-black/50" />
        <Base.Popup
          className={cn(
            'fixed top-1/2 left-1/2 z-50 max-h-[calc(100vh-4rem)] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded-xl border border-strong bg-surface p-5 shadow-2xl',
            wide ? 'w-[min(36rem,calc(100vw-2rem))]' : 'w-[min(28rem,calc(100vw-2rem))]',
          )}
        >
          <div className="mb-3 flex items-center gap-2">
            <Base.Title className="flex-1 font-semibold text-[15px]">{title}</Base.Title>
            {actions}
          </div>
          {children}
        </Base.Popup>
      </Base.Portal>
    </Base.Root>
  )
}

export const DialogClose = Base.Close
