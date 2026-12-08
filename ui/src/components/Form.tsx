// The pieces settings pages are made of: sections, fields, inputs, a
// switch, and a field that shows a secret once with a copy button. Styled
// like the rest of the app (design/ui.md, section 2): plain HTML where it's
// enough, Base UI for the switch.
import { Switch as BaseSwitch } from '@base-ui/react/switch'
import { Check, Copy } from 'lucide-react'
import {
  type InputHTMLAttributes,
  type ReactNode,
  type SelectHTMLAttributes,
  type TextareaHTMLAttributes,
  useId,
  useState,
} from 'react'
import { cn } from '~/lib/cn'
import { IconButton } from './Button'

/** A titled card on a settings page. */
export function Section({
  title,
  description,
  actions,
  children,
}: {
  title: string
  description?: ReactNode
  /** Beside the title, such as "New token". */
  actions?: ReactNode
  children: ReactNode
}) {
  return (
    <section className="space-y-3 rounded-xl border border-subtle bg-surface p-5">
      <div className="flex flex-wrap items-start gap-3">
        <div className="min-w-0 flex-1 space-y-1">
          <h2 className="font-semibold text-[15px]">{title}</h2>
          {description && <p className="text-[13px] text-secondary">{description}</p>}
        </div>
        {actions && <div className="flex items-center gap-2">{actions}</div>}
      </div>
      {children}
    </section>
  )
}

/** A label, the control, and a hint under it. */
export function Field({
  label,
  hint,
  children,
}: {
  label: string
  hint?: ReactNode
  children: (id: string) => ReactNode
}) {
  const id = useId()
  return (
    <div className="space-y-1">
      <label htmlFor={id} className="block font-medium text-[13px]">
        {label}
      </label>
      {children(id)}
      {hint && <p className="text-[12px] text-faint">{hint}</p>}
    </div>
  )
}

const control =
  'rounded-md border border-strong bg-surface px-2.5 text-[13px] text-primary outline-none focus:border-accent disabled:opacity-50'

export function TextInput({ className, ...rest }: InputHTMLAttributes<HTMLInputElement>) {
  return <input className={cn(control, 'h-8', className)} {...rest} />
}

export function TextArea({ className, ...rest }: TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return <textarea className={cn(control, 'w-full py-2 font-mono', className)} {...rest} />
}

export function Select({ className, ...rest }: SelectHTMLAttributes<HTMLSelectElement>) {
  return <select className={cn(control, 'h-8 pr-7', className)} {...rest} />
}

/** An on/off switch with its label beside it. */
export function Switch({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean
  onChange: (on: boolean) => void
  label: string
  disabled?: boolean
}) {
  return (
    // biome-ignore lint/a11y/noLabelWithoutControl: Base UI's switch is the control inside.
    <label className="inline-flex cursor-pointer items-center gap-2 text-[13px]">
      <BaseSwitch.Root
        checked={checked}
        onCheckedChange={(on) => onChange(on)}
        disabled={disabled ?? false}
        className="relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border border-strong bg-raised transition-colors data-[checked]:border-accent data-[checked]:bg-accent data-[disabled]:opacity-50"
      >
        <BaseSwitch.Thumb className="block size-3.5 translate-x-0.5 rounded-full bg-primary transition-transform data-[checked]:translate-x-[18px] data-[checked]:bg-on" />
      </BaseSwitch.Root>
      {label}
    </label>
  )
}

/** A secret shown this once, with a copy button and a warning. */
export function CopyField({ value, note }: { value: string; note: string }) {
  const [copied, setCopied] = useState(false)
  const copy = async () => {
    await navigator.clipboard.writeText(value)
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }
  return (
    <div className="space-y-1.5 rounded-lg border border-accent/50 bg-raised p-3">
      <div className="flex items-center gap-2">
        <code
          className="min-w-0 flex-1 select-all break-all font-mono text-[12px]"
          data-testid="secret"
        >
          {value}
        </code>
        <IconButton label={copied ? 'Copied' : 'Copy'} onClick={() => void copy()}>
          {copied ? <Check size={14} aria-hidden /> : <Copy size={14} aria-hidden />}
        </IconButton>
      </div>
      <p className="text-[12px] text-secondary">{note}</p>
    </div>
  )
}

/**
 * A value in monospace, with a copy button: a command on one line, or with
 * `block`, a file kept as it is, lines and all.
 */
export function Copyable({
  value,
  block,
  label,
}: {
  value: string
  block?: boolean
  label?: string
}) {
  const [copied, setCopied] = useState(false)
  const copy = async () => {
    // No clipboard (plain HTTP) or a refused write: the value stays
    // selectable, so say nothing rather than "Copied".
    try {
      await navigator.clipboard.writeText(value)
    } catch {
      return
    }
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }
  const button = (
    <IconButton
      label={copied ? 'Copied' : label ? `Copy ${label}` : 'Copy'}
      onClick={() => void copy()}
      className="size-7 shrink-0"
    >
      {copied ? <Check size={13} aria-hidden /> : <Copy size={13} aria-hidden />}
    </IconButton>
  )
  if (block)
    return (
      <div className="relative rounded-md border border-subtle bg-raised">
        <pre className="overflow-x-auto py-2.5 pr-10 pl-3 font-mono text-[12px] leading-relaxed">
          <code>{value}</code>
        </pre>
        <div className="absolute top-1 right-1">{button}</div>
      </div>
    )
  return (
    <div className="flex items-center gap-1 rounded-md border border-subtle bg-raised py-0.5 pr-0.5 pl-2.5">
      <code className="min-w-0 flex-1 select-all break-all font-mono text-[12px]">{value}</code>
      {button}
    </div>
  )
}

/** A dense table, as the run lists are. */
export function Table({ head, children }: { head: ReactNode[]; children: ReactNode }) {
  return (
    <div className="overflow-x-auto rounded-lg border border-subtle">
      <table className="w-full text-left text-[13px]">
        <thead className="bg-canvas text-[11px] text-faint uppercase">
          <tr>
            {head.map((h, i) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: headings are fixed.
              <th key={i} className="px-3 py-2 font-medium">
                {h}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="divide-y divide-subtle">{children}</tbody>
      </table>
    </div>
  )
}

/** A cell of [`Table`]. */
export function Td({ className, children }: { className?: string; children?: ReactNode }) {
  return <td className={cn('px-3 py-2 align-middle', className)}>{children}</td>
}

/** A role, as a small chip. */
export function RoleBadge({ role }: { role: string }) {
  return (
    <span className="inline-flex h-5 items-center rounded-full border border-subtle px-2 text-[11px] text-secondary">
      {role}
    </span>
  )
}
