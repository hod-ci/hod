// A Fenwick tree of row heights (in lines), so the viewer goes from a
// scroll position to a row, and back, in O(log n) on million-row logs.

export class Fenwick {
  private tree: Float64Array
  private values: Float64Array
  private n: number

  constructor(n: number, fill = 1) {
    this.n = 0
    this.tree = new Float64Array(1)
    this.values = new Float64Array(1)
    this.grow(n, fill)
  }

  get size(): number {
    return this.n
  }

  /** Adds rows up to `n` in all, each `fill` high. */
  grow(n: number, fill = 1) {
    if (n <= this.n) return
    const values = new Float64Array(n + 1)
    values.set(this.values.subarray(0, this.n + 1))
    values.fill(fill, this.n + 1)
    this.values = values
    this.n = n
    // Rebuilt in O(n): cheaper than adding rows one by one.
    const tree = new Float64Array(n + 1)
    for (let i = 1; i <= n; i++) {
      tree[i] = (tree[i] as number) + (values[i] as number)
      const j = i + (i & -i)
      if (j <= n) tree[j] = (tree[j] as number) + (tree[i] as number)
    }
    this.tree = tree
  }

  get(i: number): number {
    return this.values[i] ?? 0
  }

  /** Row `i` (from 1) is `v` high. */
  set(i: number, v: number) {
    if (i < 1 || i > this.n) return
    const d = v - (this.values[i] as number)
    if (d === 0) return
    this.values[i] = v
    for (let j = i; j <= this.n; j += j & -j) this.tree[j] = (this.tree[j] as number) + d
  }

  /** The height of rows 1..i. */
  sum(i: number): number {
    let s = 0
    for (let j = Math.min(i, this.n); j > 0; j -= j & -j) s += this.tree[j] as number
    return s
  }

  /** The first row whose end is past `y`: rows 1..i-1 end at or before it. */
  find(y: number): number {
    let pos = 0
    let rest = y
    let step = 1
    while (step * 2 <= this.n) step *= 2
    for (; step > 0; step >>= 1) {
      const next = pos + step
      if (next <= this.n && (this.tree[next] as number) <= rest) {
        pos = next
        rest -= this.tree[next] as number
      }
    }
    return pos + 1
  }
}
