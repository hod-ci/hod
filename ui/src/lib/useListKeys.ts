// A list's keys (design/ui.md, section 5): j/k or the arrows move, ↵ opens,
// `r` reruns, `/` filters, `N` runs the pipeline. Keys typed into a field,
// or with ⌘, Ctrl or Alt held, are left alone.
import { useEffect, useRef, useState } from 'react'

export interface ListKeys {
  /** Opens the item at this index; with `newTab` (⇧↵), in a new tab. */
  onOpen?: (index: number, newTab: boolean) => void
  onRerun?: (index: number) => void
  onFilter?: () => void
  onNew?: () => void
}

/** Whether a key event was typed into something that takes text. */
export function typing(e: KeyboardEvent): boolean {
  const t = e.target as HTMLElement | null
  if (!t) return false
  return (
    t.isContentEditable ||
    t.tagName === 'INPUT' ||
    t.tagName === 'TEXTAREA' ||
    t.tagName === 'SELECT' ||
    t.closest('[role="dialog"],[role="menu"],[role="listbox"]') != null
  )
}

/** The selected index of a list of `count` items, moved by the keys. */
export function useListKeys(count: number, keys: ListKeys): [number, (i: number) => void] {
  const [selected, setSelected] = useState(-1)
  const latest = useRef({ count, keys, selected })
  latest.current = { count, keys, selected }
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey || typing(e)) return
      const { count, keys, selected } = latest.current
      const move = (d: number) => {
        e.preventDefault()
        setSelected(Math.max(0, Math.min(count - 1, (selected < 0 ? -1 : selected) + d)))
      }
      switch (e.key) {
        case 'j':
        case 'ArrowDown':
          if (count) move(1)
          return
        case 'k':
        case 'ArrowUp':
          if (count) move(selected < 0 ? 1 : -1)
          return
        case 'Enter':
          // Enter on a focused button or link elsewhere is that control's.
          if (
            (e.target as HTMLElement | null)?.closest?.('a,button') &&
            !(e.target as HTMLElement).closest('[data-list-row]')
          )
            return
          if (selected >= 0 && keys.onOpen) {
            e.preventDefault()
            keys.onOpen(selected, e.shiftKey)
          }
          return
        case 'r':
          if (selected >= 0 && keys.onRerun) {
            e.preventDefault()
            keys.onRerun(selected)
          }
          return
        case '/':
          if (keys.onFilter) {
            e.preventDefault()
            keys.onFilter()
          }
          return
        case 'N':
        case 'n':
          if (keys.onNew) {
            e.preventDefault()
            keys.onNew()
          }
          return
      }
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [])
  // Keep the selection inside the list as it shrinks.
  useEffect(() => {
    if (selected >= count) setSelected(count - 1)
  }, [count, selected])
  return [selected, setSelected]
}
