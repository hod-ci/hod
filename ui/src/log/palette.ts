// Terminal colours for the log (docs/design/logs.md, section 3): the 16
// basic colours follow the theme (CSS variables `--ansi-0`…`--ansi-15`,
// in app.css), the 256-colour cube and grey ramp are computed, and 24-bit
// colours are used as given.
import type { Schemas } from '~/api/client'

type Color = Schemas['LogColor']

const cube = [0, 95, 135, 175, 215, 255]
const hex = (n: number) => n.toString(16).padStart(2, '0')

/** A CSS colour for a terminal colour; `null` when there is none. */
export function cssColor(c: Color | null | undefined): string | null {
  if (c == null) return null
  if (typeof c === 'string') return /^#[0-9a-fA-F]{6}$/.test(c) ? c : null
  if (!Number.isInteger(c) || c < 0 || c > 255) return null
  if (c < 16) return `var(--ansi-${c})`
  if (c < 232) {
    const i = c - 16
    const r = cube[Math.floor(i / 36)] as number
    const g = cube[Math.floor(i / 6) % 6] as number
    const b = cube[i % 6] as number
    return `#${hex(r)}${hex(g)}${hex(b)}`
  }
  const v = 8 + (c - 232) * 10
  return `#${hex(v)}${hex(v)}${hex(v)}`
}

/** Bold text in one of the 8 basic colours shows its bright twin, as terminals do. */
export function brighten(
  c: Color | null | undefined,
  bold: boolean | undefined,
): Color | null | undefined {
  return bold && typeof c === 'number' && c < 8 ? c + 8 : c
}
