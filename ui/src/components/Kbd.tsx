import type { ReactNode } from 'react'

/** A key, as in "press ⌘K". */
export function Kbd({ children }: { children: ReactNode }) {
  return (
    <kbd className="rounded border border-strong bg-raised px-1 font-mono text-[11px] text-secondary">
      {children}
    </kbd>
  )
}
