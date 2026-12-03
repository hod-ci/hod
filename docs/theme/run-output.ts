// RunOutput: what `hod` prints, shown the way the app shows a run's log.
//
// Write it as a fenced block in the `output` language, the command first:
//
//   ```output
//   $ hod validate
//   .hod/pipeline.yaml:6:14: job hello: if: undefined field 'brnch' (in "event.brnch == \"main\"")
//   .hod/pipeline.yaml: 1 problem
//   ```
//
// Paste the output exactly as the CLI prints it. When the site is built, this
// Shiki transformer gives each line its part: the command after `$`, a
// `file:line:col` problem (washed in the failed colour with a bar at its
// left edge, like an error line in the app's log), the job name in front of
// a run's lines, and the CLI's ✓ and ✗ drawn as Hod's brush marks. The marks
// keep the printed character underneath, so copying the block and screen
// readers get the text the terminal showed. No JavaScript runs in the page.
import type { UserConfig } from '@rspress/core'

type Transformer = NonNullable<
  NonNullable<NonNullable<UserConfig['markdown']>['shiki']>['transformers']
>[number]
// hast's types, as Shiki hands them over (hast isn't a dependency of ours).
type Element = Parameters<NonNullable<Transformer['line']>>[0]
type ElementContent = Element['children'][number]

const span = (className: string, children: ElementContent[] | string): Element => ({
  type: 'element',
  tagName: 'span',
  properties: { className: [className] },
  children: typeof children === 'string' ? [{ type: 'text', value: children }] : children,
})

const svg = (children: Element[]): Element => ({
  type: 'element',
  tagName: 'svg',
  properties: {
    viewBox: '0 0 18 18',
    width: 14,
    height: 14,
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: '2.6',
    strokeLinecap: 'round',
    strokeLinejoin: 'round',
    ariaHidden: 'true',
    focusable: 'false',
  },
  children,
})

const path = (d: string): Element => ({
  type: 'element',
  tagName: 'path',
  properties: { d },
  children: [],
})

// The app's brush marks (ui/src/components/StatusBadge.tsx).
const marks: Record<string, Element> = {
  '✓': svg([path('M2 9.5C3.5 10.5 5 12.5 6.5 15.5C8 11 11.5 6.5 16.5 2.5')]),
  '✗': svg([path('M3 3C7.5 6.5 11 10.5 15 15'), path('M15 3C11 7 7 11 3 15')]),
}

// A ✓ or ✗: the brush mark, with the character kept for copying and for
// screen readers but not drawn.
const mark = (glyph: string): Element => {
  const tone = glyph === '✓' ? 'passed' : 'failed'
  const drawn = marks[glyph]
  return {
    type: 'element',
    tagName: 'span',
    properties: { className: ['ro-mark', `ro-mark--${tone}`] },
    children: drawn ? [drawn, span('ro-glyph', glyph)] : [{ type: 'text', value: glyph }],
  }
}

// A run's line: `<job> <glyph> <text>` (crates/hod/src/console.rs).
const runLine = /^(\S+) ([✓✗▶▸│]) (.*)$/
// A problem: `<file>:<line>:<col>: <message>`.
const problem = /^(\S+:\d+:\d+): (.*)$/
// A ✓ or ✗ at the start of an indented line (`hod plan`, the summary).
const listed = /^(\s*)([✓✗]) (.*)$/
// `hod validate`'s verdict: `<file>: ok (…)` or `<file>: N problem(s)`.
const verdict = /^(\S+): (ok|\d+ problems?)(.*)$/
// A heading the CLI prints before a section or a value.
const label = /^(summary|jobs|event|trigger|logs|run):(.*)$/

const text = (node: ElementContent): string =>
  node.type === 'text' ? node.value : 'children' in node ? node.children.map(text).join('') : ''

// One line of output, split into its parts; and the line's own class.
const parse = (line: string): { kind?: string; parts: ElementContent[] } => {
  const t = (value: string): ElementContent => ({ type: 'text', value })
  let m = line.match(/^\$ (.*)$/)
  if (m) return { kind: 'cmd', parts: [span('ro-prompt', '$ '), span('ro-cmd', m[1] ?? '')] }
  m = line.match(problem)
  if (m) return { kind: 'error', parts: [span('ro-loc', m[1] ?? ''), t(`: ${m[2]}`)] }
  m = line.match(runLine)
  if (m) {
    const [, job = '', glyph = '', rest = ''] = m
    const body =
      glyph === '✓' || glyph === '✗'
        ? mark(glyph)
        : span(glyph === '│' ? 'ro-pipe' : 'ro-arrow', glyph)
    const restClass = glyph === '▶' ? 'ro-dim' : glyph === '▸' ? 'ro-step' : 'ro-text'
    return {
      kind: glyph === '✗' ? 'failed' : undefined,
      parts: [span('ro-job', job), t(' '), body, t(' '), span(restClass, rest)],
    }
  }
  m = line.match(listed)
  if (m) {
    const [, indent = '', glyph = '', rest = ''] = m
    return {
      kind: glyph === '✗' ? 'failed' : undefined,
      parts: [t(indent), mark(glyph), t(` ${rest}`)],
    }
  }
  m = line.match(verdict)
  if (m) {
    const [, file = '', word = '', rest = ''] = m
    const tone = word === 'ok' ? 'ro-ok' : 'ro-bad'
    return { parts: [t(`${file}: `), span(tone, word), t(rest)] }
  }
  m = line.match(label)
  if (m) return { parts: [span('ro-label', `${m[1]}:`), t(m[2] ?? '')] }
  return { parts: line ? [t(line)] : [] }
}

export const runOutput: Transformer = {
  name: 'hod-run-output',
  pre(node) {
    if (this.options.lang !== 'output') return
    this.addClassToHast(node, 'ro')
  },
  line(node) {
    if (this.options.lang !== 'output') return
    const { kind, parts } = parse(text(node))
    node.children = parts
    if (kind) this.addClassToHast(node, `ro-line--${kind}`)
  },
}
