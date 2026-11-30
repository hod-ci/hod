import type { ButtonHTMLAttributes, ReactNode } from 'react'
import { cn } from '~/lib/cn'

type Variant = 'primary' | 'secondary' | 'ghost'

const variants: Record<Variant, string> = {
  primary: 'bg-fire text-on hover:brightness-110 font-medium shadow-sm',
  secondary: 'bg-raised text-primary border border-strong hover:bg-hover',
  ghost: 'text-secondary hover:bg-hover hover:text-primary',
}

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: Variant
  /** Shown before the label. */
  icon?: ReactNode
}

/** A button: primary for the one main action on a screen. */
export function Button({ variant = 'secondary', icon, className, children, ...rest }: ButtonProps) {
  return (
    <button
      type="button"
      className={cn(
        'inline-flex h-8 items-center gap-1.5 rounded-md px-3 text-[13px] transition-colors disabled:pointer-events-none disabled:opacity-50',
        variants[variant],
        className,
      )}
      {...rest}
    >
      {icon}
      {children}
    </button>
  )
}

export interface IconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  /** What it does, for screen readers and the tooltip. */
  label: string
}

/** A square button showing only an icon; `label` names it. */
export function IconButton({ label, className, children, ...rest }: IconButtonProps) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      className={cn(
        'inline-grid size-8 place-items-center rounded-md text-secondary transition-colors hover:bg-hover hover:text-primary',
        className,
      )}
      {...rest}
    >
      {children}
    </button>
  )
}
