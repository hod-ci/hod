// Row versions (docs/design/ui.md, section 4): hints may come twice or out
// of order, so a row's newest version wins and older hints are dropped.

export class Versions {
  private seen = new Map<string, number>()

  /** Whether a hint at `version` for row `id` is news, and if so, remembers it. */
  accept(id: string, version: number): boolean {
    const held = this.seen.get(id)
    if (held !== undefined && version <= held) return false
    this.seen.set(id, version)
    return true
  }

  /** Remembers a version read from the API, so older hints are dropped. */
  hold(id: string, version: number) {
    const held = this.seen.get(id)
    if (held === undefined || version > held) this.seen.set(id, version)
  }
}
