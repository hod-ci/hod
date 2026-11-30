// The minimap beside the log (docs/design/logs.md, section 8): a Canvas2D
// strip drawn from rows/overview, by row. Step bands, error and warning
// density, the first error, search hits and the part on screen; clicking
// or dragging goes there.
import type { Schemas } from '~/api/client'

type Overview = Schemas['LogOverview']

export interface MinimapState {
  overview: Overview | null
  total: number
  hits: readonly number[]
  view: readonly [number, number] | null
}

export class Minimap {
  readonly canvas: HTMLCanvasElement
  private s: MinimapState = { overview: null, total: 0, hits: [], view: null }
  private frame = 0
  private go: (n: number) => void
  private dragging = false

  constructor(host: HTMLElement, go: (n: number) => void) {
    this.go = go
    this.canvas = document.createElement('canvas')
    this.canvas.className = 'log-minimap'
    this.canvas.setAttribute('aria-hidden', 'true')
    host.append(this.canvas)
    this.canvas.addEventListener('pointerdown', this.down)
    this.canvas.addEventListener('pointermove', this.move)
    this.canvas.addEventListener('pointerup', this.up)
    this.canvas.addEventListener('pointercancel', this.up)
  }

  destroy() {
    cancelAnimationFrame(this.frame)
    this.canvas.remove()
  }

  /** Buckets worth asking for: about one per pixel. */
  buckets(): number {
    return Math.max(10, Math.min(2000, Math.floor(this.canvas.clientHeight)))
  }

  set(next: Partial<MinimapState>) {
    Object.assign(this.s, next)
    if (!this.frame) {
      this.frame = requestAnimationFrame(() => {
        this.frame = 0
        this.draw()
      })
    }
  }

  private rowAt(y: number): number {
    const total = this.s.total
    const h = this.canvas.clientHeight
    return Math.max(1, Math.min(total, Math.round((y / Math.max(1, h)) * total)))
  }

  private down = (e: PointerEvent) => {
    if (!this.s.total) return
    this.dragging = true
    this.canvas.setPointerCapture(e.pointerId)
    this.go(this.rowAt(e.offsetY))
  }

  private move = (e: PointerEvent) => {
    if (this.dragging) this.go(this.rowAt(e.offsetY))
  }

  private up = () => {
    this.dragging = false
  }

  draw() {
    const c = this.canvas
    const dpr = window.devicePixelRatio || 1
    const w = c.clientWidth
    const h = c.clientHeight
    if (!w || !h) return
    if (c.width !== Math.round(w * dpr) || c.height !== Math.round(h * dpr)) {
      c.width = Math.round(w * dpr)
      c.height = Math.round(h * dpr)
    }
    const g = c.getContext('2d')
    if (!g) return
    g.setTransform(dpr, 0, 0, dpr, 0, 0)
    g.clearRect(0, 0, w, h)
    const css = getComputedStyle(c)
    const color = (name: string) => css.getPropertyValue(name).trim() || '#888'
    const total = this.s.total
    if (!total) return
    const y = (n: number) => ((n - 1) / total) * h
    const o = this.s.overview
    if (o) {
      // Step bands: alternating shades, so steps tell apart.
      let shade = 0
      let step: number | null | undefined
      for (const b of o.buckets) {
        if (b.step !== step) {
          step = b.step
          shade ^= 1
        }
        g.fillStyle = shade ? color('--color-raised') : color('--color-surface')
        const top = y(b.first)
        g.fillRect(0, top, w, Math.max(1, y(b.last + 1) - top))
      }
      for (const b of o.buckets) {
        const top = y(b.first)
        const hh = Math.max(2, y(b.last + 1) - top)
        if (b.warnings > 0) {
          g.fillStyle = color('--ansi-3')
          g.fillRect(w / 2, top, w / 2, hh)
        }
        if (b.errors > 0) {
          g.fillStyle = color('--color-failed')
          g.fillRect(0, top, w, hh)
        }
      }
    }
    g.fillStyle = color('--color-accent')
    for (const n of this.s.hits) g.fillRect(1, y(n), w - 2, 2)
    // The part on screen, drawn as the scrollbar's thumb.
    const v = this.s.view
    if (v) {
      const top = y(v[0])
      const hh = Math.max(12, y(v[1] + 1) - top)
      g.globalAlpha = 0.28
      g.fillStyle = color('--color-secondary')
      g.fillRect(0, top, w, hh)
      g.globalAlpha = 1
      g.strokeStyle = color('--color-secondary')
      g.lineWidth = 1
      g.strokeRect(0.5, top + 0.5, w - 1, hh - 1)
    }
  }
}
