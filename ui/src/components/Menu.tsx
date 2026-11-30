// Menus on Base UI: keyboard, focus and positioning are Base UI's; the
// look is Kiln's.
import { Menu as Base } from '@base-ui/react/menu'
import { Check } from 'lucide-react'
import type { ComponentProps, ReactElement, ReactNode } from 'react'
import { cn } from '~/lib/cn'

export function Menu({
  trigger,
  children,
  align = 'end',
}: {
  /** The element that opens it, such as an IconButton. */
  trigger: ReactElement
  children: ReactNode
  align?: 'start' | 'center' | 'end'
}) {
  return (
    <Base.Root>
      <Base.Trigger render={trigger} />
      <Base.Portal>
        <Base.Positioner sideOffset={6} align={align} className="z-50">
          <Base.Popup className="min-w-48 rounded-lg border border-strong bg-raised p-1 text-[13px] shadow-xl shadow-black/30 outline-none">
            {children}
          </Base.Popup>
        </Base.Positioner>
      </Base.Portal>
    </Base.Root>
  )
}

const item =
  'flex h-8 cursor-default items-center gap-2 rounded-md px-2 text-primary outline-none select-none data-[highlighted]:bg-hover'

export function MenuItem({ className, ...rest }: ComponentProps<typeof Base.Item>) {
  return <Base.Item className={cn(item, className as string)} {...rest} />
}

export function MenuLabel({ children }: { children: ReactNode }) {
  return <div className="px-2 pt-1.5 pb-1 text-[11px] text-faint uppercase">{children}</div>
}

export function MenuSeparator() {
  return <Base.Separator className="my-1 h-px bg-subtle" />
}

export function MenuRadioGroup<T extends string>({
  value,
  onChange,
  children,
}: {
  value: T
  onChange: (v: T) => void
  children: ReactNode
}) {
  return (
    <Base.RadioGroup value={value} onValueChange={(v) => onChange(v as T)}>
      {children}
    </Base.RadioGroup>
  )
}

export function MenuRadioItem({ value, children }: { value: string; children: ReactNode }) {
  return (
    <Base.RadioItem value={value} className={item}>
      <span className="grid size-4 place-items-center">
        <Base.RadioItemIndicator>
          <Check size={14} aria-hidden />
        </Base.RadioItemIndicator>
      </span>
      {children}
    </Base.RadioItem>
  )
}

export function MenuCheckboxItem({
  checked,
  onChange,
  children,
}: {
  checked: boolean
  onChange: (checked: boolean) => void
  children: ReactNode
}) {
  return (
    <Base.CheckboxItem
      checked={checked}
      onCheckedChange={onChange}
      closeOnClick={false}
      className={item}
    >
      <span className="grid size-4 place-items-center">
        <Base.CheckboxItemIndicator>
          <Check size={14} aria-hidden />
        </Base.CheckboxItemIndicator>
      </span>
      {children}
    </Base.CheckboxItem>
  )
}
